//! Фреймы QUIC (RFC 9000 §19, RFC 9221 §4).

use crate::cid::ConnectionId;
use crate::error::{Error, Result};
use crate::varint::{self, VarInt, MAX_VALUE};
use bytes::Bytes;

pub mod frame_type {
    pub const PADDING: u64 = 0x00;
    pub const PING: u64 = 0x01;
    pub const ACK: u64 = 0x02;
    pub const ACK_ECN: u64 = 0x03;
    pub const RESET_STREAM: u64 = 0x04;
    pub const STOP_SENDING: u64 = 0x05;
    pub const CRYPTO: u64 = 0x06;
    pub const NEW_TOKEN: u64 = 0x07;
    pub const STREAM_MIN: u64 = 0x08;
    pub const STREAM_MAX: u64 = 0x0f;
    pub const MAX_DATA: u64 = 0x10;
    pub const MAX_STREAM_DATA: u64 = 0x11;
    pub const MAX_STREAMS_BIDI: u64 = 0x12;
    pub const MAX_STREAMS_UNI: u64 = 0x13;
    pub const DATA_BLOCKED: u64 = 0x14;
    pub const STREAM_DATA_BLOCKED: u64 = 0x15;
    pub const STREAMS_BLOCKED_BIDI: u64 = 0x16;
    pub const STREAMS_BLOCKED_UNI: u64 = 0x17;
    pub const NEW_CONNECTION_ID: u64 = 0x18;
    pub const RETIRE_CONNECTION_ID: u64 = 0x19;
    pub const PATH_CHALLENGE: u64 = 0x1a;
    pub const PATH_RESPONSE: u64 = 0x1b;
    pub const CONNECTION_CLOSE_TRANSPORT: u64 = 0x1c;
    pub const CONNECTION_CLOSE_APPLICATION: u64 = 0x1d;
    pub const HANDSHAKE_DONE: u64 = 0x1e;
    pub const RESET_STREAM_AT: u64 = 0x24;
    pub const DATAGRAM: u64 = 0x30;
    pub const DATAGRAM_WITH_LENGTH: u64 = 0x31;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Bidi,
    Uni,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AckRange {
    pub smallest: u64,
    pub largest: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EcnCounts {
    pub ect0: u64,
    pub ect1: u64,
    pub ce: u64,
}

impl EcnCounts {
    pub const ZERO: Self = Self {
        ect0: 0,
        ect1: 0,
        ce: 0,
    };

    pub const fn total(self) -> u64 {
        self.ect0.saturating_add(self.ect1).saturating_add(self.ce)
    }

    pub const fn is_zero(self) -> bool {
        self.ect0 == 0 && self.ect1 == 0 && self.ce == 0
    }

    pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            ect0: self.ect0.saturating_add(other.ect0),
            ect1: self.ect1.saturating_add(other.ect1),
            ce: self.ce.saturating_add(other.ce),
        }
    }

