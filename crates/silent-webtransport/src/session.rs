use std::fmt;

use silent_h3::Field;
use silent_quic::varint;

use crate::{SessionId, CONNECT_PROTOCOL};

#[derive(Debug)]
pub enum SessionError {
    InvalidRequest(&'static str),
    InvalidUtf8,
    VarInt(silent_quic::Error),
    WrongSession,
    Incomplete,
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(reason) => {
                write!(formatter, "некорректный WebTransport запрос: {reason}")
            }
            Self::InvalidUtf8 => formatter.write_str("значение поля не является UTF-8"),
            Self::VarInt(error) => write!(formatter, "varint: {error}"),
            Self::WrongSession => formatter.write_str("datagram относится к другой сессии"),
            Self::Incomplete => formatter.write_str("недостаточно данных"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<silent_quic::Error> for SessionError {
    fn from(error: silent_quic::Error) -> Self {
        Self::VarInt(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebTransportRequest {
    pub authority: String,
    pub path: String,
    pub origin: Option<String>,
    pub available_protocols: Vec<String>,
}

impl WebTransportRequest {
    pub fn parse(fields: &[Field]) -> Result<Self, SessionError> {
        let mut method: Option<&[u8]> = None;
        let mut protocol: Option<&[u8]> = None;
        let mut scheme: Option<&[u8]> = None;
        let mut authority: Option<&[u8]> = None;
        let mut path: Option<&[u8]> = None;
        let mut origin: Option<&[u8]> = None;
        let mut available_protocols = Vec::new();
        for field in fields {
            match field.name.as_slice() {
                b":method" => set_once(&mut method, &field.value, ":method")?,
                b":protocol" => set_once(&mut protocol, &field.value, ":protocol")?,
                b":scheme" => set_once(&mut scheme, &field.value, ":scheme")?,
                b":authority" => set_once(&mut authority, &field.value, ":authority")?,
                b":path" => set_once(&mut path, &field.value, ":path")?,
                b"origin" => set_once(&mut origin, &field.value, "origin")?,
                b"wt-available-protocols" => {
                    available_protocols.extend(parse_structured_list(&field.value)?);
                }
                _ => {}
            }
        }
        if method != Some(b"CONNECT") {
            return Err(SessionError::InvalidRequest(":method должен быть CONNECT"));
        }
        if protocol != Some(CONNECT_PROTOCOL.as_bytes()) {
            return Err(SessionError::InvalidRequest(
                ":protocol должен быть webtransport-h3",
            ));
        }
        if scheme != Some(b"https") {
            return Err(SessionError::InvalidRequest(":scheme должен быть https"));
        }
        let authority = authority.ok_or(SessionError::InvalidRequest("нужен :authority"))?;
        let path = path.ok_or(SessionError::InvalidRequest("нужен :path"))?;
        let authority = std::str::from_utf8(authority)
            .map_err(|_| SessionError::InvalidUtf8)?
            .to_string();
        let path = std::str::from_utf8(path)
            .map_err(|_| SessionError::InvalidUtf8)?
            .to_string();
        let origin = origin
            .map(|value| {
                std::str::from_utf8(value)
                    .map(str::to_string)
                    .map_err(|_| SessionError::InvalidUtf8)
            })
            .transpose()?;
        Ok(Self {
            authority,
            path,
            origin,
            available_protocols,
        })
    }

    pub fn response(&self, protocol: Option<&str>) -> Vec<Field> {
        let mut fields = vec![Field::new(":status", "200")];
        if let Some(protocol) = protocol {
            fields.push(Field::new("wt-protocol", protocol));
        }
        fields
    }
}

fn set_once<'a>(
    slot: &mut Option<&'a [u8]>,
    value: &'a [u8],
    name: &'static str,
) -> Result<(), SessionError> {
    if slot.is_some() {
        return Err(SessionError::InvalidRequest(match name {
            ":method" => "повторный :method",
            ":protocol" => "повторный :protocol",
            ":scheme" => "повторный :scheme",
            ":authority" => "повторный :authority",
            ":path" => "повторный :path",
            _ => "повторное поле",
        }));
    }
    *slot = Some(value);
    Ok(())
}

fn parse_structured_list(value: &[u8]) -> Result<Vec<String>, SessionError> {
    let value = std::str::from_utf8(value).map_err(|_| SessionError::InvalidUtf8)?;
    let mut result = Vec::new();
    for item in value.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let item = item.trim_matches('"');
        if !item.is_empty() {
            result.push(item.to_string());
        }
    }
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Bidirectional,
    Unidirectional,
}

pub fn encode_stream_preamble(
    kind: StreamKind,
    session_id: SessionId,
    output: &mut Vec<u8>,
) -> Result<(), SessionError> {
    let value = match kind {
        StreamKind::Bidirectional => crate::STREAM_SIGNAL_BIDI,
        StreamKind::Unidirectional => crate::STREAM_TYPE_UNI,
    };
    varint::encode(value, output)?;
    varint::encode(session_id.stream_id(), output)?;
    Ok(())
}

pub fn decode_stream_preamble(data: &[u8]) -> Result<(StreamKind, SessionId, usize), SessionError> {
    let (value, type_len) = match varint::decode(data) {
        Ok(value) => value,
        Err(silent_quic::Error::UnexpectedEnd) => return Err(SessionError::Incomplete),
        Err(error) => return Err(error.into()),
    };
    let kind = match value {
        crate::STREAM_SIGNAL_BIDI => StreamKind::Bidirectional,
        crate::STREAM_TYPE_UNI => StreamKind::Unidirectional,
        _ => {
            return Err(SessionError::InvalidRequest(
                "неизвестный тип WebTransport stream",
            ))
        }
    };
    let (session, session_len) = match varint::decode(&data[type_len..]) {
        Ok(value) => value,
        Err(silent_quic::Error::UnexpectedEnd) => return Err(SessionError::Incomplete),
        Err(error) => return Err(error.into()),
    };
    let session = SessionId::from_stream_id(session).ok_or(SessionError::InvalidRequest(
        "Session ID не client-initiated bidi",
    ))?;
    Ok((kind, session, type_len + session_len))
}

pub fn encode_datagram(
    session_id: SessionId,
    payload: &[u8],
    output: &mut Vec<u8>,
) -> Result<(), SessionError> {
    varint::encode(session_id.datagram_quarter_id(), output)?;
    output.extend_from_slice(payload);
    Ok(())
}

pub fn decode_datagram(session_id: SessionId, data: &[u8]) -> Result<&[u8], SessionError> {
    let (quarter, consumed) = match varint::decode(data) {
        Ok(value) => value,
        Err(silent_quic::Error::UnexpectedEnd) => return Err(SessionError::Incomplete),
        Err(error) => return Err(error.into()),
    };
    if quarter != session_id.datagram_quarter_id() {
        return Err(SessionError::WrongSession);
    }
    Ok(&data[consumed..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_fields() -> Vec<Field> {
        vec![
            Field::new(":method", "CONNECT"),
            Field::new(":protocol", "webtransport-h3"),
            Field::new(":scheme", "https"),
            Field::new(":authority", "example.com"),
            Field::new(":path", "/chat"),
            Field::new("origin", "https://example.com"),
            Field::new("wt-available-protocols", "\"chat\", \"chat-v2\""),
        ]
    }

    #[test]
    fn parses_request() {
        let request = WebTransportRequest::parse(&request_fields()).unwrap();
        assert_eq!(request.authority, "example.com");
        assert_eq!(request.path, "/chat");
        assert_eq!(request.origin.as_deref(), Some("https://example.com"));
        assert_eq!(request.available_protocols, vec!["chat", "chat-v2"]);
    }

    #[test]
    fn rejects_missing_protocol() {
        let fields = vec![
            Field::new(":method", "CONNECT"),
            Field::new(":scheme", "https"),
            Field::new(":authority", "example.com"),
            Field::new(":path", "/"),
        ];
        assert!(matches!(
            WebTransportRequest::parse(&fields),
            Err(SessionError::InvalidRequest(_))
        ));
    }

    #[test]
    fn rejects_duplicate_pseudo_header() {
        let mut fields = request_fields();
        fields.push(Field::new(":path", "/other"));
        assert!(matches!(
            WebTransportRequest::parse(&fields),
            Err(SessionError::InvalidRequest(_))
        ));
    }

    #[test]
    fn stream_preamble_roundtrip() {
        let mut wire = Vec::new();
        encode_stream_preamble(StreamKind::Bidirectional, SessionId(12), &mut wire).unwrap();
        let (kind, session, consumed) = decode_stream_preamble(&wire).unwrap();
        assert_eq!(kind, StreamKind::Bidirectional);
        assert_eq!(session, SessionId(12));
        assert_eq!(consumed, wire.len());
    }

    #[test]
    fn partial_preamble_is_incomplete() {
        assert!(matches!(
            decode_stream_preamble(&[0x41]),
            Err(SessionError::Incomplete)
        ));
    }

    #[test]
    fn datagram_roundtrip() {
        let mut wire = Vec::new();
        encode_datagram(SessionId(8), b"payload", &mut wire).unwrap();
        assert_eq!(decode_datagram(SessionId(8), &wire).unwrap(), b"payload");
        assert!(matches!(
            decode_datagram(SessionId(12), &wire),
            Err(SessionError::WrongSession)
        ));
    }
}
