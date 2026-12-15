use std::fmt;

use bytes::Bytes;
use silent_quic::varint;

use crate::capsule::{encode_capsule, Capsule};
use crate::{
    WT_CLOSE_SESSION, WT_DATA_BLOCKED, WT_DRAIN_SESSION, WT_MAX_DATA, WT_MAX_STREAMS_BIDI,
    WT_MAX_STREAMS_UNI, WT_MAX_STREAM_DATA, WT_STREAMS_BLOCKED_BIDI, WT_STREAMS_BLOCKED_UNI,
    WT_STREAM_DATA_BLOCKED,
};

pub const MAX_CLOSE_MESSAGE: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCapsule {
    DrainSession,
    CloseSession { error_code: u32, message: String },
    MaxData(u64),
    DataBlocked(u64),
    MaxStreams { bidirectional: bool, maximum: u64 },
    StreamsBlocked { bidirectional: bool, maximum: u64 },
    MaxStreamData(u64),
    StreamDataBlocked(u64),
}

#[derive(Debug)]
pub enum ControlError {
    InvalidPayload(&'static str),
    InvalidUtf8,
    MessageTooLong,
    VarInt(silent_quic::Error),
    Capsule(crate::CapsuleError),
}

impl fmt::Display for ControlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPayload(reason) => {
                write!(formatter, "некорректная capsule payload: {reason}")
            }
            Self::InvalidUtf8 => formatter.write_str("close message не является UTF-8"),
            Self::MessageTooLong => formatter.write_str("close message больше 1024 байт"),
            Self::VarInt(error) => write!(formatter, "capsule varint: {error}"),
            Self::Capsule(error) => write!(formatter, "capsule: {error}"),
        }
    }
}

impl std::error::Error for ControlError {}

impl From<silent_quic::Error> for ControlError {
    fn from(error: silent_quic::Error) -> Self {
        Self::VarInt(error)
    }
}

impl From<crate::CapsuleError> for ControlError {
    fn from(error: crate::CapsuleError) -> Self {
        Self::Capsule(error)
    }
}

impl ControlCapsule {
    pub fn parse(capsule: &Capsule) -> Result<Option<Self>, ControlError> {
        let payload: &[u8] = &capsule.payload;
        let result = match capsule.capsule_type {
            WT_DRAIN_SESSION => {
                if !payload.is_empty() {
                    return Err(ControlError::InvalidPayload(
                        "WT_DRAIN_SESSION должен быть пустым",
                    ));
                }
                Self::DrainSession
            }
            WT_CLOSE_SESSION => {
                if payload.len() < 4 {
                    return Err(ControlError::InvalidPayload(
                        "WT_CLOSE_SESSION короче error code",
                    ));
                }
                let error_code =
                    u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                let message =
                    std::str::from_utf8(&payload[4..]).map_err(|_| ControlError::InvalidUtf8)?;
                if message.len() > MAX_CLOSE_MESSAGE {
                    return Err(ControlError::MessageTooLong);
                }
                Self::CloseSession {
                    error_code,
                    message: message.to_string(),
                }
            }
            WT_MAX_DATA => Self::MaxData(read_varint(payload)?),
            WT_DATA_BLOCKED => Self::DataBlocked(read_varint(payload)?),
            WT_MAX_STREAMS_BIDI => Self::MaxStreams {
                bidirectional: true,
                maximum: read_varint(payload)?,
            },
            WT_MAX_STREAMS_UNI => Self::MaxStreams {
                bidirectional: false,
                maximum: read_varint(payload)?,
            },
            WT_STREAMS_BLOCKED_BIDI => Self::StreamsBlocked {
                bidirectional: true,
                maximum: read_varint(payload)?,
            },
            WT_STREAMS_BLOCKED_UNI => Self::StreamsBlocked {
                bidirectional: false,
                maximum: read_varint(payload)?,
            },
            WT_MAX_STREAM_DATA => Self::MaxStreamData(read_varint(payload)?),
            WT_STREAM_DATA_BLOCKED => Self::StreamDataBlocked(read_varint(payload)?),
            _ => return Ok(None),
        };
        Ok(Some(result))
    }

