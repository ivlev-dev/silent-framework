#![allow(async_fn_in_trait)]

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use bytes::Bytes;
use silent_http::cache::{CacheConfig, CacheEntry, CacheKey, CacheStore, MemoryCacheStore};
use silent_http::{BodyKind, Headers, Method, RequestHead, StatusCode, StreamBody, Version};
use silent_httpd::cache_service::CacheService;
use silent_httpd::{Request, Response, Service};

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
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

fn request(method: Method, target: &str, headers: Headers) -> Request {
    Request::new(
        RequestHead {
            method,
            target: Bytes::from(target.to_owned()),
            version: Version::Http11,
            headers,
            body: BodyKind::None,
        },
        Bytes::new(),
    )
}

fn get(target: &str) -> Request {
    request(Method::Get, target, Headers::new())
}

struct TestService<F> {
    calls: Arc<AtomicUsize>,
    handler: F,
}

fn test_service<F>(handler: F) -> (TestService<F>, Arc<AtomicUsize>)
where
    F: Fn(Request) -> Response + Send + Sync,
{
    let calls = Arc::new(AtomicUsize::new(0));
    (
        TestService {
            calls: Arc::clone(&calls),
            handler,
        },
        calls,
    )
}

impl<F> Service for TestService<F>
where
    F: Fn(Request) -> Response + Send + Sync,
{
    async fn call(&self, request: Request) -> Response {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.handler)(request)
    }
}

#[test]
fn fresh_get_is_served_from_cache() {
    let (inner, calls) = test_service(|_| {
        Response::text("hello")
            .header("cache-control", "max-age=60")
            .header("x-origin", "inner")
    });
    let service = CacheService::with_memory(inner, CacheConfig::default());
    let first = block_on(service.call(get("/resource")));
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.body, Bytes::from_static(b"hello"));
    assert_eq!(
        first.headers.get_str("x-origin").unwrap().as_bytes(),
        b"inner"
    );
    let second = block_on(service.call(get("/resource")));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.body, Bytes::from_static(b"hello"));
    assert_eq!(
        second.headers.get_str("x-origin").unwrap().as_bytes(),
        b"inner"
    );
    assert!(second.headers.contains_str("age"));
}

#[test]
fn head_reuses_cached_get_entry() {
    let (inner, calls) =
        test_service(|_| Response::text("payload").header("cache-control", "max-age=60"));
    let service = CacheService::with_memory(inner, CacheConfig::default());
    let get_response = block_on(service.call(get("/item")));
    assert_eq!(get_response.body, Bytes::from_static(b"payload"));
    let head_response = block_on(service.call(request(Method::Head, "/item", Headers::new())));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(head_response.status, StatusCode::OK);
    assert!(head_response.body.is_empty());
}

