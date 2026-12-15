use std::ops::{Deref, DerefMut};

use bytes::Bytes;
use serde::de::DeserializeOwned;
use serde::Serialize;
use silent_http::{sse_body, BodyStream, SseEvent, StatusCode, StreamHandle};
use silent_httpd::Response;

use crate::error::AppError;
use crate::json_limits::{deserialize_json_with_limits, JsonLimits};

pub trait IntoResponse {
    fn into_response(self) -> Response;
}

impl IntoResponse for Response {
    fn into_response(self) -> Response {
        self
    }
}

impl IntoResponse for () {
    fn into_response(self) -> Response {
        Response::empty(StatusCode::OK)
    }
}

impl IntoResponse for StatusCode {
    fn into_response(self) -> Response {
        Response::empty(self)
    }
}

impl IntoResponse for String {
    fn into_response(self) -> Response {
        Response::text(self)
    }
}

impl IntoResponse for &str {
    fn into_response(self) -> Response {
        Response::text(self.to_owned())
    }
}

impl IntoResponse for Bytes {
    fn into_response(self) -> Response {
        Response::new(StatusCode::OK, self).header("content-type", "application/octet-stream")
    }
}

impl IntoResponse for Vec<u8> {
    fn into_response(self) -> Response {
        Bytes::from(self).into_response()
    }
}

impl<T> IntoResponse for (StatusCode, T)
where
    T: IntoResponse,
{
    fn into_response(self) -> Response {
        let (status, value) = self;
        let mut response = value.into_response();
        response.status = status;
        response
    }
}

impl<T, E> IntoResponse for Result<T, E>
where
    T: IntoResponse,
    E: IntoResponse,
{
    fn into_response(self) -> Response {
        match self {
            Ok(value) => value.into_response(),
            Err(error) => error.into_response(),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            AppError::Custom(response) => *response,
            AppError::Status(status) => Response::empty(status),
            AppError::Validation(errors) => match serde_json::to_vec(&errors) {
                Ok(body) => Response::new(StatusCode::UNPROCESSABLE_CONTENT, Bytes::from(body))
                    .header("content-type", "application/json"),
                Err(_) => {
                    Response::text("validation failed").status(StatusCode::UNPROCESSABLE_CONTENT)
                }
            },
            other => {
                let status = other.status_code();
                let message = other.message().unwrap_or_default().to_owned();
                let payload = serde_json::json!({
                    "error": {
                        "status": status.as_u16(),
                        "message": message,
                    }
                });
                match serde_json::to_vec(&payload) {
                    Ok(body) => Response::new(status, Bytes::from(body))
                        .header("content-type", "application/json"),
                    Err(_) => Response::text(message).status(status),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Json<T>(pub T);

impl<T> Json<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Json<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Json<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> IntoResponse for Json<T>
where
    T: Serialize,
{
    fn into_response(self) -> Response {
        match serde_json::to_vec(&self.0) {
            Ok(body) => Response::new(StatusCode::OK, Bytes::from(body))
                .header("content-type", "application/json"),
            Err(error) => {
                AppError::internal(format!("JSON serialization failed: {error}")).into_response()
            }
        }
    }
}

pub(crate) fn deserialize_json<T>(body: &[u8]) -> Result<T, AppError>
where
    T: DeserializeOwned,
{
    deserialize_json_with_limits(body, JsonLimits::default())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Html<T>(pub T);

impl<T> Html<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Html<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Html<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> IntoResponse for Html<T>
where
    T: silent_ssr::View,
{
    fn into_response(self) -> Response {
        Response::html(self.0.render_to_string())
    }
}

#[derive(Debug)]
pub struct Sse(pub StreamHandle);

impl Sse {
    pub fn new(body: impl BodyStream + Send + 'static) -> Self {
        Self(StreamHandle::new(body))
    }

    pub fn from_events<I>(events: I) -> Self
    where
        I: IntoIterator<Item = SseEvent>,
    {
        Self::new(sse_body(events))
    }

    pub fn into_inner(self) -> StreamHandle {
        self.0
    }
}

impl IntoResponse for Sse {
    fn into_response(self) -> Response {
        Response::sse(self.0)
    }
}