    pub fn to_capsule(&self) -> Capsule {
        match self {
            Self::DrainSession => Capsule::new(WT_DRAIN_SESSION, Bytes::new()),
            Self::CloseSession {
                error_code,
                message,
            } => {
                let mut payload = Vec::with_capacity(4 + message.len());
                payload.extend_from_slice(&error_code.to_be_bytes());
                payload.extend_from_slice(message.as_bytes());
                Capsule::new(WT_CLOSE_SESSION, Bytes::from(payload))
            }
            Self::MaxData(value) => Capsule::new(WT_MAX_DATA, encode_varint(*value)),
            Self::DataBlocked(value) => Capsule::new(WT_DATA_BLOCKED, encode_varint(*value)),
            Self::MaxStreams {
                bidirectional,
                maximum,
            } => Capsule::new(
                if *bidirectional {
                    WT_MAX_STREAMS_BIDI
                } else {
                    WT_MAX_STREAMS_UNI
                },
                encode_varint(*maximum),
            ),
            Self::StreamsBlocked {
                bidirectional,
                maximum,
            } => Capsule::new(
                if *bidirectional {
                    WT_STREAMS_BLOCKED_BIDI
                } else {
                    WT_STREAMS_BLOCKED_UNI
                },
                encode_varint(*maximum),
            ),
            Self::MaxStreamData(value) => Capsule::new(WT_MAX_STREAM_DATA, encode_varint(*value)),
            Self::StreamDataBlocked(value) => {
                Capsule::new(WT_STREAM_DATA_BLOCKED, encode_varint(*value))
            }
        }
    }

    pub fn encode(&self, output: &mut Vec<u8>) -> Result<(), ControlError> {
        encode_capsule(&self.to_capsule(), output)?;
        Ok(())
    }
}

fn read_varint(payload: &[u8]) -> Result<u64, ControlError> {
    let (value, consumed) = varint::decode(payload)?;
    if consumed != payload.len() {
        return Err(ControlError::InvalidPayload("лишние байты после varint"));
    }
    Ok(value)
}

fn encode_varint(value: u64) -> Bytes {
    let mut output = Vec::new();
    if varint::encode(value, &mut output).is_err() {
        return Bytes::new();
    }
    Bytes::from(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_control_capsules() {
        let cases = [
            ControlCapsule::DrainSession,
            ControlCapsule::CloseSession {
                error_code: 42,
                message: "bye".to_string(),
            },
            ControlCapsule::MaxData(1 << 20),
            ControlCapsule::DataBlocked(1 << 19),
            ControlCapsule::MaxStreams {
                bidirectional: true,
                maximum: 100,
            },
            ControlCapsule::MaxStreams {
                bidirectional: false,
                maximum: 50,
            },
            ControlCapsule::StreamsBlocked {
                bidirectional: true,
                maximum: 100,
            },
            ControlCapsule::StreamsBlocked {
                bidirectional: false,
                maximum: 50,
            },
            ControlCapsule::MaxStreamData(4096),
            ControlCapsule::StreamDataBlocked(2048),
        ];
        for case in cases {
            let mut wire = Vec::new();
            case.encode(&mut wire).unwrap();
            let mut decoder = crate::CapsuleDecoder::new(1024);
            let capsules = decoder.feed(&wire).unwrap();
            assert_eq!(capsules.len(), 1);
            assert_eq!(ControlCapsule::parse(&capsules[0]).unwrap(), Some(case));
        }
    }

    #[test]
    fn unknown_capsule_is_not_control() {
        let capsule = Capsule::new(0x1234, Bytes::from_static(b"x"));
        assert_eq!(ControlCapsule::parse(&capsule).unwrap(), None);
    }

    #[test]
    fn close_session_rejects_invalid_utf8() {
        let capsule = Capsule::new(WT_CLOSE_SESSION, Bytes::from_static(&[0, 0, 0, 1, 0xff]));
        assert!(matches!(
            ControlCapsule::parse(&capsule),
            Err(ControlError::InvalidUtf8)
        ));
    }

    #[test]
    fn varint_with_trailing_bytes_is_rejected() {
        let capsule = Capsule::new(WT_MAX_DATA, Bytes::from_static(&[0x01, 0x02]));
        assert!(matches!(
            ControlCapsule::parse(&capsule),
            Err(ControlError::InvalidPayload(_))
        ));
    }
}
