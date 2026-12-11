use crate::postgres::error::PgError;
use crate::postgres::message::{FieldDescription, PgRow, PgValue};

pub const OID_BOOL: i32 = 16;
pub const OID_BYTEA: i32 = 17;
pub const OID_INT8: i32 = 20;
pub const OID_INT2: i32 = 21;
pub const OID_INT4: i32 = 23;
pub const OID_TEXT: i32 = 25;
pub const OID_FLOAT4: i32 = 700;
pub const OID_FLOAT8: i32 = 701;
pub const OID_TIMESTAMP: i32 = 1114;
pub const OID_TIMESTAMP_TZ: i32 = 1184;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PgType {
    Bool,
    Bytea,
    Int2,
    Int4,
    Int8,
    Float4,
    Float8,
    Text,
    Timestamp,
    TimestampTz,
}

impl PgType {
    pub fn from_oid(oid: i32) -> Option<Self> {
        match oid {
            OID_BOOL => Some(Self::Bool),
            OID_BYTEA => Some(Self::Bytea),
            OID_INT2 => Some(Self::Int2),
            OID_INT4 => Some(Self::Int4),
            OID_INT8 => Some(Self::Int8),
            OID_FLOAT4 => Some(Self::Float4),
            OID_FLOAT8 => Some(Self::Float8),
            OID_TEXT => Some(Self::Text),
            OID_TIMESTAMP => Some(Self::Timestamp),
            OID_TIMESTAMP_TZ => Some(Self::TimestampTz),
            _ => None,
        }
    }

    pub fn oid(self) -> i32 {
        match self {
            Self::Bool => OID_BOOL,
            Self::Bytea => OID_BYTEA,
            Self::Int2 => OID_INT2,
            Self::Int4 => OID_INT4,
            Self::Int8 => OID_INT8,
            Self::Float4 => OID_FLOAT4,
            Self::Float8 => OID_FLOAT8,
            Self::Text => OID_TEXT,
            Self::Timestamp => OID_TIMESTAMP,
            Self::TimestampTz => OID_TIMESTAMP_TZ,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Bytea => "bytea",
            Self::Int2 => "int2",
            Self::Int4 => "int4",
            Self::Int8 => "int8",
            Self::Float4 => "float4",
            Self::Float8 => "float8",
            Self::Text => "text",
            Self::Timestamp => "timestamp",
            Self::TimestampTz => "timestamptz",
        }
    }
}

fn fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N], PgError> {
    bytes
        .try_into()
        .map_err(|_| PgError::Conversion("неверная длина бинарного значения"))
}

fn decode_bool(bytes: &[u8]) -> Result<bool, PgError> {
    match bytes {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(PgError::Conversion("неверное бинарное значение bool")),
    }
}

pub fn decode_i16(bytes: &[u8]) -> Result<i16, PgError> {
    Ok(i16::from_be_bytes(fixed(bytes)?))
}

pub fn decode_i32(bytes: &[u8]) -> Result<i32, PgError> {
    Ok(i32::from_be_bytes(fixed(bytes)?))
}

pub fn decode_i64(bytes: &[u8]) -> Result<i64, PgError> {
    Ok(i64::from_be_bytes(fixed(bytes)?))
}

pub fn decode_f32(bytes: &[u8]) -> Result<f32, PgError> {
    Ok(f32::from_be_bytes(fixed(bytes)?))
}

pub fn decode_f64(bytes: &[u8]) -> Result<f64, PgError> {
    Ok(f64::from_be_bytes(fixed(bytes)?))
}

pub fn decode_text(bytes: &[u8]) -> Result<&str, PgError> {
    std::str::from_utf8(bytes).map_err(|_| PgError::Conversion("значение не является UTF-8"))
}

pub fn decode_value(ty: PgType, bytes: &[u8]) -> Result<PgValue, PgError> {
    match ty {
        PgType::Bool => Ok(PgValue::Bool(decode_bool(bytes)?)),
        PgType::Bytea => Ok(PgValue::Bytes(bytes.to_vec())),
        PgType::Int2 => Ok(PgValue::Int(i64::from(decode_i16(bytes)?))),
        PgType::Int4 => Ok(PgValue::Int(i64::from(decode_i32(bytes)?))),
        PgType::Int8 => Ok(PgValue::Int(decode_i64(bytes)?)),
        PgType::Float4 => Ok(PgValue::Float(f64::from(decode_f32(bytes)?))),
        PgType::Float8 => Ok(PgValue::Float(decode_f64(bytes)?)),
        PgType::Text => Ok(PgValue::Text(decode_text(bytes)?.to_owned())),
        PgType::Timestamp | PgType::TimestampTz => {
            Err(PgError::Unsupported("бинарный timestamp в PgValue"))
        }
    }
}

impl FieldDescription {
    pub fn pg_type(&self) -> Option<PgType> {
        PgType::from_oid(self.type_oid)
    }
}

