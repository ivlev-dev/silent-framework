use std::collections::VecDeque;
use std::fmt;
use std::future::poll_fn;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use bytes::{Bytes, BytesMut};

use crate::util::push_u64_dec;

pub const MAX_STREAM_CHUNK: usize = 64 * 1024;
pub const DEFAULT_CHANNEL_CAPACITY: usize = 16;

pub trait BodyStream {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>>;
}

type ChunkPoll = Poll<Option<io::Result<Bytes>>>;
type ChunkFn = Box<dyn FnMut(&mut Context<'_>) -> ChunkPoll + Send>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

enum StreamSource {
    Iter(Box<dyn Iterator<Item = Bytes> + Send>),
    Fn(ChunkFn),
}

pub struct StreamBody {
    source: StreamSource,
}

impl StreamBody {
    pub fn empty() -> Self {
        Self {
            source: StreamSource::Iter(Box::new(std::iter::empty())),
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_iter<I>(chunks: I) -> Self
    where
        I: IntoIterator<Item = Bytes>,
        I::IntoIter: Send + 'static,
    {
        Self {
            source: StreamSource::Iter(Box::new(chunks.into_iter())),
        }
    }

    pub fn from_fn<F>(source: F) -> Self
    where
        F: FnMut(&mut Context<'_>) -> ChunkPoll + Send + 'static,
    {
        Self {
            source: StreamSource::Fn(Box::new(source)),
        }
    }
}

impl BodyStream for StreamBody {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        match &mut self.source {
            StreamSource::Iter(iter) => match iter.next() {
                Some(chunk) => Poll::Ready(Some(Ok(chunk))),
                None => Poll::Ready(None),
            },
            StreamSource::Fn(source) => source(cx),
        }
    }
}

impl fmt::Debug for StreamBody {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("StreamBody")
    }
}

struct ChannelState {
    queue: VecDeque<Bytes>,
    capacity: usize,
    closed: bool,
    aborted: bool,
    finished: bool,
    reader: Option<Waker>,
    writer: Option<Waker>,
}

pub struct ChannelBody {
    state: Arc<Mutex<ChannelState>>,
}

pub struct BodySender {
    state: Arc<Mutex<ChannelState>>,
    max_chunk: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodySendError {
    Closed,
    ChunkTooLarge,
}

impl fmt::Display for BodySendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => formatter.write_str("body receiver is closed"),
            Self::ChunkTooLarge => formatter.write_str("body chunk exceeds limit"),
        }
    }
}

impl std::error::Error for BodySendError {}

impl ChannelBody {
    pub fn pair(capacity: usize) -> (Self, BodySender) {
        let capacity = capacity.max(1);
        let state = Arc::new(Mutex::new(ChannelState {
            queue: VecDeque::with_capacity(capacity),
            capacity,
            closed: false,
            aborted: false,
            finished: false,
            reader: None,
            writer: None,
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            BodySender {
                state,
                max_chunk: MAX_STREAM_CHUNK,
            },
        )
    }

    pub fn capacity(&self) -> usize {
        lock(&self.state).capacity
    }

    pub fn is_closed(&self) -> bool {
        let state = lock(&self.state);
        state.closed || state.aborted || state.finished
    }
}

impl BodyStream for ChannelBody {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        let mut state = lock(&self.state);
        if let Some(chunk) = state.queue.pop_front() {
            if let Some(waker) = state.writer.take() {
                waker.wake();
            }
            return Poll::Ready(Some(Ok(chunk)));
        }
        if state.finished {
            return Poll::Ready(None);
        }
        if state.closed {
            state.finished = true;
            return Poll::Ready(None);
        }
        if state.aborted {
            state.aborted = false;
            state.finished = true;
            return Poll::Ready(Some(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "body sender dropped before close",
            ))));
        }
        state.reader = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl fmt::Debug for ChannelBody {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = lock(&self.state);
        formatter
            .debug_struct("ChannelBody")
            .field("queued", &state.queue.len())
            .field("capacity", &state.capacity)
            .field("closed", &state.closed)
            .field("aborted", &state.aborted)
            .finish()
    }
}

impl Drop for ChannelBody {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        state.finished = true;
        if let Some(waker) = state.writer.take() {
            waker.wake();
        }
    }
}