#[test]
fn vary_mismatch_and_match() {
    let (inner, calls) = test_service(|req| {
        let language = req
            .head
            .headers
            .get_str("accept-language")
            .map(|value| value.as_bytes().to_vec())
            .unwrap_or_default();
        let body = if language == b"en" {
            "english"
        } else {
            "french"
        };
        Response::text(body)
            .header("cache-control", "max-age=60")
            .header("vary", "accept-language")
    });
    let service = CacheService::with_memory(inner, CacheConfig::default());

    let mut en_headers = Headers::new();
    en_headers
        .append_str("accept-language", "en")
        .expect("header");
    let first = block_on(service.call(request(Method::Get, "/vary", en_headers)));
    assert_eq!(first.body, Bytes::from_static(b"english"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let mut en_headers = Headers::new();
    en_headers
        .append_str("accept-language", "en")
        .expect("header");
    let second = block_on(service.call(request(Method::Get, "/vary", en_headers)));
    assert_eq!(second.body, Bytes::from_static(b"english"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let mut fr_headers = Headers::new();
    fr_headers
        .append_str("accept-language", "fr")
        .expect("header");
    let third = block_on(service.call(request(Method::Get, "/vary", fr_headers)));
    assert_eq!(third.body, Bytes::from_static(b"french"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let mut fr_headers = Headers::new();
    fr_headers
        .append_str("accept-language", "fr")
        .expect("header");
    let fourth = block_on(service.call(request(Method::Get, "/vary", fr_headers)));
    assert_eq!(fourth.body, Bytes::from_static(b"french"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn no_store_response_is_not_cached() {
    let (inner, calls) =
        test_service(|_| Response::text("secret").header("cache-control", "no-store, max-age=60"));
    let service = CacheService::with_memory(inner, CacheConfig::default());
    let first = block_on(service.call(get("/secret")));
    let second = block_on(service.call(get("/secret")));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(first.body, Bytes::from_static(b"secret"));
    assert_eq!(second.body, Bytes::from_static(b"secret"));
}

#[test]
fn only_if_cached_miss_returns_gateway_timeout() {
    let (inner, calls) =
        test_service(|_| Response::text("should-not-run").header("cache-control", "max-age=60"));
    let service = CacheService::with_memory(inner, CacheConfig::default());
    let mut headers = Headers::new();
    headers
        .append_str("cache-control", "only-if-cached")
        .expect("header");
    let response = block_on(service.call(request(Method::Get, "/missing", headers)));
    assert_eq!(response.status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn unsafe_post_invalidates_cache() {
    let (inner, calls) = test_service(|req| match &req.head.method {
        Method::Post => Response::text("updated")
            .header("location", "/other")
            .status(StatusCode::CREATED),
        _ => {
            let target = String::from_utf8_lossy(req.head.target.as_ref()).into_owned();
            Response::text(target).header("cache-control", "max-age=60")
        }
    });
    let service = CacheService::with_memory(inner, CacheConfig::default());

    let first = block_on(service.call(get("/resource")));
    assert_eq!(first.body, Bytes::from_static(b"/resource"));
    let other = block_on(service.call(get("/other")));
    assert_eq!(other.body, Bytes::from_static(b"/other"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let post = block_on(service.call(request(Method::Post, "/resource", Headers::new())));
    assert_eq!(post.status, StatusCode::CREATED);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let after_resource = block_on(service.call(get("/resource")));
    assert_eq!(after_resource.body, Bytes::from_static(b"/resource"));
    assert_eq!(calls.load(Ordering::SeqCst), 4);

    let after_other = block_on(service.call(get("/other")));
    assert_eq!(after_other.body, Bytes::from_static(b"/other"));
    assert_eq!(calls.load(Ordering::SeqCst), 5);
}

#[test]
fn streaming_response_is_not_cached() {
    let (inner, calls) = test_service(|_| {
        let mut headers = Headers::new();
        headers
            .append_str("cache-control", "max-age=60")
            .expect("header");
        let body = StreamBody::from_iter(vec![Bytes::from_static(b"chunk")]);
        Response::stream(StatusCode::OK, headers, body)
    });
    let service = CacheService::with_memory(inner, CacheConfig::default());
    let first = block_on(service.call(get("/stream")));
    assert!(first.is_stream());
    let second = block_on(service.call(get("/stream")));
    assert!(second.is_stream());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn revalidation_returns_cached_body_on_not_modified() {
    let (inner, calls) = test_service(|req| {
        let conditional = req
            .head
            .headers
            .get_str("if-none-match")
            .map(|value| value.as_bytes().to_vec());
        if conditional.as_deref() == Some(b"\"v1\"") {
            Response::empty(StatusCode::NOT_MODIFIED)
                .header("etag", "\"v1\"")
                .header("cache-control", "max-age=60")
                .header("x-revalidated", "yes")
        } else {
            Response::text("cached-body")
                .header("etag", "\"v1\"")
                .header("cache-control", "max-age=0")
                .header("x-origin", "first")
        }
    });
    let service = CacheService::with_memory(inner, CacheConfig::default());
    let first = block_on(service.call(get("/etag")));
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.body, Bytes::from_static(b"cached-body"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let second = block_on(service.call(get("/etag")));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.body, Bytes::from_static(b"cached-body"));
    assert_eq!(
        second.headers.get_str("x-revalidated").unwrap().as_bytes(),
        b"yes"
    );
    assert_eq!(
        second.headers.get_str("x-origin").unwrap().as_bytes(),
        b"first"
    );

    let third = block_on(service.call(get("/etag")));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(third.status, StatusCode::OK);
    assert_eq!(third.body, Bytes::from_static(b"cached-body"));
}

struct CountingStore {
    inner: MemoryCacheStore,
    gets: Arc<AtomicUsize>,
    puts: Arc<AtomicUsize>,
    invalidations: Arc<AtomicUsize>,
}

impl CacheStore for CountingStore {
    fn get(&mut self, key: &CacheKey) -> Option<CacheEntry> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(key)
    }

    fn put(&mut self, key: CacheKey, entry: CacheEntry) {
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.inner.put(key, entry);
    }

    fn remove(&mut self, key: &CacheKey) {
        self.inner.remove(key);
    }

    fn invalidate_uri(&mut self, target: &str) {
        self.invalidations.fetch_add(1, Ordering::SeqCst);
        self.inner.invalidate_uri(target);
    }
}

#[test]
fn custom_cache_store_is_used() {
    let gets = Arc::new(AtomicUsize::new(0));
    let puts = Arc::new(AtomicUsize::new(0));
    let invalidations = Arc::new(AtomicUsize::new(0));
    let store = CountingStore {
        inner: MemoryCacheStore::default(),
        gets: Arc::clone(&gets),
        puts: Arc::clone(&puts),
        invalidations: Arc::clone(&invalidations),
    };
    let (inner, calls) = test_service(|req| match &req.head.method {
        Method::Post => Response::text("mutated"),
        _ => Response::text("stored").header("cache-control", "max-age=60"),
    });
    let service = CacheService::new(inner, CacheConfig::default(), store);

    let first = block_on(service.call(get("/custom")));
    assert_eq!(first.body, Bytes::from_static(b"stored"));
    let second = block_on(service.call(get("/custom")));
    assert_eq!(second.body, Bytes::from_static(b"stored"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(puts.load(Ordering::SeqCst), 1);
    assert!(gets.load(Ordering::SeqCst) >= 2);

    let _ = block_on(service.call(request(Method::Post, "/custom", Headers::new())));
    assert!(invalidations.load(Ordering::SeqCst) >= 1);
    let third = block_on(service.call(get("/custom")));
    assert_eq!(third.body, Bytes::from_static(b"stored"));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}
