use std::fmt;

use bytes::Bytes;
use silent_http::{HttpError, StatusCode};

use silent_httpd::Response;

use crate::validation::ValidationErrors;

#[derive(Debug)]
pub enum AppError {
    Status(StatusCode),
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    MethodNotAllowed(String),
    Conflict(String),
    UnsupportedMediaType(String),
    PayloadTooLarge(String),
    UnprocessableEntity(String),
    Validation(ValidationErrors),
    Internal(String),
    Custom(Box<Response>),
}

impl AppError {
    pub fn status(status: StatusCode) -> Self {
        Self::Status(status)
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::Unauthorized(message.into())
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::Forbidden(message.into())
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub fn method_not_allowed(message: impl Into<String>) -> Self {
        Self::MethodNotAllowed(message.into())
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }

    pub fn unsupported_media_type(message: impl Into<String>) -> Self {
        Self::UnsupportedMediaType(message.into())
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::PayloadTooLarge(message.into())
    }

    pub fn unprocessable(message: impl Into<String>) -> Self {
        Self::UnprocessableEntity(message.into())
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    pub fn custom(response: Response) -> Self {
        Self::Custom(Box::new(response))
    }

    pub fn unauthorized_challenge(message: impl Into<String>, challenge: impl AsRef<str>) -> Self {
        let status = StatusCode::UNAUTHORIZED;
        let message = message.into();
        let payload = serde_json::json!({
            "error": {
                "status": status.as_u16(),
                "message": message,
            }
        });
        let body = serde_json::to_vec(&payload).unwrap_or_default();
        let mut response = Response::new(status, Bytes::from(body));
        let _ = response
            .headers
            .append_static("content-type", "application/json");
        let _ = response
            .headers
            .append_str("www-authenticate", challenge.as_ref());
        Self::Custom(Box::new(response))
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Status(status) => *status,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed(_) => StatusCode::METHOD_NOT_ALLOWED,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::UnsupportedMediaType(_) => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::PayloadTooLarge(_) => StatusCode::CONTENT_TOO_LARGE,
            Self::UnprocessableEntity(_) => StatusCode::UNPROCESSABLE_CONTENT,
            Self::Validation(_) => StatusCode::UNPROCESSABLE_CONTENT,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Custom(response) => response.status,
        }
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Status(_) | Self::Validation(_) | Self::Custom(_) => None,
            Self::BadRequest(message)
            | Self::Unauthorized(message)
            | Self::Forbidden(message)
            | Self::NotFound(message)
            | Self::MethodNotAllowed(message)
            | Self::Conflict(message)
            | Self::UnsupportedMediaType(message)
            | Self::PayloadTooLarge(message)
            | Self::UnprocessableEntity(message)
            | Self::Internal(message) => Some(message),
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.message() {
            Some(message) => write!(formatter, "{}: {message}", self.status_code().as_u16()),
            None => write!(formatter, "{}", self.status_code().as_u16()),
        }
    }
}

impl std::error::Error for AppError {}

impl From<HttpError> for AppError {
    fn from(error: HttpError) -> Self {
        Self::BadRequest(error.message().to_owned())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(error: serde_json::Error) -> Self {
        Self::BadRequest(error.to_string())
    }
}

impl From<serde_urlencoded::de::Error> for AppError {
    fn from(error: serde_urlencoded::de::Error) -> Self {
        Self::BadRequest(error.to_string())
    }
}

impl From<StatusCode> for AppError {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}
