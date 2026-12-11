use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    InvalidRequestLine,
    UnsupportedVersion,
    InvalidMethod,
    InvalidTarget,
    InvalidHeader,
    InvalidHeaderName,
    InvalidHeaderValue,
    InvalidHost,
    InvalidLineEnding,
    ObsoleteLineFolding,
    TooManyHeaders,
    HeadTooLarge,
    RequestLineTooLong,
    MissingHost,
    DuplicateHost,
    MultipleContentLength,
    InvalidContentLength,
    ConflictingFraming,
    UnsupportedTransferEncoding,
    InvalidChunkSize,
    ChunkTooLarge,
    ChunkLineTooLong,
    MalformedChunk,
    TrailersTooLarge,
    ForbiddenTrailer,
    BodyTooLarge,
    BodyNotAllowed,
    BodyLengthMismatch,
    TrailersNotAllowed,
    InvalidStatus,
    InvalidReason,
    NotStarted,
    AlreadyStarted,
    AlreadyFinished,
    TunnelActive,
    Poisoned,
}

impl HttpError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::InvalidRequestLine => "invalid request line",
            Self::UnsupportedVersion => "unsupported HTTP version",
            Self::InvalidMethod => "invalid method",
            Self::InvalidTarget => "invalid request target",
            Self::InvalidHeader => "malformed header field",
            Self::InvalidHeaderName => "invalid header name",
            Self::InvalidHeaderValue => "invalid header value",
            Self::InvalidHost => "invalid host header",
            Self::InvalidLineEnding => "invalid line ending",
            Self::ObsoleteLineFolding => "obsolete line folding",
            Self::TooManyHeaders => "too many header fields",
            Self::HeadTooLarge => "request head exceeds limit",
            Self::RequestLineTooLong => "request line exceeds limit",
            Self::MissingHost => "missing host header",
            Self::DuplicateHost => "duplicate host header",
            Self::MultipleContentLength => "multiple content-length values",
            Self::InvalidContentLength => "invalid content-length",
            Self::ConflictingFraming => "conflicting content-length and transfer-encoding",
            Self::UnsupportedTransferEncoding => "unsupported transfer-encoding",
            Self::InvalidChunkSize => "invalid chunk size",
            Self::ChunkTooLarge => "chunk exceeds limit",
            Self::ChunkLineTooLong => "chunk size line exceeds limit",
            Self::MalformedChunk => "malformed chunk terminator",
            Self::TrailersTooLarge => "trailers exceed limit",
            Self::ForbiddenTrailer => "forbidden trailer field",
            Self::BodyTooLarge => "body exceeds limit",
            Self::BodyNotAllowed => "body is not allowed",
            Self::BodyLengthMismatch => "body length does not match content-length",
            Self::TrailersNotAllowed => "trailers are not allowed",
            Self::InvalidStatus => "invalid status code",
            Self::InvalidReason => "invalid reason phrase",
            Self::NotStarted => "response has not been started",
            Self::AlreadyStarted => "response has already been started",
            Self::AlreadyFinished => "response has already been finished",
            Self::TunnelActive => "connection is in tunnel mode",
            Self::Poisoned => "parser is in a failed state",
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for HttpError {}
