use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use bytes::Bytes;
use silent_http::cache::{
    current_age, CacheConfig, CacheEntry, CacheStore, HttpCache, LookupResult, MemoryCacheStore,
};
use silent_http::{HeaderName, Headers, Method, StatusCode};

use crate::service::{Request, Response, Service};

pub struct CacheService<S, C: CacheStore = MemoryCacheStore> {
    inner: S,
    cache: Arc<Mutex<HttpCache<C>>>,
}

impl<S: Clone, C: CacheStore> Clone for CacheService<S, C> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            cache: Arc::clone(&self.cache),
        }
    }
}

impl<S> CacheService<S, MemoryCacheStore> {
    pub fn with_memory(inner: S, config: CacheConfig) -> Self {
        let store = MemoryCacheStore::new(config.max_entries, config.max_entry_bytes);
        Self::new(inner, config, store)
    }
}

impl<S, C: CacheStore> CacheService<S, C> {
    pub fn new(inner: S, config: CacheConfig, store: C) -> Self {
        Self {
            inner,
            cache: Arc::new(Mutex::new(HttpCache::new(store, config))),
        }
    }

    fn lock_cache(&self) -> MutexGuard<'_, HttpCache<C>> {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn target_string(request: &Request) -> String {
    String::from_utf8_lossy(request.head.target.as_ref()).into_owned()
}

fn add_validator(
    request_headers: &mut Headers,
    conditional_name: &str,
    entry_headers: &Headers,
    entry_name: &str,
) {
    if request_headers.contains_str(conditional_name) {
        return;
    }
    let Some(value) = entry_headers.get_str(entry_name) else {
        return;
    };
    if let Ok(name) = HeaderName::parse(conditional_name.as_bytes()) {
        request_headers.append(name, value.clone());
    }
}

fn response_from_entry(mut entry: CacheEntry, now: SystemTime) -> Response {
    let age = current_age(&entry.headers, entry.request_time, entry.response_time, now);
    let _ = entry.headers.insert_str("age", &age.as_secs().to_string());
    Response {
        status: entry.status,
        headers: entry.headers,
        body: entry.body,
        stream: None,
        upgrade: None,
    }
}

impl<S, C> CacheService<S, C>
where
    S: Service + Sync,
    C: CacheStore + Send,
{
    async fn handle_revalidate(
        &self,
        mut request: Request,
        method: Method,
        target: String,
        entry: CacheEntry,
        request_time: SystemTime,
    ) -> Response {
        let request_headers = request.head.headers.clone();
        add_validator(
            &mut request.head.headers,
            "if-none-match",
            &entry.headers,
            "etag",
        );
        add_validator(
            &mut request.head.headers,
            "if-modified-since",
            &entry.headers,
            "last-modified",
        );
        let response = self.inner.call(request).await;
        let response_time = SystemTime::now();
        if response.status == StatusCode::NOT_MODIFIED {
            let updated = {
                let mut cache = self.lock_cache();
                if method == Method::Head {
                    cache
                        .update_on_not_modified(
                            &Method::Get,
                            &target,
                            &request_headers,
                            &response.headers,
                            response_time,
                        )
                        .or_else(|| {
                            cache.update_on_not_modified(
                                &Method::Head,
                                &target,
                                &request_headers,
                                &response.headers,
                                response_time,
                            )
                        })
                } else {
                    cache.update_on_not_modified(
                        &method,
                        &target,
                        &request_headers,
                        &response.headers,
                        response_time,
                    )
                }
            };
            if let Some(mut entry) = updated {
                if method == Method::Head {
                    entry.body = Bytes::new();
                }
                return response_from_entry(entry, SystemTime::now());
            }
            return response;
        }
        if !response.is_stream() && !response.is_websocket() {
            let mut cache = self.lock_cache();
            cache.store(
                &method,
                &target,
                &request_headers,
                response.status,
                &response.headers,
                response.body.clone(),
                request_time,
                response_time,
            );
        }
        response
    }
}

impl<S, C> Service for CacheService<S, C>
where
    S: Service + Sync,
    C: CacheStore + Send,
{
    async fn call(&self, request: Request) -> Response {
        let method = request.head.method.clone();
        let target = target_string(&request);
        if !matches!(method, Method::Get | Method::Head) {
            let response = self.inner.call(request).await;
            if !method.is_safe() {
                let mut cache = self.lock_cache();
                cache.invalidate(&method, &target, Some(&response.headers));
            }
            return response;
        }
        let request_time = SystemTime::now();
        let lookup = {
            let mut cache = self.lock_cache();
            cache.lookup(&method, &target, &request.head.headers, request_time)
        };
        match lookup {
            LookupResult::Fresh(mut entry) => {
                if method == Method::Head {
                    entry.body = Bytes::new();
                }
                response_from_entry(entry, SystemTime::now())
            }
            LookupResult::Revalidate(entry) => {
                self.handle_revalidate(request, method, target, entry, request_time)
                    .await
            }
            LookupResult::Miss => {
                let request_headers = request.head.headers.clone();
                let response = self.inner.call(request).await;
                let response_time = SystemTime::now();
                if !response.is_stream() && !response.is_websocket() {
                    let mut cache = self.lock_cache();
                    cache.store(
                        &method,
                        &target,
                        &request_headers,
                        response.status,
                        &response.headers,
                        response.body.clone(),
                        request_time,
                        response_time,
                    );
                }
                response
            }
            LookupResult::OnlyIfCachedMiss => Response::empty(StatusCode::GATEWAY_TIMEOUT),
            LookupResult::MethodNotCacheable => {
                let response = self.inner.call(request).await;
                if !method.is_safe() {
                    let mut cache = self.lock_cache();
                    cache.invalidate(&method, &target, Some(&response.headers));
                }
                response
            }
        }
    }
}
