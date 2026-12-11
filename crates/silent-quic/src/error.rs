use std::fmt;

pub mod transport_error {
    pub const NO_ERROR: u64 = 0x00;
    pub const INTERNAL_ERROR: u64 = 0x01;
    pub const CONNECTION_REFUSED: u64 = 0x02;
    pub const FLOW_CONTROL_ERROR: u64 = 0x03;
    pub const STREAM_LIMIT_ERROR: u64 = 0x04;
    pub const STREAM_STATE_ERROR: u64 = 0x05;
    pub const FINAL_SIZE_ERROR: u64 = 0x06;
    pub const FRAME_ENCODING_ERROR: u64 = 0x07;
    pub const TRANSPORT_PARAMETER_ERROR: u64 = 0x08;
    pub const CONNECTION_ID_LIMIT_ERROR: u64 = 0x09;
    pub const PROTOCOL_VIOLATION: u64 = 0x0a;
    pub const INVALID_TOKEN: u64 = 0x0b;
    pub const APPLICATION_ERROR: u64 = 0x0c;
    pub const CRYPTO_BUFFER_EXCEEDED: u64 = 0x0d;
    pub const KEY_UPDATE_ERROR: u64 = 0x0e;
    pub const AEAD_LIMIT_REACHED: u64 = 0x0f;
    pub const NO_VIABLE_PATH: u64 = 0x10;
    pub const HANDSHAKE_FAILURE_ALERT: u64 = 0x128;
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    UnexpectedEnd,
    VarIntOverflow,
    NonCanonicalVarInt,
    InvalidFixedBit,
    InvalidConnectionIdLength(usize),
    InvalidPacketNumberLength(u8),
    PacketNumberTooLarge,
    PacketNumberEncoding,
    InvalidPacketType(u8),
    InvalidVersionNegotiation,
    InvalidRetryPacket,
    LengthExceedsPacket,
    UnknownFrameType(u64),
    MalformedFrame(&'static str),
    TooManyAckRanges,
    TooManyFrames,
    DuplicateTransportParameter(u64),
    InvalidTransportParameter(&'static str),
    InvalidHeaderProtection(&'static str),
    Hkdf(&'static str),
    InvalidCryptoKey(&'static str),
    EncryptionFailed,
    DecryptionFailed,
    InvalidPacketLength(&'static str),
    InvalidRetryTag,
    InvalidToken,
    KeyUpdate(&'static str),
    Tls(String),
    InvalidState(&'static str),
    InvalidStream(u64),
    StreamNotWritable,
    StreamNotReadable,
    StreamState(&'static str),
    StreamsExhausted,
    StreamIdOverflow,
    StreamReset(u64),
    FlowControl(&'static str),
    FinalSize(&'static str),
    BufferLimit,
    CryptoBufferExceeded,
    ProtocolViolation(&'static str),
    TlsHandshakeFailed,
    DatagramNotSupported,
    DatagramTooLarge,
    DatagramQueueFull,
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEnd => formatter.write_str("неожиданный конец данных"),
            Self::VarIntOverflow => formatter.write_str("varint выходит за предел 2^62-1"),
            Self::NonCanonicalVarInt => formatter.write_str("varint закодирован не минимально"),
            Self::InvalidFixedBit => formatter.write_str("сброшен Fixed Bit"),
            Self::InvalidConnectionIdLength(length) => {
                write!(formatter, "недопустимая длина Connection ID: {length}")
            }
            Self::InvalidPacketNumberLength(length) => {
                write!(formatter, "недопустимая длина Packet Number: {length}")
            }
            Self::PacketNumberTooLarge => formatter.write_str("Packet Number вне диапазона"),
            Self::PacketNumberEncoding => {
                formatter.write_str("Packet Number требует больше четырёх байт")
            }
            Self::InvalidPacketType(packet_type) => {
                write!(formatter, "неизвестный тип пакета: {packet_type}")
            }
            Self::InvalidVersionNegotiation => {
                formatter.write_str("некорректный Version Negotiation пакет")
            }
            Self::InvalidRetryPacket => formatter.write_str("некорректный Retry пакет"),
            Self::LengthExceedsPacket => {
                formatter.write_str("поле длины выходит за границы пакета")
            }
            Self::UnknownFrameType(frame_type) => {
                write!(formatter, "неизвестный тип фрейма: {frame_type:#x}")
            }
            Self::MalformedFrame(reason) => write!(formatter, "некорректный фрейм: {reason}"),
            Self::TooManyAckRanges => formatter.write_str("слишком много ACK-диапазонов"),
            Self::TooManyFrames => formatter.write_str("слишком много фреймов"),
            Self::DuplicateTransportParameter(id) => {
                write!(formatter, "повторный transport parameter: {id:#x}")
            }
            Self::InvalidTransportParameter(reason) => {
                write!(formatter, "некорректный transport parameter: {reason}")
            }
            Self::InvalidHeaderProtection(reason) => {
                write!(formatter, "ошибка header protection: {reason}")
            }
            Self::Hkdf(reason) => write!(formatter, "ошибка HKDF: {reason}"),
            Self::InvalidCryptoKey(reason) => write!(formatter, "некорректный ключ: {reason}"),
            Self::EncryptionFailed => formatter.write_str("не удалось зашифровать пакет"),
            Self::DecryptionFailed => formatter.write_str("не удалось расшифровать пакет"),
            Self::InvalidPacketLength(reason) => {
                write!(formatter, "некорректная длина пакета: {reason}")
            }
            Self::InvalidRetryTag => formatter.write_str("неверный Retry integrity tag"),
            Self::InvalidToken => formatter.write_str("неверный Retry-токен"),
            Self::KeyUpdate(reason) => write!(formatter, "ошибка Key Update: {reason}"),
            Self::Tls(reason) => write!(formatter, "ошибка TLS: {reason}"),
            Self::InvalidState(reason) => write!(formatter, "недопустимое состояние: {reason}"),
            Self::InvalidStream(id) => write!(formatter, "неизвестный поток: {id}"),
            Self::StreamNotWritable => formatter.write_str("поток не принимает данные"),
            Self::StreamNotReadable => formatter.write_str("поток не отдаёт данные"),
            Self::StreamState(reason) => write!(formatter, "нарушено состояние потока: {reason}"),
            Self::StreamsExhausted => formatter.write_str("лимит потоков исчерпан"),
            Self::StreamIdOverflow => formatter.write_str("переполнение номера потока"),
            Self::StreamReset(code) => write!(formatter, "поток сброшен, код {code}"),
            Self::FlowControl(reason) => write!(formatter, "нарушен flow control: {reason}"),
            Self::FinalSize(reason) => {
                write!(formatter, "некорректный final size потока: {reason}")
            }
            Self::BufferLimit => formatter.write_str("превышен лимит буфера потока"),
            Self::CryptoBufferExceeded => formatter.write_str("превышен буфер CRYPTO"),
            Self::ProtocolViolation(reason) => write!(formatter, "нарушение протокола: {reason}"),
            Self::TlsHandshakeFailed => formatter.write_str("ошибка рукопожатия TLS"),
            Self::DatagramNotSupported => formatter.write_str("DATAGRAM не согласован"),
            Self::DatagramTooLarge => formatter.write_str("датаграмма превышает лимит"),
            Self::DatagramQueueFull => formatter.write_str("очередь датаграмм переполнена"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    pub const fn transport_code(&self) -> u64 {
        use transport_error as code;
        match self {
            Self::FlowControl(_) => code::FLOW_CONTROL_ERROR,
            Self::StreamsExhausted => code::STREAM_LIMIT_ERROR,
            Self::InvalidStream(_)
            | Self::StreamNotWritable
            | Self::StreamNotReadable
            | Self::StreamState(_) => code::STREAM_STATE_ERROR,
            Self::FinalSize(_) => code::FINAL_SIZE_ERROR,
            Self::MalformedFrame(_)
            | Self::UnknownFrameType(_)
            | Self::TooManyAckRanges
            | Self::TooManyFrames
            | Self::VarIntOverflow
            | Self::NonCanonicalVarInt
            | Self::InvalidConnectionIdLength(_)
            | Self::InvalidPacketNumberLength(_)
            | Self::PacketNumberTooLarge
            | Self::PacketNumberEncoding
            | Self::InvalidPacketType(_)
            | Self::LengthExceedsPacket => code::FRAME_ENCODING_ERROR,
            Self::DuplicateTransportParameter(_) | Self::InvalidTransportParameter(_) => {
                code::TRANSPORT_PARAMETER_ERROR
            }
            Self::ProtocolViolation(_) | Self::InvalidState(_) => code::PROTOCOL_VIOLATION,
            Self::InvalidToken => code::INVALID_TOKEN,
            Self::KeyUpdate(_) => code::KEY_UPDATE_ERROR,
            Self::CryptoBufferExceeded => code::CRYPTO_BUFFER_EXCEEDED,
            Self::Tls(_) | Self::TlsHandshakeFailed => code::HANDSHAKE_FAILURE_ALERT,
            _ => code::INTERNAL_ERROR,
        }
    }

    pub const fn is_ignorable(&self) -> bool {
        matches!(
            self,
            Self::UnexpectedEnd
                | Self::LengthExceedsPacket
                | Self::InvalidPacketType(_)
                | Self::InvalidFixedBit
                | Self::InvalidVersionNegotiation
                | Self::InvalidRetryPacket
                | Self::InvalidHeaderProtection(_)
                | Self::EncryptionFailed
                | Self::DecryptionFailed
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_codes_follow_rfc9000() {
        assert_eq!(
            Error::FlowControl("x").transport_code(),
            transport_error::FLOW_CONTROL_ERROR
        );
        assert_eq!(
            Error::StreamsExhausted.transport_code(),
            transport_error::STREAM_LIMIT_ERROR
        );
        assert_eq!(
            Error::StreamState("x").transport_code(),
            transport_error::STREAM_STATE_ERROR
        );
        assert_eq!(
            Error::FinalSize("x").transport_code(),
            transport_error::FINAL_SIZE_ERROR
        );
        assert_eq!(
            Error::MalformedFrame("x").transport_code(),
            transport_error::FRAME_ENCODING_ERROR
        );
        assert_eq!(
            Error::UnknownFrameType(0x40).transport_code(),
            transport_error::FRAME_ENCODING_ERROR
        );
        assert_eq!(
            Error::InvalidTransportParameter("x").transport_code(),
            transport_error::TRANSPORT_PARAMETER_ERROR
        );
        assert_eq!(
            Error::DuplicateTransportParameter(1).transport_code(),
            transport_error::TRANSPORT_PARAMETER_ERROR
        );
        assert_eq!(
            Error::ProtocolViolation("x").transport_code(),
            transport_error::PROTOCOL_VIOLATION
        );
        assert_eq!(
            Error::CryptoBufferExceeded.transport_code(),
            transport_error::CRYPTO_BUFFER_EXCEEDED
        );
        assert_eq!(
            Error::TlsHandshakeFailed.transport_code(),
            transport_error::HANDSHAKE_FAILURE_ALERT
        );
        assert_eq!(
            Error::InvalidToken.transport_code(),
            transport_error::INVALID_TOKEN
        );
        assert_eq!(
            Error::KeyUpdate("x").transport_code(),
            transport_error::KEY_UPDATE_ERROR
        );
        assert_eq!(
            Error::BufferLimit.transport_code(),
            transport_error::INTERNAL_ERROR
        );
    }

    #[test]
    fn packet_errors_are_ignorable() {
        assert!(Error::DecryptionFailed.is_ignorable());
        assert!(Error::UnexpectedEnd.is_ignorable());
        assert!(!Error::MalformedFrame("x").is_ignorable());
        assert!(!Error::FlowControl("x").is_ignorable());
        assert!(!Error::InvalidConnectionIdLength(0).is_ignorable());
    }
}
