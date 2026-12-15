use bytes::Bytes;

use crate::conditional::{
    evaluate_if_range, evaluate_preconditions, ETag, HttpDate, IfRangeResult, PreconditionResult,
};
use crate::headers::Headers;
use crate::method::Method;
use crate::range::{
    build_multipart_response, build_single_response, build_unsatisfiable_response,
    insert_accept_ranges, multipart_boundary, resolve_request, RangeResolution,
};
use crate::status::StatusCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Representation<'a> {
    pub content_type: &'a str,
    pub body: &'a [u8],
    pub etag: Option<&'a ETag>,
    pub last_modified: Option<HttpDate>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepresentationResponse {
    pub status: StatusCode,
    pub headers: Headers,
    pub body: Bytes,
}

fn is_head(method: &Method) -> bool {
    method == &Method::Head
}

fn with_validators(headers: &mut Headers, resource: &Representation<'_>) {
    if let Some(etag) = resource.etag {
        let _ = headers.insert_str("ETag", &etag.to_string());
    }
    if let Some(last_modified) = resource.last_modified {
        let _ = headers.insert_str("Last-Modified", &last_modified.to_string());
    }
}

fn validator_only_response(
    status: StatusCode,
    resource: &Representation<'_>,
) -> RepresentationResponse {
    let mut headers = Headers::new();
    insert_accept_ranges(&mut headers);
    with_validators(&mut headers, resource);
    RepresentationResponse {
        status,
        headers,
        body: Bytes::new(),
    }
}

fn full_response(method: &Method, resource: &Representation<'_>) -> RepresentationResponse {
    let mut headers = Headers::new();
    insert_accept_ranges(&mut headers);
    with_validators(&mut headers, resource);
    let _ = headers.insert_str("Content-Type", resource.content_type);
    let _ = headers.insert_str("Content-Length", &resource.body.len().to_string());
    let body = if is_head(method) {
        Bytes::new()
    } else {
        Bytes::copy_from_slice(resource.body)
    };
    RepresentationResponse {
        status: StatusCode::OK,
        headers,
        body,
    }
}

pub fn build(
    method: &Method,
    request_headers: &Headers,
    resource: Representation<'_>,
    now: HttpDate,
) -> RepresentationResponse {
    match evaluate_preconditions(
        request_headers,
        method,
        resource.etag,
        resource.last_modified,
        true,
        now,
    ) {
        PreconditionResult::NotModified => {
            return validator_only_response(StatusCode::NOT_MODIFIED, &resource)
        }
        PreconditionResult::PreconditionFailed => {
            return validator_only_response(StatusCode::PRECONDITION_FAILED, &resource)
        }
        PreconditionResult::Proceed => {}
    }

    let range_requested =
        matches!(method, Method::Get | Method::Head) && request_headers.contains_str("range");
    if range_requested
        && matches!(
            evaluate_if_range(request_headers, resource.etag, resource.last_modified),
            IfRangeResult::Absent | IfRangeResult::Match
        )
    {
        let representation_len = resource.body.len() as u64;
        match resolve_request(method, request_headers, representation_len) {
            RangeResolution::Single(range) => {
                if let Ok(mut partial) = build_single_response(
                    range,
                    representation_len,
                    resource.content_type,
                    resource.body,
                ) {
                    with_validators(&mut partial.headers, &resource);
                    if is_head(method) {
                        partial.body = Bytes::new();
                    }
                    return RepresentationResponse {
                        status: partial.status,
                        headers: partial.headers,
                        body: partial.body,
                    };
                }
                return full_response(method, &resource);
            }
            RangeResolution::Multiple(ranges) => {
                let seed = u64::try_from(now.as_unix_timestamp()).unwrap_or(0);
                let boundary = multipart_boundary(seed);
                if let Ok(mut partial) = build_multipart_response(
                    &ranges,
                    representation_len,
                    resource.content_type,
                    resource.body,
                    &boundary,
                ) {
                    with_validators(&mut partial.headers, &resource);
                    if is_head(method) {
                        partial.body = Bytes::new();
                    }
                    return RepresentationResponse {
                        status: partial.status,
                        headers: partial.headers,
                        body: partial.body,
                    };
                }
                return full_response(method, &resource);
            }
            RangeResolution::Unsatisfiable { len } => {
                let mut partial = build_unsatisfiable_response(len);
                with_validators(&mut partial.headers, &resource);
                return RepresentationResponse {
                    status: partial.status,
                    headers: partial.headers,
                    body: Bytes::new(),
                };
            }
            RangeResolution::Ignore => {}
        }
    }

    full_response(method, &resource)
}