    pub fn checked_delta(self, base: Self) -> Option<Self> {
        Some(Self {
            ect0: self.ect0.checked_sub(base.ect0)?,
            ect1: self.ect1.checked_sub(base.ect1)?,
            ce: self.ce.checked_sub(base.ce)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AckFrame {
    pub largest_acknowledged: u64,
    pub ack_delay: u64,
    pub ranges: Vec<AckRange>,
    pub ecn: Option<EcnCounts>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetStreamFrame {
    pub stream_id: u64,
    pub application_error_code: u64,
    pub final_size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetStreamAtFrame {
    pub stream_id: u64,
    pub application_error_code: u64,
    pub final_size: u64,
    pub reliable_size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopSendingFrame {
    pub stream_id: u64,
    pub application_error_code: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CryptoFrame {
    pub offset: u64,
    pub data: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTokenFrame {
    pub token: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamFrame {
    pub stream_id: u64,
    pub offset: u64,
    pub data: Bytes,
    pub fin: bool,
    pub has_length: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaxStreamDataFrame {
    pub stream_id: u64,
    pub maximum_data: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaxStreamsFrame {
    pub direction: Direction,
    pub maximum_streams: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamDataBlockedFrame {
    pub stream_id: u64,
    pub stream_data_limit: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamsBlockedFrame {
    pub direction: Direction,
    pub stream_limit: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewConnectionIdFrame {
    pub sequence_number: u64,
    pub retire_prior_to: u64,
    pub connection_id: ConnectionId,
    pub stateless_reset_token: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionCloseFrame {
    pub error_code: u64,
    pub frame_type: Option<u64>,
    pub reason: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatagramFrame {
    pub data: Bytes,
    pub has_length: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    Padding,
    Ping,
    Ack(AckFrame),
    ResetStream(ResetStreamFrame),
    ResetStreamAt(ResetStreamAtFrame),
    StopSending(StopSendingFrame),
    Crypto(CryptoFrame),
    NewToken(NewTokenFrame),
    Stream(StreamFrame),
    MaxData(u64),
    MaxStreamData(MaxStreamDataFrame),
    MaxStreams(MaxStreamsFrame),
    DataBlocked(u64),
    StreamDataBlocked(StreamDataBlockedFrame),
    StreamsBlocked(StreamsBlockedFrame),
    NewConnectionId(NewConnectionIdFrame),
    RetireConnectionId(u64),
    PathChallenge([u8; 8]),
    PathResponse([u8; 8]),
    ConnectionClose(ConnectionCloseFrame),
    HandshakeDone,
    #[cfg(feature = "datagram")]
    Datagram(DatagramFrame),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_ack_ranges: usize,
    pub max_frames: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_ack_ranges: 1024,
            max_frames: 65_536,
        }
    }
}

impl Frame {
    pub fn decode(buf: &[u8], limits: &Limits) -> Result<(Self, usize)> {
        let mut cursor = Cursor::new(buf);
        let frame_type = cursor.varint()?;
        let frame = match frame_type {
            frame_type::PADDING => Self::Padding,
            frame_type::PING => Self::Ping,
            frame_type::ACK | frame_type::ACK_ECN => Self::Ack(decode_ack(
                &mut cursor,
                frame_type == frame_type::ACK_ECN,
                limits,
            )?),
            frame_type::RESET_STREAM => Self::ResetStream(ResetStreamFrame {
                stream_id: cursor.varint()?,
                application_error_code: cursor.varint()?,
                final_size: cursor.varint()?,
            }),
            frame_type::RESET_STREAM_AT => {
                let stream_id = cursor.varint()?;
                let application_error_code = cursor.varint()?;
                let final_size = cursor.varint()?;
                let reliable_size = cursor.varint()?;
                if reliable_size > final_size {
                    return Err(Error::MalformedFrame("reliable_size больше final_size"));
                }
                Self::ResetStreamAt(ResetStreamAtFrame {
                    stream_id,
                    application_error_code,
                    final_size,
                    reliable_size,
                })
            }
            frame_type::STOP_SENDING => Self::StopSending(StopSendingFrame {
                stream_id: cursor.varint()?,
                application_error_code: cursor.varint()?,
            }),
            frame_type::CRYPTO => {
                let offset = cursor.varint()?;
                let length = cursor.varint_len()?;
                Self::Crypto(CryptoFrame {
                    offset,
                    data: Bytes::copy_from_slice(cursor.take(length)?),
                })
            }
            frame_type::NEW_TOKEN => {
                let length = cursor.varint_len()?;
                Self::NewToken(NewTokenFrame {
                    token: Bytes::copy_from_slice(cursor.take(length)?),
                })
            }
            frame_type::STREAM_MIN..=frame_type::STREAM_MAX => {
                Self::Stream(decode_stream(&mut cursor, frame_type)?)
            }
            frame_type::MAX_DATA => Self::MaxData(cursor.varint()?),
            frame_type::MAX_STREAM_DATA => Self::MaxStreamData(MaxStreamDataFrame {
                stream_id: cursor.varint()?,
                maximum_data: cursor.varint()?,
            }),
            frame_type::MAX_STREAMS_BIDI | frame_type::MAX_STREAMS_UNI => {
                Self::MaxStreams(MaxStreamsFrame {
                    direction: direction(frame_type == frame_type::MAX_STREAMS_UNI),
                    maximum_streams: cursor.varint()?,
                })
            }
            frame_type::DATA_BLOCKED => Self::DataBlocked(cursor.varint()?),
            frame_type::STREAM_DATA_BLOCKED => Self::StreamDataBlocked(StreamDataBlockedFrame {
                stream_id: cursor.varint()?,
                stream_data_limit: cursor.varint()?,
            }),
            frame_type::STREAMS_BLOCKED_BIDI | frame_type::STREAMS_BLOCKED_UNI => {
                Self::StreamsBlocked(StreamsBlockedFrame {
                    direction: direction(frame_type == frame_type::STREAMS_BLOCKED_UNI),
                    stream_limit: cursor.varint()?,
                })
            }
            frame_type::NEW_CONNECTION_ID => {
                Self::NewConnectionId(decode_new_connection_id(&mut cursor)?)
            }
            frame_type::RETIRE_CONNECTION_ID => Self::RetireConnectionId(cursor.varint()?),
            frame_type::PATH_CHALLENGE => Self::PathChallenge(cursor.array()?),
            frame_type::PATH_RESPONSE => Self::PathResponse(cursor.array()?),
            frame_type::CONNECTION_CLOSE_TRANSPORT | frame_type::CONNECTION_CLOSE_APPLICATION => {
                let error_code = cursor.varint()?;
                let transport_frame = if frame_type == frame_type::CONNECTION_CLOSE_TRANSPORT {
                    Some(cursor.varint()?)
                } else {
                    None
                };
                let length = cursor.varint_len()?;
                Self::ConnectionClose(ConnectionCloseFrame {
                    error_code,
                    frame_type: transport_frame,
                    reason: Bytes::copy_from_slice(cursor.take(length)?),
                })
            }
            frame_type::HANDSHAKE_DONE => Self::HandshakeDone,
            #[cfg(feature = "datagram")]
            frame_type::DATAGRAM => Self::Datagram(DatagramFrame {
                data: Bytes::copy_from_slice(cursor.take_rest()),
                has_length: false,
            }),
            #[cfg(feature = "datagram")]
            frame_type::DATAGRAM_WITH_LENGTH => {
                let length = cursor.varint_len()?;
                Self::Datagram(DatagramFrame {
                    data: Bytes::copy_from_slice(cursor.take(length)?),
                    has_length: true,
                })
            }
            other => return Err(Error::UnknownFrameType(other)),
        };
        Ok((frame, cursor.position()))
    }

    pub fn decode_all(buf: &[u8], limits: &Limits) -> Result<Vec<Self>> {
        let mut frames = Vec::new();
        let mut position = 0usize;
        while position < buf.len() {
            if frames.len() >= limits.max_frames {
                return Err(Error::TooManyFrames);
            }
            let (frame, consumed) = Self::decode(&buf[position..], limits)?;
            if consumed == 0 {
                return Err(Error::MalformedFrame("фрейм нулевой длины"));
            }
            frames.push(frame);
            position += consumed;
        }
        Ok(frames)
    }

    pub fn encode(&self, buf: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::Padding => buf.push(0),
            Self::Ping => put_varint(buf, frame_type::PING)?,
            Self::Ack(ack) => encode_ack(ack, buf)?,
            Self::ResetStream(frame) => {
                put_varint(buf, frame_type::RESET_STREAM)?;
                put_varint(buf, frame.stream_id)?;
                put_varint(buf, frame.application_error_code)?;
                put_varint(buf, frame.final_size)?;
            }
            Self::ResetStreamAt(frame) => {
                if frame.reliable_size > frame.final_size {
                    return Err(Error::MalformedFrame("reliable_size больше final_size"));
                }
                put_varint(buf, frame_type::RESET_STREAM_AT)?;
                put_varint(buf, frame.stream_id)?;
                put_varint(buf, frame.application_error_code)?;
                put_varint(buf, frame.final_size)?;
                put_varint(buf, frame.reliable_size)?;
            }
            Self::StopSending(frame) => {
                put_varint(buf, frame_type::STOP_SENDING)?;
                put_varint(buf, frame.stream_id)?;
                put_varint(buf, frame.application_error_code)?;
            }
            Self::Crypto(frame) => {
                put_varint(buf, frame_type::CRYPTO)?;
                put_varint(buf, frame.offset)?;
                put_length(buf, frame.data.len())?;
                buf.extend_from_slice(&frame.data);
            }
            Self::NewToken(frame) => {
                put_varint(buf, frame_type::NEW_TOKEN)?;
                put_length(buf, frame.token.len())?;
                buf.extend_from_slice(&frame.token);
            }
            Self::Stream(frame) => {
                let mut encoded_type = frame_type::STREAM_MIN;
                if frame.offset != 0 {
                    encoded_type |= 0x04;
                }
                if frame.has_length {
                    encoded_type |= 0x02;
                }
                if frame.fin {
                    encoded_type |= 0x01;
                }
                put_varint(buf, encoded_type)?;
                put_varint(buf, frame.stream_id)?;
                if frame.offset != 0 {
                    put_varint(buf, frame.offset)?;
                }
                if frame.has_length {
                    put_length(buf, frame.data.len())?;
                }
                buf.extend_from_slice(&frame.data);
            }
            Self::MaxData(value) => {
                put_varint(buf, frame_type::MAX_DATA)?;
                put_varint(buf, *value)?;
            }
            Self::MaxStreamData(frame) => {
                put_varint(buf, frame_type::MAX_STREAM_DATA)?;
                put_varint(buf, frame.stream_id)?;
                put_varint(buf, frame.maximum_data)?;
            }
            Self::MaxStreams(frame) => {
                put_varint(
                    buf,
                    match frame.direction {
                        Direction::Bidi => frame_type::MAX_STREAMS_BIDI,
                        Direction::Uni => frame_type::MAX_STREAMS_UNI,
                    },
                )?;
                put_varint(buf, frame.maximum_streams)?;
            }
            Self::DataBlocked(value) => {
                put_varint(buf, frame_type::DATA_BLOCKED)?;
                put_varint(buf, *value)?;
            }
            Self::StreamDataBlocked(frame) => {
                put_varint(buf, frame_type::STREAM_DATA_BLOCKED)?;
                put_varint(buf, frame.stream_id)?;
                put_varint(buf, frame.stream_data_limit)?;
            }
            Self::StreamsBlocked(frame) => {
                put_varint(
                    buf,
                    match frame.direction {
                        Direction::Bidi => frame_type::STREAMS_BLOCKED_BIDI,
                        Direction::Uni => frame_type::STREAMS_BLOCKED_UNI,
                    },
                )?;
                put_varint(buf, frame.stream_limit)?;
            }
            Self::NewConnectionId(frame) => {
                put_varint(buf, frame_type::NEW_CONNECTION_ID)?;
                put_varint(buf, frame.sequence_number)?;
                put_varint(buf, frame.retire_prior_to)?;
                if frame.retire_prior_to > frame.sequence_number {
                    return Err(Error::MalformedFrame(
                        "retire_prior_to больше sequence_number",
                    ));
                }
                buf.push(frame.connection_id.len() as u8);
                buf.extend_from_slice(frame.connection_id.as_slice());
                buf.extend_from_slice(&frame.stateless_reset_token);
            }
            Self::RetireConnectionId(sequence) => {
                put_varint(buf, frame_type::RETIRE_CONNECTION_ID)?;
                put_varint(buf, *sequence)?;
            }
            Self::PathChallenge(data) => {
                put_varint(buf, frame_type::PATH_CHALLENGE)?;
                buf.extend_from_slice(data);
            }
            Self::PathResponse(data) => {
                put_varint(buf, frame_type::PATH_RESPONSE)?;
                buf.extend_from_slice(data);
            }
            Self::ConnectionClose(frame) => {
                let encoded_type = match frame.frame_type {
                    Some(_) => frame_type::CONNECTION_CLOSE_TRANSPORT,
                    None => frame_type::CONNECTION_CLOSE_APPLICATION,
                };
                put_varint(buf, encoded_type)?;
                put_varint(buf, frame.error_code)?;
                if let Some(transport_frame) = frame.frame_type {
                    put_varint(buf, transport_frame)?;
                }
                put_length(buf, frame.reason.len())?;
                buf.extend_from_slice(&frame.reason);
            }
            Self::HandshakeDone => put_varint(buf, frame_type::HANDSHAKE_DONE)?,
            #[cfg(feature = "datagram")]
            Self::Datagram(frame) => {
                put_varint(
                    buf,
                    if frame.has_length {
                        frame_type::DATAGRAM_WITH_LENGTH
                    } else {
                        frame_type::DATAGRAM
                    },
                )?;
                if frame.has_length {
                    put_length(buf, frame.data.len())?;
                }
                buf.extend_from_slice(&frame.data);
            }
        }
        Ok(())
    }

    pub const fn is_ack_eliciting(&self) -> bool {
        !matches!(
            self,
            Self::Padding | Self::Ack(_) | Self::ConnectionClose(_)
        )
    }

    pub fn encode_to_vec(&self) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        self.encode(&mut buf)?;
        Ok(buf)
    }

    pub fn frame_type(&self) -> u64 {
        match self {
            Self::Padding => frame_type::PADDING,
            Self::Ping => frame_type::PING,
            Self::Ack(ack) => {
                if ack.ecn.is_some() {
                    frame_type::ACK_ECN
                } else {
                    frame_type::ACK
                }
            }
            Self::ResetStream(_) => frame_type::RESET_STREAM,
            Self::ResetStreamAt(_) => frame_type::RESET_STREAM_AT,
            Self::StopSending(_) => frame_type::STOP_SENDING,
            Self::Crypto(_) => frame_type::CRYPTO,
            Self::NewToken(_) => frame_type::NEW_TOKEN,
            Self::Stream(frame) => {
                let mut encoded_type = frame_type::STREAM_MIN;
                if frame.offset != 0 {
                    encoded_type |= 0x04;
                }
                if frame.has_length {
                    encoded_type |= 0x02;
                }
                if frame.fin {
                    encoded_type |= 0x01;
                }
                encoded_type
            }
            Self::MaxData(_) => frame_type::MAX_DATA,
            Self::MaxStreamData(_) => frame_type::MAX_STREAM_DATA,
            Self::MaxStreams(frame) => match frame.direction {
                Direction::Bidi => frame_type::MAX_STREAMS_BIDI,
                Direction::Uni => frame_type::MAX_STREAMS_UNI,
            },
            Self::DataBlocked(_) => frame_type::DATA_BLOCKED,
            Self::StreamDataBlocked(_) => frame_type::STREAM_DATA_BLOCKED,
            Self::StreamsBlocked(frame) => match frame.direction {
                Direction::Bidi => frame_type::STREAMS_BLOCKED_BIDI,
                Direction::Uni => frame_type::STREAMS_BLOCKED_UNI,
            },
            Self::NewConnectionId(_) => frame_type::NEW_CONNECTION_ID,
            Self::RetireConnectionId(_) => frame_type::RETIRE_CONNECTION_ID,
            Self::PathChallenge(_) => frame_type::PATH_CHALLENGE,
            Self::PathResponse(_) => frame_type::PATH_RESPONSE,
            Self::ConnectionClose(frame) => match frame.frame_type {
                Some(_) => frame_type::CONNECTION_CLOSE_TRANSPORT,
                None => frame_type::CONNECTION_CLOSE_APPLICATION,
            },
            Self::HandshakeDone => frame_type::HANDSHAKE_DONE,
            #[cfg(feature = "datagram")]
            Self::Datagram(frame) => {
                if frame.has_length {
                    frame_type::DATAGRAM_WITH_LENGTH
                } else {
                    frame_type::DATAGRAM
                }
            }
        }
    }
}

fn direction(uni: bool) -> Direction {
    if uni {
        Direction::Uni
    } else {
        Direction::Bidi
    }
}

fn decode_ack(cursor: &mut Cursor<'_>, ecn: bool, limits: &Limits) -> Result<AckFrame> {
    let largest_acknowledged = cursor.varint()?;
    let ack_delay = cursor.varint()?;
    let range_count = cursor.varint()?;
    let first_ack_range = cursor.varint()?;
    if range_count > limits.max_ack_ranges as u64 {
        return Err(Error::TooManyAckRanges);
    }
    if first_ack_range > largest_acknowledged {
        return Err(Error::MalformedFrame("first_ack_range больше largest"));
    }
    let mut smallest = largest_acknowledged - first_ack_range;
    let range_count = usize::try_from(range_count).map_err(|_| Error::TooManyAckRanges)?;
    let mut ranges = Vec::with_capacity(range_count + 1);
    ranges.push(AckRange {
        smallest,
        largest: largest_acknowledged,
    });
    for _ in 0..range_count {
        let gap = cursor.varint()?;
        let range_length = cursor.varint()?;
        let gap = gap
            .checked_add(2)
            .ok_or(Error::MalformedFrame("переполнение ACK gap"))?;
        let largest = smallest
            .checked_sub(gap)
            .ok_or(Error::MalformedFrame("некорректный ACK gap"))?;
        let smallest_new = largest
            .checked_sub(range_length)
            .ok_or(Error::MalformedFrame("некорректный ACK range"))?;
        ranges.push(AckRange {
            smallest: smallest_new,
            largest,
        });
        smallest = smallest_new;
    }
    let ecn = if ecn {
        Some(EcnCounts {
            ect0: cursor.varint()?,
            ect1: cursor.varint()?,
            ce: cursor.varint()?,
        })
    } else {
        None
    };
    Ok(AckFrame {
        largest_acknowledged,
        ack_delay,
        ranges,
        ecn,
    })
}

fn encode_ack(ack: &AckFrame, buf: &mut Vec<u8>) -> Result<()> {
    let first = ack
        .ranges
        .first()
        .ok_or(Error::MalformedFrame("ACK без диапазонов"))?;
    if first.largest != ack.largest_acknowledged {
        return Err(Error::MalformedFrame(
            "largest_acknowledged не совпадает с первым диапазоном",
        ));
    }
    if first.smallest > first.largest {
        return Err(Error::MalformedFrame("некорректный ACK диапазон"));
    }
    put_varint(
        buf,
        if ack.ecn.is_some() {
            frame_type::ACK_ECN
        } else {
            frame_type::ACK
        },
    )?;
    put_varint(buf, ack.largest_acknowledged)?;
    put_varint(buf, ack.ack_delay)?;
    put_varint(buf, (ack.ranges.len() - 1) as u64)?;
    put_varint(buf, first.largest - first.smallest)?;
    let mut previous_smallest = first.smallest;
    for range in &ack.ranges[1..] {
        if range.smallest > range.largest {
            return Err(Error::MalformedFrame("некорректный ACK диапазон"));
        }
        if range.largest + 2 > previous_smallest {
            return Err(Error::MalformedFrame("перекрывающиеся ACK диапазоны"));
        }
        put_varint(buf, previous_smallest - range.largest - 2)?;
        put_varint(buf, range.largest - range.smallest)?;
        previous_smallest = range.smallest;
    }
    if let Some(ecn) = ack.ecn {
        put_varint(buf, ecn.ect0)?;
        put_varint(buf, ecn.ect1)?;
        put_varint(buf, ecn.ce)?;
    }
    Ok(())
}

fn decode_stream(cursor: &mut Cursor<'_>, encoded_type: u64) -> Result<StreamFrame> {
    let stream_id = cursor.varint()?;
    let offset = if encoded_type & 0x04 != 0 {
        cursor.varint()?
    } else {
        0
    };
    let (data, has_length) = if encoded_type & 0x02 != 0 {
        let length = cursor.varint_len()?;
        (cursor.take(length)?, true)
    } else {
        (cursor.take_rest(), false)
    };
    Ok(StreamFrame {
        stream_id,
        offset,
        data: Bytes::copy_from_slice(data),
        fin: encoded_type & 0x01 != 0,
        has_length,
    })
}

fn decode_new_connection_id(cursor: &mut Cursor<'_>) -> Result<NewConnectionIdFrame> {
    let sequence_number = cursor.varint()?;
    let retire_prior_to = cursor.varint()?;
    if retire_prior_to > sequence_number {
        return Err(Error::MalformedFrame(
            "retire_prior_to больше sequence_number",
        ));
    }
    let connection_id_len = usize::from(cursor.u8()?);
    if !(1..=ConnectionId::MAX_LEN).contains(&connection_id_len) {
        return Err(Error::InvalidConnectionIdLength(connection_id_len));
    }
    let connection_id = ConnectionId::from_slice(cursor.take(connection_id_len)?)?;
    let stateless_reset_token: [u8; 16] = cursor
        .take(16)?
        .try_into()
        .map_err(|_| Error::UnexpectedEnd)?;
    Ok(NewConnectionIdFrame {
        sequence_number,
        retire_prior_to,
        connection_id,
        stateless_reset_token,
    })
}

fn put_varint(buf: &mut Vec<u8>, value: u64) -> Result<()> {
    varint::encode(value, buf)
}

fn put_length(buf: &mut Vec<u8>, length: usize) -> Result<()> {
    let length = u64::try_from(length).map_err(|_| Error::LengthExceedsPacket)?;
    if length > MAX_VALUE {
        return Err(Error::LengthExceedsPacket);
    }
    varint::encode(length, buf)
}

struct Cursor<'a> {
    buf: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, position: 0 }
    }

    fn position(&self) -> usize {
        self.position
    }

    fn remaining(&self) -> &'a [u8] {
        self.buf.get(self.position..).unwrap_or(&[])
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(length)
            .ok_or(Error::UnexpectedEnd)?;
        let bytes = self
            .buf
            .get(self.position..end)
            .ok_or(Error::UnexpectedEnd)?;
        self.position = end;
        Ok(bytes)
    }

    fn take_rest(&mut self) -> &'a [u8] {
        let bytes = self.remaining();
        self.position = self.buf.len();
        bytes
    }

    fn u8(&mut self) -> Result<u8> {
        let bytes = self.take(1)?;
        Ok(bytes[0])
    }

    fn array(&mut self) -> Result<[u8; 8]> {
        self.take(8)?.try_into().map_err(|_| Error::UnexpectedEnd)
    }

    fn varint(&mut self) -> Result<u64> {
        let (value, consumed) = VarInt::decode(self.remaining())?;
        self.position += consumed;
        Ok(value.get())
    }

    fn varint_len(&mut self) -> Result<usize> {
        let value = self.varint()?;
        usize::try_from(value).map_err(|_| Error::LengthExceedsPacket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(frame: Frame) {
        let encoded = frame.encode_to_vec().expect("encode");
        let (decoded, consumed) = Frame::decode(&encoded, &Limits::default()).expect("decode");
        assert_eq!(consumed, encoded.len());
        assert_eq!(decoded, frame);
        assert_eq!(decoded.frame_type(), frame.frame_type());
    }

    fn cid(bytes: &[u8]) -> ConnectionId {
        ConnectionId::from_slice(bytes).expect("cid")
    }

    fn ack() -> AckFrame {
        AckFrame {
            largest_acknowledged: 100,
            ack_delay: 25,
            ranges: vec![
                AckRange {
                    smallest: 90,
                    largest: 100,
                },
                AckRange {
                    smallest: 80,
                    largest: 85,
                },
                AckRange {
                    smallest: 1,
                    largest: 3,
                },
            ],
            ecn: None,
        }
    }

    #[test]
    fn padding_and_ping() {
        roundtrip(Frame::Padding);
        roundtrip(Frame::Ping);
    }

    #[test]
    fn ack_roundtrip() {
        roundtrip(Frame::Ack(ack()));
    }

    #[test]
    fn ack_with_ecn_roundtrip() {
        roundtrip(Frame::Ack(AckFrame {
            ecn: Some(EcnCounts {
                ect0: 7,
                ect1: 9,
                ce: 11,
            }),
            ..ack()
        }));
    }

    #[test]
    fn ack_single_range_roundtrip() {
        roundtrip(Frame::Ack(AckFrame {
            largest_acknowledged: 5,
            ack_delay: 0,
            ranges: vec![AckRange {
                smallest: 5,
                largest: 5,
            }],
            ecn: None,
        }));
    }

    #[test]
    fn stream_roundtrip_all_flag_combinations() {
        for offset in [0, 42] {
            for has_length in [false, true] {
                for fin in [false, true] {
                    roundtrip(Frame::Stream(StreamFrame {
                        stream_id: 4,
                        offset,
                        data: Bytes::from_static(b"payload"),
                        fin,
                        has_length,
                    }));
                }
            }
        }
    }

    #[test]
    fn reset_and_stop_sending_roundtrip() {
        roundtrip(Frame::ResetStream(ResetStreamFrame {
            stream_id: 1,
            application_error_code: 2,
            final_size: 3,
        }));
        roundtrip(Frame::StopSending(StopSendingFrame {
            stream_id: 1,
            application_error_code: 2,
        }));
    }

    #[test]
    fn crypto_and_new_token_roundtrip() {
        roundtrip(Frame::Crypto(CryptoFrame {
            offset: 1000,
            data: Bytes::from_static(b"handshake"),
        }));
        roundtrip(Frame::NewToken(NewTokenFrame {
            token: Bytes::from_static(b"token"),
        }));
    }

    #[test]
    fn flow_control_roundtrip() {
        roundtrip(Frame::MaxData(1_000));
        roundtrip(Frame::MaxStreamData(MaxStreamDataFrame {
            stream_id: 8,
            maximum_data: 2_000,
        }));
        roundtrip(Frame::MaxStreams(MaxStreamsFrame {
            direction: Direction::Bidi,
            maximum_streams: 10,
        }));
        roundtrip(Frame::MaxStreams(MaxStreamsFrame {
            direction: Direction::Uni,
            maximum_streams: 20,
        }));
        roundtrip(Frame::DataBlocked(3_000));
        roundtrip(Frame::StreamDataBlocked(StreamDataBlockedFrame {
            stream_id: 4,
            stream_data_limit: 5_000,
        }));
        roundtrip(Frame::StreamsBlocked(StreamsBlockedFrame {
            direction: Direction::Bidi,
            stream_limit: 6_000,
        }));
        roundtrip(Frame::StreamsBlocked(StreamsBlockedFrame {
            direction: Direction::Uni,
            stream_limit: 7_000,
        }));
    }

    #[test]
    fn connection_id_frames_roundtrip() {
        roundtrip(Frame::NewConnectionId(NewConnectionIdFrame {
            sequence_number: 2,
            retire_prior_to: 1,
            connection_id: cid(&[1, 2, 3, 4]),
            stateless_reset_token: [0xab; 16],
        }));
        roundtrip(Frame::RetireConnectionId(9));
    }

    #[test]
    fn path_frames_roundtrip() {
        roundtrip(Frame::PathChallenge([1; 8]));
        roundtrip(Frame::PathResponse([2; 8]));
    }

    #[test]
    fn connection_close_roundtrip() {
        roundtrip(Frame::ConnectionClose(ConnectionCloseFrame {
            error_code: 0x0a,
            frame_type: Some(frame_type::STREAM_MIN),
            reason: Bytes::from_static(b"transport close"),
        }));
        roundtrip(Frame::ConnectionClose(ConnectionCloseFrame {
            error_code: 0x100,
            frame_type: None,
            reason: Bytes::from_static(b"application close"),
        }));
    }

    #[test]
    fn handshake_done_roundtrip() {
        roundtrip(Frame::HandshakeDone);
    }

    #[cfg(feature = "datagram")]
    #[test]
    fn datagram_roundtrip() {
        roundtrip(Frame::Datagram(DatagramFrame {
            data: Bytes::from_static(b"datagram"),
            has_length: false,
        }));
        roundtrip(Frame::Datagram(DatagramFrame {
            data: Bytes::from_static(b"datagram"),
            has_length: true,
        }));
    }

    #[test]
    fn multiple_frames_roundtrip() {
        let frames = vec![
            Frame::Ping,
            Frame::Ack(ack()),
            Frame::Stream(StreamFrame {
                stream_id: 4,
                offset: 0,
                data: Bytes::from_static(b"hello"),
                fin: true,
                has_length: true,
            }),
            Frame::Padding,
            Frame::MaxData(100),
        ];
        let mut encoded = Vec::new();
        for frame in &frames {
            frame.encode(&mut encoded).expect("encode");
        }
        assert_eq!(
            Frame::decode_all(&encoded, &Limits::default()).expect("decode"),
            frames
        );
    }

    #[test]
    fn stream_without_length_consumes_rest() {
        let frame = Frame::Stream(StreamFrame {
            stream_id: 4,
            offset: 0,
            data: Bytes::from_static(b"tail"),
            fin: true,
            has_length: false,
        });
        let encoded = frame.encode_to_vec().expect("encode");
        let (decoded, consumed) = Frame::decode(&encoded, &Limits::default()).expect("decode");
        assert_eq!(consumed, encoded.len());
        assert_eq!(decoded, frame);
    }

    #[test]
    fn unknown_frame_type_rejected() {
        let mut encoded = Vec::new();
        varint::encode(0x40, &mut encoded).expect("encode");
        assert_eq!(
            Frame::decode(&encoded, &Limits::default()),
            Err(Error::UnknownFrameType(0x40))
        );
    }

    #[test]
    fn reset_stream_at_roundtrip_and_bounds() {
        roundtrip(Frame::ResetStreamAt(ResetStreamAtFrame {
            stream_id: 4,
            application_error_code: 7,
            final_size: 10,
            reliable_size: 5,
        }));
        roundtrip(Frame::ResetStreamAt(ResetStreamAtFrame {
            stream_id: 0,
            application_error_code: 0,
            final_size: 0,
            reliable_size: 0,
        }));
        roundtrip(Frame::ResetStreamAt(ResetStreamAtFrame {
            stream_id: MAX_VALUE,
            application_error_code: MAX_VALUE,
            final_size: MAX_VALUE,
            reliable_size: MAX_VALUE,
        }));
        roundtrip(Frame::ResetStreamAt(ResetStreamAtFrame {
            stream_id: 12,
            application_error_code: 3,
            final_size: 8,
            reliable_size: 8,
        }));
        let invalid = Frame::ResetStreamAt(ResetStreamAtFrame {
            stream_id: 1,
            application_error_code: 2,
            final_size: 3,
            reliable_size: 4,
        });
        assert!(invalid.encode_to_vec().is_err());
        let mut encoded = Vec::new();
        varint::encode(frame_type::RESET_STREAM_AT, &mut encoded).expect("type");
        varint::encode(1, &mut encoded).expect("stream");
        varint::encode(2, &mut encoded).expect("code");
        varint::encode(3, &mut encoded).expect("final");
        varint::encode(4, &mut encoded).expect("reliable");
        assert!(Frame::decode(&encoded, &Limits::default()).is_err());
        assert!(invalid.is_ack_eliciting());
        assert_eq!(invalid.frame_type(), frame_type::RESET_STREAM_AT);
    }

    #[test]
    fn truncated_frames_do_not_panic() {
        #[allow(unused_mut)]
        let mut frames = vec![
            Frame::Padding,
            Frame::Ping,
            Frame::Ack(ack()),
            Frame::ResetStream(ResetStreamFrame {
                stream_id: 1,
                application_error_code: 2,
                final_size: 3,
            }),
            Frame::ResetStreamAt(ResetStreamAtFrame {
                stream_id: 1,
                application_error_code: 2,
                final_size: 3,
                reliable_size: 2,
            }),
            Frame::StopSending(StopSendingFrame {
                stream_id: 1,
                application_error_code: 2,
            }),
            Frame::Crypto(CryptoFrame {
                offset: 1,
                data: Bytes::from_static(b"data"),
            }),
            Frame::NewToken(NewTokenFrame {
                token: Bytes::from_static(b"token"),
            }),
            Frame::Stream(StreamFrame {
                stream_id: 1,
                offset: 1,
                data: Bytes::from_static(b"data"),
                fin: true,
                has_length: true,
            }),
            Frame::MaxData(1),
            Frame::MaxStreamData(MaxStreamDataFrame {
                stream_id: 1,
                maximum_data: 2,
            }),
            Frame::MaxStreams(MaxStreamsFrame {
                direction: Direction::Uni,
                maximum_streams: 2,
            }),
            Frame::DataBlocked(1),
            Frame::StreamDataBlocked(StreamDataBlockedFrame {
                stream_id: 1,
                stream_data_limit: 2,
            }),
            Frame::StreamsBlocked(StreamsBlockedFrame {
                direction: Direction::Bidi,
                stream_limit: 2,
            }),
            Frame::NewConnectionId(NewConnectionIdFrame {
                sequence_number: 1,
                retire_prior_to: 0,
                connection_id: cid(&[1]),
                stateless_reset_token: [0; 16],
            }),
            Frame::RetireConnectionId(1),
            Frame::PathChallenge([0; 8]),
            Frame::PathResponse([0; 8]),
            Frame::ConnectionClose(ConnectionCloseFrame {
                error_code: 1,
                frame_type: Some(2),
                reason: Bytes::from_static(b"reason"),
            }),
            Frame::HandshakeDone,
        ];
        #[cfg(feature = "datagram")]
        frames.push(Frame::Datagram(DatagramFrame {
            data: Bytes::from_static(b"data"),
            has_length: true,
        }));
        for frame in frames {
            let encoded = frame.encode_to_vec().expect("encode");
            for length in 0..encoded.len() {
                let _ = Frame::decode(&encoded[..length], &Limits::default());
            }
            let (decoded, consumed) = Frame::decode(&encoded, &Limits::default()).expect("decode");
            assert_eq!(consumed, encoded.len());
            assert_eq!(decoded, frame);
        }
    }

    #[test]
    fn invalid_ack_ranges_rejected() {
        let mut malformed = Vec::new();
        put_varint(&mut malformed, frame_type::ACK).expect("encode");
        put_varint(&mut malformed, 10).expect("encode");
        put_varint(&mut malformed, 0).expect("encode");
        put_varint(&mut malformed, 0).expect("encode");
        put_varint(&mut malformed, 20).expect("encode");
        assert!(Frame::decode(&malformed, &Limits::default()).is_err());

        let mut negative_gap = Vec::new();
        put_varint(&mut negative_gap, frame_type::ACK).expect("encode");
        put_varint(&mut negative_gap, 10).expect("encode");
        put_varint(&mut negative_gap, 0).expect("encode");
        put_varint(&mut negative_gap, 1).expect("encode");
        put_varint(&mut negative_gap, 0).expect("encode");
        put_varint(&mut negative_gap, 9).expect("encode");
        put_varint(&mut negative_gap, 0).expect("encode");
        assert!(Frame::decode(&negative_gap, &Limits::default()).is_err());

        let overlapping = Frame::Ack(AckFrame {
            largest_acknowledged: 10,
            ack_delay: 0,
            ranges: vec![
                AckRange {
                    smallest: 8,
                    largest: 10,
                },
                AckRange {
                    smallest: 8,
                    largest: 9,
                },
            ],
            ecn: None,
        });
        assert!(overlapping.encode_to_vec().is_err());
    }

    #[test]
    fn ack_range_limit_enforced() {
        let encoded = Frame::Ack(ack()).encode_to_vec().expect("encode");
        let limits = Limits {
            max_ack_ranges: 1,
            ..Limits::default()
        };
        assert_eq!(
            Frame::decode(&encoded, &limits),
            Err(Error::TooManyAckRanges)
        );
    }

    #[test]
    fn invalid_new_connection_id_rejected() {
        let mut encoded = Vec::new();
        put_varint(&mut encoded, frame_type::NEW_CONNECTION_ID).expect("encode");
        put_varint(&mut encoded, 1).expect("encode");
        put_varint(&mut encoded, 2).expect("encode");
        encoded.push(1);
        encoded.push(0);
        encoded.extend_from_slice(&[0; 16]);
        assert!(Frame::decode(&encoded, &Limits::default()).is_err());

        let mut encoded = Vec::new();
        put_varint(&mut encoded, frame_type::NEW_CONNECTION_ID).expect("encode");
        put_varint(&mut encoded, 1).expect("encode");
        put_varint(&mut encoded, 0).expect("encode");
        encoded.push(0);
        encoded.extend_from_slice(&[0; 16]);
        assert_eq!(
            Frame::decode(&encoded, &Limits::default()),
            Err(Error::InvalidConnectionIdLength(0))
        );
    }

    #[test]
    fn zero_length_data_frames_roundtrip() {
        roundtrip(Frame::Crypto(CryptoFrame {
            offset: 0,
            data: Bytes::new(),
        }));
        roundtrip(Frame::NewToken(NewTokenFrame {
            token: Bytes::new(),
        }));
        roundtrip(Frame::Stream(StreamFrame {
            stream_id: 0,
            offset: 0,
            data: Bytes::new(),
            fin: false,
            has_length: true,
        }));
    }

    #[cfg(feature = "datagram")]
    #[test]
    fn zero_length_datagram_roundtrip() {
        roundtrip(Frame::Datagram(DatagramFrame {
            data: Bytes::new(),
            has_length: true,
        }));
    }
}