impl PgRow {
    pub fn get_binary(&self, index: usize, ty: PgType) -> Result<Option<PgValue>, PgError> {
        match self.raw(index) {
            None => Ok(None),
            Some(bytes) => decode_value(ty, bytes).map(Some),
        }
    }

    pub fn get_binary_i16(&self, index: usize) -> Result<Option<i16>, PgError> {
        self.raw(index).map(decode_i16).transpose()
    }

    pub fn get_binary_i32(&self, index: usize) -> Result<Option<i32>, PgError> {
        self.raw(index).map(decode_i32).transpose()
    }

    pub fn get_binary_i64(&self, index: usize) -> Result<Option<i64>, PgError> {
        self.raw(index).map(decode_i64).transpose()
    }

    pub fn get_binary_f32(&self, index: usize) -> Result<Option<f32>, PgError> {
        self.raw(index).map(decode_f32).transpose()
    }

    pub fn get_binary_f64(&self, index: usize) -> Result<Option<f64>, PgError> {
        self.raw(index).map(decode_f64).transpose()
    }

    pub fn get_binary_bool(&self, index: usize) -> Result<Option<bool>, PgError> {
        self.raw(index).map(decode_bool).transpose()
    }

    pub fn get_binary_text(&self, index: usize) -> Result<Option<&str>, PgError> {
        self.raw(index).map(decode_text).transpose()
    }

    pub fn get_binary_bytes(&self, index: usize) -> Result<Option<&[u8]>, PgError> {
        Ok(self.raw(index))
    }

    /// Микросекунды от начала эпохи PostgreSQL (2000-01-01 UTC).
    pub fn get_binary_timestamp(&self, index: usize) -> Result<Option<i64>, PgError> {
        self.raw(index).map(decode_i64).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_integers_big_endian() {
        assert_eq!(decode_i16(&[0xff, 0xfe]).unwrap(), -2);
        assert_eq!(decode_i32(&[0x00, 0x00, 0x01, 0x00]).unwrap(), 256);
        assert_eq!(
            decode_i64(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00]).unwrap(),
            256
        );
        assert_eq!(PgType::Int2.oid(), 21);
        assert_eq!(PgType::from_oid(23), Some(PgType::Int4));
        assert_eq!(PgType::from_oid(999), None);
    }

    #[test]
    fn decodes_floats_and_bool() {
        assert_eq!(decode_f32(&1.5f32.to_be_bytes()).unwrap(), 1.5);
        assert_eq!(decode_f64(&(-2.25f64).to_be_bytes()).unwrap(), -2.25);
        assert!(decode_bool(&[1]).unwrap());
        assert!(!decode_bool(&[0]).unwrap());
        assert!(decode_bool(&[2]).is_err());
    }

    #[test]
    fn decodes_text_and_bytea() {
        assert_eq!(decode_text("привет".as_bytes()).unwrap(), "привет");
        assert!(decode_text(&[0xff]).is_err());
        assert_eq!(
            decode_value(PgType::Bytea, &[0x00, 0xff]).unwrap(),
            PgValue::Bytes(vec![0x00, 0xff])
        );
        assert_eq!(
            decode_value(PgType::Text, b"x").unwrap(),
            PgValue::Text("x".to_owned())
        );
    }

    #[test]
    fn rejects_wrong_length_and_null() {
        assert!(decode_i32(&[0x00]).is_err());
        assert!(decode_i64(&[]).is_err());

        let null_row = PgRow::new(vec![None]);
        assert_eq!(null_row.get_binary_i32(0).unwrap(), None);
        assert_eq!(null_row.get_binary(0, PgType::Int4).unwrap(), None);

        let wrong = PgRow::new(vec![Some(vec![0x01])]);
        assert!(wrong.get_binary_i32(0).is_err());
        assert!(wrong.get_binary(0, PgType::Timestamp).is_err());

        let description = FieldDescription {
            type_oid: OID_BOOL,
            ..FieldDescription::default()
        };
        assert_eq!(description.pg_type(), Some(PgType::Bool));
    }

    #[test]
    fn decodes_row_values() {
        let row = PgRow::new(vec![
            Some(7i32.to_be_bytes().to_vec()),
            Some(1.5f32.to_be_bytes().to_vec()),
            Some(vec![1]),
            Some(b"hi".to_vec()),
            Some(vec![0xaa, 0xbb]),
        ]);
        assert_eq!(row.get_binary_i32(0).unwrap(), Some(7));
        assert_eq!(row.get_binary_f32(1).unwrap(), Some(1.5));
        assert_eq!(row.get_binary_bool(2).unwrap(), Some(true));
        assert_eq!(row.get_binary_text(3).unwrap(), Some("hi"));
        assert_eq!(row.get_binary_bytes(4).unwrap(), Some(&[0xaa, 0xbb][..]));
        assert_eq!(
            row.get_binary(0, PgType::Int4).unwrap(),
            Some(PgValue::Int(7))
        );
    }
}
