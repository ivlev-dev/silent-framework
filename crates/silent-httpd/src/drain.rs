use std::future::{poll_fn, Future};
use std::io;
use std::net::SocketAddr;
use std::pin::pin;
use std::task::Poll;
use std::time::Instant;

use bytes::BytesMut;
use silent_io::{TcpListener, TcpStream};

use crate::shutdown::Shutdown;
use crate::transport::Transport;

pub(crate) async fn read_or_shutdown<T: Transport>(
    transport: &mut T,
    buffer: &mut [u8],
    shutdown: &Shutdown,
) -> io::Result<Option<usize>> {
    let mut read = pin!(transport.read(buffer));
    let mut wait = pin!(shutdown.wait());
    poll_fn(|context| {
        if wait.as_mut().poll(context).is_ready() {
            return Poll::Ready(Ok(None));
        }
        match read.as_mut().poll(context) {
            Poll::Ready(result) => Poll::Ready(result.map(Some)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

pub(crate) async fn read_or_deadline<T: Transport>(
    transport: &mut T,
    buffer: &mut [u8],
    deadline: Instant,
) -> io::Result<Option<usize>> {
    let now = Instant::now();
    if now >= deadline {
        return Ok(None);
    }
    let remaining = deadline.saturating_duration_since(now);
    let mut read = pin!(transport.read(buffer));
    let mut timer = pin!(silent_io::sleep(remaining));
    poll_fn(|context| {
        match timer.as_mut().poll(context) {
            Poll::Ready(_) => return Poll::Ready(Ok(None)),
            Poll::Pending => {}
        }
        match read.as_mut().poll(context) {
            Poll::Ready(result) => Poll::Ready(result.map(Some)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

pub(crate) async fn read_buf_or_shutdown<T: Transport>(
    transport: &mut T,
    buffer: &mut BytesMut,
    limit: usize,
    shutdown: &Shutdown,
) -> io::Result<Option<usize>> {
    let mut read = pin!(transport.read_buf_limited(buffer, limit));
    let mut wait = pin!(shutdown.wait());
    poll_fn(|context| {
        if wait.as_mut().poll(context).is_ready() {
            return Poll::Ready(Ok(None));
        }
        match read.as_mut().poll(context) {
            Poll::Ready(result) => Poll::Ready(result.map(Some)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

pub(crate) async fn read_buf_or_deadline<T: Transport>(
    transport: &mut T,
    buffer: &mut BytesMut,
    limit: usize,
    deadline: Instant,
) -> io::Result<Option<usize>> {
    let now = Instant::now();
    if now >= deadline {
        return Ok(None);
    }
    let remaining = deadline.saturating_duration_since(now);
    let mut read = pin!(transport.read_buf_limited(buffer, limit));
    let mut timer = pin!(silent_io::sleep(remaining));
    poll_fn(|context| {
        match timer.as_mut().poll(context) {
            Poll::Ready(_) => return Poll::Ready(Ok(None)),
            Poll::Pending => {}
        }
        match read.as_mut().poll(context) {
            Poll::Ready(result) => Poll::Ready(result.map(Some)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

pub(crate) async fn accept_or_shutdown(
    listener: &TcpListener,
    shutdown: &Shutdown,
) -> Result<Option<(TcpStream, SocketAddr)>, silent_io::Error> {
    let mut accept = pin!(listener.accept());
    let mut wait = pin!(shutdown.wait());
    poll_fn(|context| {
        if wait.as_mut().poll(context).is_ready() {
            return Poll::Ready(Ok(None));
        }
        match accept.as_mut().poll(context) {
            Poll::Ready(result) => Poll::Ready(result.map(Some)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}
