#![allow(dead_code)]

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use bytes::Bytes;
use silent_app::{BodyKind, Headers, Method, Request, RequestHead, Response, Version};

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

pub fn block_on<F>(future: F) -> F::Output
where
    F: Future,
{
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = Box::pin(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

pub fn request(method: Method, target: &str) -> Request {
    request_with_body(method, target, &[])
}

pub fn request_with_body(method: Method, target: &str, body: &[u8]) -> Request {
    let mut headers = Headers::new();
    if !body.is_empty() {
        let length = body.len().to_string();
        headers
            .append_str("content-length", &length)
            .expect("content-length");
    }
    request_with_headers(method, target, body, headers)
}

pub fn request_json(method: Method, target: &str, body: &str) -> Request {
    let mut headers = Headers::new();
    let length = body.len().to_string();
    headers
        .append_str("content-length", &length)
        .expect("content-length");
    headers
        .append_static("content-type", "application/json")
        .expect("content-type");
    request_with_headers(method, target, body.as_bytes(), headers)
}

pub fn request_with_headers(
    method: Method,
    target: &str,
    body: &[u8],
    headers: Headers,
) -> Request {
    let body_kind = if body.is_empty() {
        BodyKind::None
    } else {
        BodyKind::Fixed(body.len() as u64)
    };
    Request::new(
        RequestHead {
            method,
            target: Bytes::from(target.to_owned()),
            version: Version::Http11,
            headers,
            body: body_kind,
        },
        Bytes::copy_from_slice(body),
    )
}

pub fn body_text(response: &Response) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

pub fn header(response: &Response, name: &str) -> Option<String> {
    response
        .headers
        .get_str(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}
