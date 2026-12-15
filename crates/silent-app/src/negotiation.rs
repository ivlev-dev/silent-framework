use std::ops::Deref;

use silent_http::negotiation::{
    Accept as HttpAccept, AcceptEncoding as HttpAcceptEncoding,
    AcceptLanguage as HttpAcceptLanguage, NegotiatedMediaType,
};
use silent_httpd::content_negotiation::{add_vary, not_acceptable_response};
use silent_httpd::Response;

pub use silent_http::negotiation::{MediaRange, MediaType};

use crate::context::RequestContext;
use crate::error::AppError;
use crate::extract::FromRequest;
use crate::response::IntoResponse;

const ACCEPT: &str = "accept";
const ACCEPT_ENCODING: &str = "accept-encoding";
const ACCEPT_LANGUAGE: &str = "accept-language";
const VARY_FIELD: &str = "Accept";
const CONTENT_TYPE: &str = "content-type";

fn combined_header(ctx: &RequestContext, name: &str) -> Option<String> {
    let mut combined = String::new();
    let mut found = false;
    for value in ctx.request.head.headers.get_all_str(name) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        if found {
            combined.push_str(", ");
        }
        combined.push_str(text);
        found = true;
    }
    found.then_some(combined)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Accept(pub HttpAccept);

pub type AcceptHeader = Accept;

impl Accept {
    pub fn new(inner: HttpAccept) -> Self {
        Self(inner)
    }

    pub fn parse(input: &str) -> Self {
        Self(HttpAccept::parse(input))
    }

    pub fn from_context(ctx: &RequestContext) -> Self {
        match combined_header(ctx, ACCEPT) {
            Some(text) => Self(HttpAccept::parse(&text)),
            None => Self(HttpAccept::default()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_inner(self) -> HttpAccept {
        self.0
    }

    pub fn negotiate(&self, supported: &[&str]) -> Option<String> {
        self.0.negotiate_media_type(supported)
    }

    pub fn negotiate_weighted(&self, supported: &[&str]) -> Option<NegotiatedMediaType> {
        self.0.negotiate(supported)
    }
}

impl Deref for Accept {
    type Target = HttpAccept;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl FromRequest for Accept {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        Ok(Self::from_context(ctx))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcceptLanguage(pub HttpAcceptLanguage);

impl AcceptLanguage {
    pub fn new(inner: HttpAcceptLanguage) -> Self {
        Self(inner)
    }

    pub fn parse(input: &str) -> Self {
        Self(HttpAcceptLanguage::parse(input))
    }

    pub fn from_context(ctx: &RequestContext) -> Self {
        match combined_header(ctx, ACCEPT_LANGUAGE) {
            Some(text) => Self(HttpAcceptLanguage::parse(&text)),
            None => Self(HttpAcceptLanguage::default()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_inner(self) -> HttpAcceptLanguage {
        self.0
    }

    pub fn negotiate(&self, supported: &[&str]) -> Option<String> {
        self.0.negotiate(supported)
    }
}

impl Deref for AcceptLanguage {
    type Target = HttpAcceptLanguage;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl FromRequest for AcceptLanguage {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        Ok(Self::from_context(ctx))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcceptEncoding {
    parsed: Option<HttpAcceptEncoding>,
}

impl AcceptEncoding {
    pub fn new(inner: HttpAcceptEncoding) -> Self {
        Self {
            parsed: Some(inner),
        }
    }

    pub fn parse(input: &str) -> Self {
        Self {
            parsed: Some(HttpAcceptEncoding::parse(input)),
        }
    }

    pub fn from_context(ctx: &RequestContext) -> Self {
        if !ctx.request.head.headers.contains_str(ACCEPT_ENCODING) {
            return Self { parsed: None };
        }
        let inner = match combined_header(ctx, ACCEPT_ENCODING) {
            Some(text) => HttpAcceptEncoding::parse(&text),
            None => HttpAcceptEncoding::default(),
        };
        Self {
            parsed: Some(inner),
        }
    }

    pub fn is_empty(&self) -> bool {
        match &self.parsed {
            Some(inner) => inner.is_empty(),
            None => true,
        }
    }

    pub fn into_inner(self) -> Option<HttpAcceptEncoding> {
        self.parsed
    }

    pub fn negotiate(&self, supported: &[&str]) -> Option<String> {
        match &self.parsed {
            None => supported.first().map(|coding| (*coding).to_string()),
            Some(inner) => inner.negotiate(supported),
        }
    }
}

impl FromRequest for AcceptEncoding {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        Ok(Self::from_context(ctx))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negotiated<T> {
    pub media_type: String,
    pub q: u16,
    pub value: T,
}

impl<T> Negotiated<T> {
    pub fn media_type(&self) -> &str {
        &self.media_type
    }

    pub fn quality(&self) -> f32 {
        self.q as f32 / 1000.0
    }

    pub fn into_inner(self) -> T {
        self.value
    }
}

#[allow(clippy::result_large_err)]
pub fn select_media_type(
    ctx: &RequestContext,
    supported: &[&str],
) -> Result<NegotiatedMediaType, Response> {
    if supported.is_empty() {
        return Err(not_acceptable_response());
    }
    let accept = Accept::from_context(ctx);
    accept
        .negotiate_weighted(supported)
        .ok_or_else(not_acceptable_response)
}

#[allow(clippy::result_large_err)]
pub fn negotiate_response<T>(
    ctx: &RequestContext,
    variants: Vec<(&str, T)>,
) -> Result<Negotiated<T>, Response> {
    let media_types: Vec<&str> = variants.iter().map(|(media_type, _)| *media_type).collect();
    let selected = select_media_type(ctx, &media_types)?;
    let index = match variants
        .iter()
        .position(|(media_type, _)| *media_type == selected.media_type)
    {
        Some(index) => index,
        None => return Err(not_acceptable_response()),
    };
    match variants.into_iter().nth(index) {
        Some((_, value)) => Ok(Negotiated {
            media_type: selected.media_type,
            q: selected.q,
            value,
        }),
        None => Err(not_acceptable_response()),
    }
}

fn finish_response(mut response: Response, media_type: &str) -> Response {
    if response.is_stream() || response.is_websocket() {
        return response;
    }
    if !response.headers.contains_str(CONTENT_TYPE) {
        let _ = response.headers.append_str(CONTENT_TYPE, media_type);
    }
    add_vary(&mut response, VARY_FIELD);
    response
}

pub fn respond_negotiated<T: IntoResponse>(
    ctx: &RequestContext,
    variants: Vec<(&str, T)>,
) -> Response {
    match negotiate_response(ctx, variants) {
        Ok(negotiated) => {
            let media_type = negotiated.media_type.clone();
            let response = negotiated.value.into_response();
            finish_response(response, &media_type)
        }
        Err(response) => response,
    }
}

pub type ResponseBuilder = Box<dyn FnOnce() -> Response>;

pub fn respond_negotiated_with(
    ctx: &RequestContext,
    variants: Vec<(&str, ResponseBuilder)>,
) -> Response {
    match negotiate_response(ctx, variants) {
        Ok(Negotiated {
            media_type, value, ..
        }) => finish_response(value(), &media_type),
        Err(response) => response,
    }
}
