use std::fmt;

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
    Tls(String),
    InvalidState(&'static str),
    InvalidStream(u64),
    StreamNotWritable,
    StreamNotReadable,
    StreamsExhausted,
    StreamIdOverflow,
    StreamReset(u64),
    FlowControl(&'static str),
    FinalSize(&'static str),
    BufferLimit,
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
            Self::Tls(reason) => write!(formatter, "ошибка TLS: {reason}"),
            Self::InvalidState(reason) => write!(formatter, "недопустимое состояние: {reason}"),
            Self::InvalidStream(id) => write!(formatter, "неизвестный поток: {id}"),
            Self::StreamNotWritable => formatter.write_str("поток не принимает данные"),
            Self::StreamNotReadable => formatter.write_str("поток не отдаёт данные"),
            Self::StreamsExhausted => formatter.write_str("лимит потоков исчерпан"),
            Self::StreamIdOverflow => formatter.write_str("переполнение номера потока"),
            Self::StreamReset(code) => write!(formatter, "поток сброшен, код {code}"),
            Self::FlowControl(reason) => write!(formatter, "нарушен flow control: {reason}"),
            Self::FinalSize(reason) => {
                write!(formatter, "некорректный final size потока: {reason}")
            }
            Self::BufferLimit => formatter.write_str("превышен лимит буфера потока"),
            Self::DatagramNotSupported => formatter.write_str("DATAGRAM не согласован"),
            Self::DatagramTooLarge => formatter.write_str("датаграмма превышает лимит"),
            Self::DatagramQueueFull => formatter.write_str("очередь датаграмм переполнена"),
        }
    }
}

impl std::error::Error for Error {}