impl BodySender {
    pub async fn send(&mut self, chunk: Bytes) -> Result<(), BodySendError> {
        if chunk.len() > self.max_chunk {
            return Err(BodySendError::ChunkTooLarge);
        }
        let mut chunk = Some(chunk);
        poll_fn(move |cx| {
            let data = match chunk.as_ref() {
                Some(data) => data,
                None => return Poll::Ready(Err(BodySendError::Closed)),
            };
            let mut state = lock(&self.state);
            if state.closed || state.aborted || state.finished {
                return Poll::Ready(Err(BodySendError::Closed));
            }
            if state.queue.len() < state.capacity {
                state.queue.push_back(data.clone());
                chunk = None;
                if let Some(waker) = state.reader.take() {
                    waker.wake();
                }
                return Poll::Ready(Ok(()));
            }
            state.writer = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    pub fn close(&mut self) {
        let mut state = lock(&self.state);
        state.closed = true;
        if let Some(waker) = state.reader.take() {
            waker.wake();
        }
    }

    pub fn is_closed(&self) -> bool {
        let state = lock(&self.state);
        state.closed || state.aborted || state.finished
    }
}

impl fmt::Debug for BodySender {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = lock(&self.state);
        formatter
            .debug_struct("BodySender")
            .field("queued", &state.queue.len())
            .field("capacity", &state.capacity)
            .field("closed", &state.closed)
            .finish()
    }
}

impl Drop for BodySender {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        if state.closed || state.aborted || state.finished {
            return;
        }
        state.aborted = true;
        if let Some(waker) = state.reader.take() {
            waker.wake();
        }
    }
}

struct HandleState {
    stream: Box<dyn BodyStream + Send>,
    pending: Option<Bytes>,
    finished: bool,
}

#[derive(Clone)]
pub struct StreamHandle {
    inner: Arc<Mutex<HandleState>>,
}

impl StreamHandle {
    pub fn new<S>(stream: S) -> Self
    where
        S: BodyStream + Send + 'static,
    {
        Self::from_boxed(Box::new(stream))
    }

    pub fn from_boxed(stream: Box<dyn BodyStream + Send>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HandleState {
                stream,
                pending: None,
                finished: false,
            })),
        }
    }

    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        let mut state = lock(&self.inner);
        if let Some(pending) = state.pending.take() {
            if pending.len() > MAX_STREAM_CHUNK {
                state.pending = Some(pending.slice(MAX_STREAM_CHUNK..));
                return Poll::Ready(Some(Ok(pending.slice(..MAX_STREAM_CHUNK))));
            }
            return Poll::Ready(Some(Ok(pending)));
        }
        if state.finished {
            return Poll::Ready(None);
        }
        match state.stream.poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                if chunk.len() > MAX_STREAM_CHUNK {
                    state.pending = Some(chunk.slice(MAX_STREAM_CHUNK..));
                    Poll::Ready(Some(Ok(chunk.slice(..MAX_STREAM_CHUNK))))
                } else {
                    Poll::Ready(Some(Ok(chunk)))
                }
            }
            Poll::Ready(Some(Err(error))) => {
                state.finished = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                state.finished = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    pub async fn next(&mut self) -> Option<io::Result<Bytes>> {
        poll_fn(|cx| self.poll_next(cx)).await
    }
}

impl BodyStream for StreamHandle {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        StreamHandle::poll_next(self, cx)
    }
}

impl fmt::Debug for StreamHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = lock(&self.inner);
        formatter
            .debug_struct("StreamHandle")
            .field("pending", &state.pending.as_ref().map(Bytes::len))
            .field("finished", &state.finished)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SseEvent {
    event: Option<String>,
    data: Bytes,
    id: Option<String>,
    retry: Option<u64>,
}

impl SseEvent {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn event(mut self, event: impl Into<String>) -> Self {
        self.event = Some(event.into());
        self
    }

    pub fn data(mut self, data: impl Into<Bytes>) -> Self {
        self.data = data.into();
        self
    }

    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn retry(mut self, retry: u64) -> Self {
        self.retry = Some(retry);
        self
    }

    pub fn to_bytes(&self) -> Bytes {
        let mut output = BytesMut::new();
        if let Some(event) = &self.event {
            output.extend_from_slice(b"event: ");
            output.extend_from_slice(event.as_bytes());
            output.extend_from_slice(b"\n");
        }
        if let Some(id) = &self.id {
            output.extend_from_slice(b"id: ");
            output.extend_from_slice(id.as_bytes());
            output.extend_from_slice(b"\n");
        }
        if let Some(retry) = self.retry {
            output.extend_from_slice(b"retry: ");
            push_u64_dec(&mut output, retry);
            output.extend_from_slice(b"\n");
        }
        if self.data.is_empty() {
            output.extend_from_slice(b"data: \n");
        } else {
            for line in self.data.split(|byte| *byte == b'\n') {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                output.extend_from_slice(b"data: ");
                output.extend_from_slice(line);
                output.extend_from_slice(b"\n");
            }
        }
        output.extend_from_slice(b"\n");
        output.freeze()
    }
}

pub fn sse_body<I>(events: I) -> StreamBody
where
    I: IntoIterator<Item = SseEvent>,
{
    let chunks: Vec<Bytes> = events.into_iter().map(|event| event.to_bytes()).collect();
    StreamBody::from_iter(chunks)
}
