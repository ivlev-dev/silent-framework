use std::future::poll_fn;
use std::io;
use std::task::{Context, Poll, Waker};

use bytes::Bytes;
use silent_http::{
    sse_body, BodySendError, BodyStream, ChannelBody, SseEvent, StreamBody, StreamHandle,
    MAX_STREAM_CHUNK,
};
use silent_io::Runtime;

fn collect<S: BodyStream>(stream: &mut S) -> Vec<Bytes> {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut chunks = Vec::new();
    loop {
        match stream.poll_next(&mut context) {
            Poll::Ready(Some(Ok(chunk))) => chunks.push(chunk),
            Poll::Ready(Some(Err(error))) => panic!("stream error: {error}"),
            Poll::Ready(None) => return chunks,
            Poll::Pending => panic!("stream unexpectedly pending"),
        }
    }
}

fn concat(chunks: &[Bytes]) -> Vec<u8> {
    chunks
        .iter()
        .flat_map(|chunk| chunk.iter().copied())
        .collect()
}

#[test]
fn sse_event_encodes_all_fields() {
    let event = SseEvent::new()
        .event("update")
        .id("42")
        .retry(3000)
        .data("hello\nworld");
    assert_eq!(
        event.to_bytes(),
        Bytes::from_static(b"event: update\nid: 42\nretry: 3000\ndata: hello\ndata: world\n\n")
    );
}

#[test]
fn sse_event_without_data_emits_empty_data_line() {
    let event = SseEvent::new().event("ping");
    assert_eq!(
        event.to_bytes(),
        Bytes::from_static(b"event: ping\ndata: \n\n")
    );
}

#[test]
fn sse_body_streams_events() {
    let mut body = sse_body(vec![
        SseEvent::new().data("one"),
        SseEvent::new().id("7").data("two"),
    ]);
    let chunks = collect(&mut body);
    assert_eq!(concat(&chunks), b"data: one\n\nid: 7\ndata: two\n\n");
}

#[test]
fn channel_body_sends_with_backpressure_and_closes() {
    let runtime = Runtime::new().expect("runtime");
    runtime
        .block_on(async {
            let (mut body, mut sender) = ChannelBody::pair(1);
            let producer = silent_io::spawn(async move {
                for chunk in [b"a".as_slice(), b"b", b"c"] {
                    sender
                        .send(Bytes::copy_from_slice(chunk))
                        .await
                        .expect("send");
                }
                sender.close();
            });
            let mut chunks = Vec::new();
            while let Some(chunk) = poll_fn(|cx| body.poll_next(cx)).await {
                chunks.push(chunk.expect("chunk"));
            }
            producer.await.expect("producer");
            assert_eq!(concat(&chunks), b"abc");
        })
        .expect("block_on");
}

#[test]
fn channel_body_reports_closed_receiver() {
    let runtime = Runtime::new().expect("runtime");
    runtime
        .block_on(async {
            let (body, mut sender) = ChannelBody::pair(1);
            drop(body);
            assert_eq!(
                sender.send(Bytes::from_static(b"x")).await,
                Err(BodySendError::Closed)
            );
        })
        .expect("block_on");
}

#[test]
fn channel_body_reports_dropped_sender() {
    let runtime = Runtime::new().expect("runtime");
    runtime
        .block_on(async {
            let (mut body, mut sender) = ChannelBody::pair(1);
            sender
                .send(Bytes::from_static(b"first"))
                .await
                .expect("send");
            drop(sender);
            let waker = Waker::noop();
            let mut context = Context::from_waker(waker);
            assert!(matches!(
                body.poll_next(&mut context),
                Poll::Ready(Some(Ok(chunk))) if chunk == Bytes::from_static(b"first")
            ));
            assert!(matches!(
                body.poll_next(&mut context),
                Poll::Ready(Some(Err(_)))
            ));
            assert!(matches!(body.poll_next(&mut context), Poll::Ready(None)));
        })
        .expect("block_on");
}

#[test]
fn channel_body_rejects_large_chunks() {
    let runtime = Runtime::new().expect("runtime");
    runtime
        .block_on(async {
            let (_body, mut sender) = ChannelBody::pair(1);
            let chunk = Bytes::from(vec![0_u8; MAX_STREAM_CHUNK + 1]);
            assert_eq!(sender.send(chunk).await, Err(BodySendError::ChunkTooLarge));
        })
        .expect("block_on");
}

#[test]
fn stream_handle_splits_oversized_chunks() {
    let data = Bytes::from(vec![7_u8; MAX_STREAM_CHUNK + 10]);
    let mut handle = StreamHandle::new(StreamBody::from_iter(vec![data.clone()]));
    let chunks = collect(&mut handle);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].len(), MAX_STREAM_CHUNK);
    assert_eq!(chunks[1].len(), 10);
    assert_eq!(concat(&chunks), data);
}

#[test]
fn empty_stream_ends_immediately() {
    let mut body = StreamBody::empty();
    assert!(collect(&mut body).is_empty());
}

#[test]
fn stream_error_is_propagated() {
    let mut body = StreamBody::from_fn(|_| {
        Poll::Ready(Some(Err(io::Error::new(io::ErrorKind::BrokenPipe, "boom"))))
    });
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    assert!(matches!(
        body.poll_next(&mut context),
        Poll::Ready(Some(Err(error))) if error.kind() == io::ErrorKind::BrokenPipe
    ));
}
