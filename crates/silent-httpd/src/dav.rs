use std::fmt;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use silent_dav::{
    DavBackend, DavMethod, DavPath, DavRequest, DavResponse, DavService, Depth, IfHeader, Limits,
    MemoryDav,
};
use silent_http::{Headers, StatusCode};

use crate::service::{Request, Response, Service};

pub struct DavHttpService<B: DavBackend + Send + Sync + 'static> {
    inner: Arc<Mutex<DavService<B>>>,
    limits: Limits,
}

impl<B: DavBackend + Send + Sync + 'static> Clone for DavHttpService<B> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            limits: self.limits,
        }
    }
}

impl<B: DavBackend + Send + Sync + 'static> fmt::Debug for DavHttpService<B> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DavHttpService")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl<B: DavBackend + Send + Sync + 'static> DavHttpService<B> {
    pub fn new(backend: B) -> Self {
        Self::from_service(DavService::new(backend))
    }

    pub fn with_limits(backend: B, limits: Limits) -> Self {
        Self::from_service(DavService::with_limits(backend, limits))
    }

    pub fn from_service(service: DavService<B>) -> Self {
        let limits = service.limits();
        Self {
            inner: Arc::new(Mutex::new(service)),
            limits,
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }
}

impl DavHttpService<MemoryDav> {
    pub fn memory() -> Self {
        Self::new(MemoryDav::new())
    }
}

impl<B: DavBackend + Send + Sync + 'static> Service for DavHttpService<B> {
    async fn call(&self, request: Request) -> Response {
        let dav_request = match to_dav_request(&request, self.limits) {
            Ok(dav_request) => dav_request,
            Err(error) => return error.into_response(),
        };
        let mut service = match self.inner.lock() {
            Ok(service) => service,
            Err(poisoned) => poisoned.into_inner(),
        };
        to_http_response(service.handle(dav_request))
    }
}

enum MappingError {
    BadRequest,
    MethodNotAllowed,
}

impl MappingError {
    fn into_response(self) -> Response {
        match self {
            Self::BadRequest => bad_request(),
            Self::MethodNotAllowed => method_not_allowed(),
        }
    }
}

fn to_dav_request(request: &Request, limits: Limits) -> Result<DavRequest, MappingError> {
    let method = DavMethod::parse(request.head.method.as_str())
        .map_err(|_| MappingError::MethodNotAllowed)?;
    build_dav_request(request, limits, method).map_err(|()| MappingError::BadRequest)
}

fn build_dav_request(
    request: &Request,
    limits: Limits,
    method: DavMethod,
) -> Result<DavRequest, ()> {
    let path_text = std::str::from_utf8(request.head.path()).map_err(|_| ())?;
    let path = DavPath::parse(path_text).map_err(|_| ())?;

    let depth = match header_text(request, "depth")? {
        Some(value) => Some(Depth::parse(value).map_err(|_| ())?),
        None => None,
    };
    let overwrite = match header_text(request, "overwrite")? {
        Some(value) => Some(parse_overwrite(value)?),
        None => None,
    };
    let destination = match header_text(request, "destination")? {
        Some(value) => Some(extract_dav_path(value).ok_or(())?),
        None => None,
    };
    let mut if_header = match header_text(request, "if")? {
        Some(value) => Some(IfHeader::parse(value, limits).map_err(|_| ())?),
        None => None,
    };
    if let Some(value) = header_text(request, "lock-token")? {
        let synthetic = parse_lock_token(value, limits)?;
        match if_header.as_mut() {
            Some(existing) => existing.lists.extend(synthetic.lists),
            None => if_header = Some(synthetic),
        }
    }
    let content_type = header_text(request, "content-type")?.map(str::to_string);
    let timeout = match header_text(request, "timeout")? {
        Some(value) => parse_timeout(value)?,
        None => None,
    };

    let mut dav_request = DavRequest::new(method, path);
    dav_request.depth = depth;
    dav_request.overwrite = overwrite;
    dav_request.destination = destination;
    dav_request.if_header = if_header;
    dav_request.content_type = content_type;
    dav_request.body = request.body.to_vec();
    dav_request.timeout = timeout;
    Ok(dav_request)
}

fn header_text<'a>(request: &'a Request, name: &str) -> Result<Option<&'a str>, ()> {
    request
        .head
        .headers
        .get_str(name)
        .map(|value| value.to_str().map_err(|_| ()))
        .transpose()
}

fn parse_overwrite(value: &str) -> Result<bool, ()> {
    match value.trim() {
        value if value.eq_ignore_ascii_case("t") => Ok(true),
        value if value.eq_ignore_ascii_case("f") => Ok(false),
        _ => Err(()),
    }
}

fn extract_dav_path(value: &str) -> Option<DavPath> {
    let value = value.trim();
    let value = match value.find(['?', '#']) {
        Some(index) => value.get(..index)?,
        None => value,
    };
    let raw_path = if value.starts_with('/') {
        value
    } else {
        let (_, rest) = value.split_once("://")?;
        match rest.find('/') {
            Some(index) => rest.get(index..)?,
            None => "/",
        }
    };
    DavPath::parse(raw_path).ok()
}

fn parse_lock_token(value: &str, limits: Limits) -> Result<IfHeader, ()> {
    let value = value.trim();
    let token = if value.len() >= 2 && value.starts_with('<') && value.ends_with('>') {
        value.get(1..value.len() - 1).ok_or(())?
    } else {
        value
    };
    if token.is_empty()
        || token.chars().any(|character| {
            character.is_whitespace()
                || character.is_control()
                || character == '<'
                || character == '>'
        })
    {
        return Err(());
    }
    IfHeader::parse(&format!("(<{token}>)"), limits).map_err(|_| ())
}

fn parse_timeout(value: &str) -> Result<Option<u64>, ()> {
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if part.eq_ignore_ascii_case("infinite") {
            return Ok(None);
        }
        let seconds = match part.split_once('-') {
            Some((unit, amount)) if unit.eq_ignore_ascii_case("second") => {
                amount.parse::<u64>().ok()
            }
            Some(_) => None,
            None => part.parse::<u64>().ok(),
        };
        return seconds.map(Some).ok_or(());
    }
    Err(())
}

fn to_http_response(response: DavResponse) -> Response {
    let status = StatusCode::try_from_u16(response.status.code())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut headers = Headers::new();
    for (name, value) in response.headers {
        let _ = headers.append_str(&name, &value);
    }
    Response {
        status,
        headers,
        body: Bytes::from(response.body),
        stream: None,
        upgrade: None,
    }
}

fn bad_request() -> Response {
    Response::empty(StatusCode::BAD_REQUEST)
}

fn method_not_allowed() -> Response {
    Response::empty(StatusCode::METHOD_NOT_ALLOWED)
}
