use silent_http::negotiation::{self, NegotiatedMediaType};
use silent_http::StatusCode;

use crate::service::{Request, Response};

const VARY: &str = "vary";
const CONTENT_TYPE: &str = "content-type";
const ACCEPT_FIELD: &str = "Accept";
const NOT_ACCEPTABLE_BODY: &str = "text/plain; charset=utf-8";

#[allow(clippy::result_large_err)]
pub fn negotiate(request: &Request, supported: &[&str]) -> Result<NegotiatedMediaType, Response> {
    if supported.is_empty() {
        return Err(not_acceptable_response());
    }

    let negotiated = match request.head.headers.get_str("accept") {
        Some(value) => negotiation::negotiate_media_type_weighted(value.as_bytes(), supported),
        None => negotiation::negotiate_media_type_weighted(b"", supported),
    };

    negotiated.ok_or_else(not_acceptable_response)
}

pub fn not_acceptable_response() -> Response {
    let mut response = Response::empty(StatusCode::NOT_ACCEPTABLE);
    let _ = response
        .headers
        .append_static(CONTENT_TYPE, NOT_ACCEPTABLE_BODY);
    let _ = response.headers.append_static(VARY, ACCEPT_FIELD);
    response
}

pub fn add_vary(response: &mut Response, field: &str) {
    let field = field.trim();
    if field.is_empty() {
        return;
    }

    let mut tokens: Vec<String> = Vec::new();
    let mut wildcard = false;

    for value in response.headers.get_all_str(VARY) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for token in text.split(',') {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            if token == "*" {
                wildcard = true;
            }
            if !tokens
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(token))
            {
                tokens.push(token.to_string());
            }
        }
    }

    if wildcard
        || tokens
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(field))
    {
        return;
    }

    if tokens.is_empty() {
        let _ = response.headers.append_str(VARY, field);
        return;
    }

    tokens.push(field.to_string());
    let combined = tokens.join(", ");
    response.headers.remove_str(VARY);
    let _ = response.headers.append_str(VARY, &combined);
}

pub fn negotiated_response(request: &Request, supported: &[&str], response: Response) -> Response {
    if response.is_stream() || response.is_websocket() {
        return response;
    }

    let negotiated = match negotiate(request, supported) {
        Ok(negotiated) => negotiated,
        Err(_) => return not_acceptable_response(),
    };

    let mut response = response;
    if !response.headers.contains_str(CONTENT_TYPE) {
        let _ = response
            .headers
            .append_str(CONTENT_TYPE, &negotiated.media_type);
    }
    add_vary(&mut response, ACCEPT_FIELD);
    response
}
