use std::fmt;

use serde::de::DeserializeOwned;

use crate::error::AppError;

pub const DEFAULT_JSON_MAX_DEPTH: usize = 64;
pub const DEFAULT_JSON_MAX_FIELDS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JsonLimits {
    pub max_depth: usize,
    pub max_fields: usize,
}

impl JsonLimits {
    pub const fn new(max_depth: usize, max_fields: usize) -> Self {
        Self {
            max_depth,
            max_fields,
        }
    }

    pub const fn unlimited() -> Self {
        Self::new(0, 0)
    }

    pub const fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    pub const fn with_max_fields(mut self, max_fields: usize) -> Self {
        self.max_fields = max_fields;
        self
    }
}

impl Default for JsonLimits {
    fn default() -> Self {
        Self::new(DEFAULT_JSON_MAX_DEPTH, DEFAULT_JSON_MAX_FIELDS)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonLimitError {
    TooDeep { limit: usize },
    TooManyFields { limit: usize },
    InvalidJson,
}

impl fmt::Display for JsonLimitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooDeep { limit } => {
                write!(formatter, "JSON nesting depth exceeds {limit} levels")
            }
            Self::TooManyFields { limit } => {
                write!(formatter, "JSON object field count exceeds {limit} fields")
            }
            Self::InvalidJson => formatter.write_str("JSON is structurally invalid"),
        }
    }
}

impl std::error::Error for JsonLimitError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonParseError {
    Limit(JsonLimitError),
    Syntax(String),
}

impl JsonParseError {
    pub fn limit(&self) -> Option<&JsonLimitError> {
        match self {
            Self::Limit(error) => Some(error),
            Self::Syntax(_) => None,
        }
    }

    pub fn is_limit(&self) -> bool {
        self.limit().is_some()
    }
}

impl fmt::Display for JsonParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Limit(error) => write!(formatter, "{error}"),
            Self::Syntax(message) => write!(formatter, "invalid JSON: {message}"),
        }
    }
}

impl std::error::Error for JsonParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Limit(error) => Some(error),
            Self::Syntax(_) => None,
        }
    }
}

impl From<JsonLimitError> for AppError {
    fn from(error: JsonLimitError) -> Self {
        match error {
            JsonLimitError::TooDeep { limit } => AppError::payload_too_large(format!(
                "JSON nesting is too deep: the limit is {limit} levels"
            )),
            JsonLimitError::TooManyFields { limit } => AppError::payload_too_large(format!(
                "JSON has too many object fields: the limit is {limit}"
            )),
            JsonLimitError::InvalidJson => AppError::bad_request("JSON is structurally invalid"),
        }
    }
}

impl From<JsonParseError> for AppError {
    fn from(error: JsonParseError) -> Self {
        match error {
            JsonParseError::Limit(limit) => AppError::from(limit),
            JsonParseError::Syntax(message) => AppError::BadRequest(message),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Frame {
    object: bool,
    key: bool,
}

pub fn validate_json_limits(input: &[u8], limits: JsonLimits) -> Result<(), JsonLimitError> {
    let max_depth = if limits.max_depth == 0 {
        usize::MAX
    } else {
        limits.max_depth
    };
    let max_fields = if limits.max_fields == 0 {
        usize::MAX
    } else {
        limits.max_fields
    };

    let mut frames: Vec<Frame> = Vec::new();
    let mut fields: usize = 0;
    let mut index = 0usize;

    while index < input.len() {
        match input[index] {
            b'"' => {
                let Some(next) = scan_string(input, index) else {
                    return Err(JsonLimitError::InvalidJson);
                };
                if let Some(frame) = frames.last_mut() {
                    if frame.object && frame.key {
                        fields += 1;
                        if fields > max_fields {
                            return Err(JsonLimitError::TooManyFields { limit: max_fields });
                        }
                        frame.key = false;
                    }
                }
                index = next;
            }
            open @ (b'{' | b'[') => {
                if frames.len() + 1 > max_depth {
                    return Err(JsonLimitError::TooDeep { limit: max_depth });
                }
                frames.push(Frame {
                    object: open == b'{',
                    key: open == b'{',
                });
                index += 1;
            }
            close @ (b'}' | b']') => {
                let Some(frame) = frames.pop() else {
                    return Err(JsonLimitError::InvalidJson);
                };
                if frame.object != (close == b'}') {
                    return Err(JsonLimitError::InvalidJson);
                }
                index += 1;
            }
            b',' => {
                if let Some(frame) = frames.last_mut() {
                    if frame.object {
                        frame.key = true;
                    }
                }
                index += 1;
            }
            _ => index += 1,
        }
    }

    if frames.is_empty() {
        Ok(())
    } else {
        Err(JsonLimitError::InvalidJson)
    }
}

fn scan_string(input: &[u8], start: usize) -> Option<usize> {
    let mut index = start.checked_add(1)?;
    while index < input.len() {
        let byte = input[index];
        if byte == b'\\' {
            index = index.checked_add(2)?;
            continue;
        }
        if byte == b'"' {
            return index.checked_add(1);
        }
        index += 1;
    }
    None
}

pub fn parse_json_limited<T>(input: &[u8], limits: JsonLimits) -> Result<T, JsonParseError>
where
    T: DeserializeOwned,
{
    match validate_json_limits(input, limits) {
        Ok(()) => serde_json::from_slice(input).map_err(syntax_error),
        Err(JsonLimitError::InvalidJson) => serde_json::from_slice(input).map_err(syntax_error),
        Err(error) => Err(JsonParseError::Limit(error)),
    }
}

pub fn deserialize_json_with_limits<T>(body: &[u8], limits: JsonLimits) -> Result<T, AppError>
where
    T: DeserializeOwned,
{
    parse_json_limited(body, limits).map_err(AppError::from)
}

fn syntax_error(error: serde_json::Error) -> JsonParseError {
    JsonParseError::Syntax(error.to_string())
}
