use bytes::Bytes;
use silent_http::conditional::{
    evaluate_if_range, evaluate_preconditions, ETag, HttpDate, IfRangeResult, PreconditionResult,
};
use silent_http::range::{
    build_multipart_response, build_single_response, build_unsatisfiable_response,
    insert_accept_ranges, multipart_boundary, resolve_request, RangeResolution, RangeResponse,
};
use silent_http::{Headers, Method, StatusCode};

use crate::service::{Request, Response};

const PRESERVED_ON_304: [&str; 4] = ["etag", "last-modified", "cache-control", "vary"];
const REBUILT_ON_PARTIAL: [&str; 4] = [
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResponseValidators {
    pub etag: Option<ETag>,
    pub last_modified: Option<HttpDate>,
}

impl ResponseValidators {
    pub fn new(etag: Option<ETag>, last_modified: Option<HttpDate>) -> Self {
        Self {
            etag,
            last_modified,
        }
    }

    pub fn empty() -> Self {
        Self::default()
    }
}

pub fn apply_semantics(
    request: &Request,
    response: Response,
    validators: &ResponseValidators,
    now: HttpDate,
) -> Response {
    if response.stream.is_some() || response.upgrade.is_some() {
        return response;
    }
    if response.status != StatusCode::OK {
        return response;
    }
    let mut response = response;
    match evaluate_preconditions(
        &request.head.headers,
        &request.head.method,
        validators.etag.as_ref(),
        validators.last_modified,
        true,
        now,
    ) {
        PreconditionResult::NotModified => {
            publish_validators(&mut response.headers, validators);
            return not_modified(&response);
        }
        PreconditionResult::PreconditionFailed => {
            publish_validators(&mut response.headers, validators);
            return precondition_failed(&response);
        }
        PreconditionResult::Proceed => {}
    }
    let is_head = match request.head.method {
        Method::Get => false,
        Method::Head => true,
        _ => return response,
    };
    let representation = std::mem::replace(&mut response.body, Bytes::new());
    let representation_len = representation.len() as u64;

    publish_validators(&mut response.headers, validators);
    if !response.headers.contains_str("accept-ranges") {
        insert_accept_ranges(&mut response.headers);
    }

    let if_range = evaluate_if_range(
        &request.head.headers,
        validators.etag.as_ref(),
        validators.last_modified,
    );
    if matches!(if_range, IfRangeResult::Match | IfRangeResult::Absent) {
        match resolve_request(
            &request.head.method,
            &request.head.headers,
            representation_len,
        ) {
            RangeResolution::Unsatisfiable { len } => {
                return range_unsatisfiable(&response, len);
            }
            RangeResolution::Single(range) => {
                let content_type = content_type_of(&response.headers);
                if let Ok(built) =
                    build_single_response(range, representation_len, &content_type, &representation)
                {
                    return partial_content(&response, built, is_head);
                }
            }
            RangeResolution::Multiple(ranges) => {
                let content_type = content_type_of(&response.headers);
                let boundary = multipart_boundary(boundary_seed(validators, &representation));
                if let Ok(built) = build_multipart_response(
                    &ranges,
                    representation_len,
                    &content_type,
                    &representation,
                    &boundary,
                ) {
                    return partial_content(&response, built, is_head);
                }
            }
            RangeResolution::Ignore => {}
        }
    }

    if !response.headers.contains_str("content-length") {
        let _ = response
            .headers
            .insert_str("content-length", &representation_len.to_string());
    }
    response.body = representation;
    response
}

fn publish_validators(headers: &mut Headers, validators: &ResponseValidators) {
    if let Some(etag) = &validators.etag {
        if !headers.contains_str("etag") {
            let _ = headers.insert_str("etag", &etag.to_string());
        }
    }
    if let Some(last_modified) = validators.last_modified {
        if !headers.contains_str("last-modified") {
            let _ = headers.insert_str("last-modified", &last_modified.to_string());
        }
    }
}

fn copy_values(from: &Headers, to: &mut Headers, name: &str) {
    for value in from.get_all_str(name) {
        if let Ok(text) = value.to_str() {
            let _ = to.append_str(name, text);
        }
    }
}

fn empty_response(status: StatusCode, headers: Headers) -> Response {
    Response {
        status,
        headers,
        body: Bytes::new(),
        stream: None,
        upgrade: None,
    }
}

fn not_modified(response: &Response) -> Response {
    let mut headers = Headers::new();
    for name in PRESERVED_ON_304 {
        copy_values(&response.headers, &mut headers, name);
    }
    empty_response(StatusCode::NOT_MODIFIED, headers)
}

fn precondition_failed(response: &Response) -> Response {
    let mut headers = Headers::new();
    copy_values(&response.headers, &mut headers, "etag");
    copy_values(&response.headers, &mut headers, "last-modified");
    empty_response(StatusCode::PRECONDITION_FAILED, headers)
}

fn apply_built_headers(target: &mut Headers, built: &Headers) {
    for name in REBUILT_ON_PARTIAL {
        target.remove_str(name);
        if let Some(value) = built.get_str(name) {
            if let Ok(text) = value.to_str() {
                let _ = target.insert_str(name, text);
            }
        }
    }
}

fn range_unsatisfiable(response: &Response, representation_len: u64) -> Response {
    let built = build_unsatisfiable_response(representation_len);
    let mut headers = response.headers.clone();
    apply_built_headers(&mut headers, &built.headers);
    empty_response(StatusCode::RANGE_NOT_SATISFIABLE, headers)
}

fn partial_content(response: &Response, built: RangeResponse, is_head: bool) -> Response {
    let mut headers = response.headers.clone();
    apply_built_headers(&mut headers, &built.headers);
    Response {
        status: StatusCode::PARTIAL_CONTENT,
        headers,
        body: if is_head { Bytes::new() } else { built.body },
        stream: None,
        upgrade: None,
    }
}

fn content_type_of(headers: &Headers) -> String {
    headers
        .get_str("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

fn boundary_seed(validators: &ResponseValidators, representation: &Bytes) -> u64 {
    fn mix(hash: &mut u64, bytes: &[u8]) {
        for &byte in bytes {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }

    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    if let Some(etag) = &validators.etag {
        mix(&mut hash, etag.opaque_tag().as_bytes());
    }
    if let Some(last_modified) = validators.last_modified {
        mix(&mut hash, &last_modified.as_unix_timestamp().to_le_bytes());
    }
    mix(&mut hash, &representation.len().to_le_bytes());
    mix(&mut hash, representation);
    hash
}
