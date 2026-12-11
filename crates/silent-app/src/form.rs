use std::ops::{Deref, DerefMut};

use bytes::Bytes;
use serde::de::DeserializeOwned;
use serde::Serialize;
use silent_http::StatusCode;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::extract::FromRequest;
use crate::response::IntoResponse;

pub const DEFAULT_FORM_BODY_LIMIT: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BodyLimit(usize);

impl BodyLimit {
    pub fn new(bytes: usize) -> Self {
        Self(bytes)
    }

    pub fn bytes(self) -> usize {
        self.0
    }
}

impl Default for BodyLimit {
    fn default() -> Self {
        Self(DEFAULT_FORM_BODY_LIMIT)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Form<T>(pub T);

impl<T> Form<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Form<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Form<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for Form<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> FromRequest for Form<T>
where
    T: DeserializeOwned,
{
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        let media_type = ctx
            .header_str("content-type")
            .map(content_type_essence)
            .unwrap_or_default();
        if media_type.eq_ignore_ascii_case("multipart/form-data") {
            return Err(AppError::unsupported_media_type(
                "multipart/form-data is not supported, use application/x-www-form-urlencoded",
            ));
        }
        if !media_type.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
            return Err(AppError::unsupported_media_type(format!(
                "expected content-type application/x-www-form-urlencoded, got `{}`",
                describe_content_type(&media_type)
            )));
        }

        let limit = ctx
            .state_opt::<BodyLimit>()
            .map(|limit| limit.0)
            .unwrap_or(DEFAULT_FORM_BODY_LIMIT);
        if ctx.body().len() > limit {
            return Err(AppError::payload_too_large(format!(
                "form body exceeds the limit of {limit} bytes"
            )));
        }

        serde_urlencoded::from_bytes::<T>(ctx.body())
            .map(Self)
            .map_err(|error| AppError::bad_request(format!("invalid form body: {error}")))
    }
}

impl<T> IntoResponse for Form<T>
where
    T: Serialize,
{
    fn into_response(self) -> silent_httpd::Response {
        match serde_urlencoded::to_string(&self.0) {
            Ok(body) => {
                let mut response = silent_httpd::Response::new(StatusCode::OK, Bytes::from(body));
                let _ = response.headers.append_static(
                    "content-type",
                    "application/x-www-form-urlencoded; charset=utf-8",
                );
                response
            }
            Err(error) => {
                AppError::internal(format!("form serialization failed: {error}")).into_response()
            }
        }
    }
}

fn content_type_essence(value: &str) -> String {
    value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn describe_content_type(media_type: &str) -> &str {
    if media_type.is_empty() {
        "missing content-type"
    } else {
        media_type
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_content_type_parameters() {
        assert_eq!(
            content_type_essence("Application/X-WWW-Form-Urlencoded; charset=UTF-8"),
            "application/x-www-form-urlencoded"
        );
    }
}
