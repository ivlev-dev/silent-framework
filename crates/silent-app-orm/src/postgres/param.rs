use crate::postgres::binary::{
    OID_BOOL, OID_BYTEA, OID_FLOAT4, OID_FLOAT8, OID_INT2, OID_INT4, OID_INT8, OID_TEXT,
};
use crate::postgres::message::PgValue;

pub const FORMAT_TEXT: i16 = 0;
pub const FORMAT_BINARY: i16 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgParam {
    oid: u32,
    format: i16,
    value: Option<Vec<u8>>,
}

impl PgParam {
    pub fn null(oid: u32) -> Self {
        Self {
            oid,
            format: FORMAT_TEXT,
            value: None,
        }
    }

    pub fn text(value: impl Into<String>) -> Self {
        Self::text_typed(value, OID_TEXT as u32)
    }

    pub fn text_typed(value: impl Into<String>, oid: u32) -> Self {
        Self {
            oid,
            format: FORMAT_TEXT,
            value: Some(value.into().into_bytes()),
        }
    }

    pub fn binary(oid: u32, value: impl Into<Vec<u8>>) -> Self {
        Self {
            oid,
            format: FORMAT_BINARY,
            value: Some(value.into()),
        }
    }

    pub fn i16(value: i16) -> Self {
        Self::binary(OID_INT2 as u32, value.to_be_bytes())
    }

    pub fn i32(value: i32) -> Self {
        Self::binary(OID_INT4 as u32, value.to_be_bytes())
    }

    pub fn i64(value: i64) -> Self {
        Self::binary(OID_INT8 as u32, value.to_be_bytes())
    }

    pub fn f32(value: f32) -> Self {
        Self::binary(OID_FLOAT4 as u32, value.to_be_bytes())
    }

    pub fn f64(value: f64) -> Self {
        Self::binary(OID_FLOAT8 as u32, value.to_be_bytes())
    }

    pub fn bool(value: bool) -> Self {
        Self::binary(OID_BOOL as u32, [u8::from(value)])
    }

    pub fn bytea(value: impl Into<Vec<u8>>) -> Self {
        Self::binary(OID_BYTEA as u32, value)
    }

    pub fn with_oid(mut self, oid: u32) -> Self {
        self.oid = oid;
        self
    }

    pub fn oid(&self) -> u32 {
        self.oid
    }

    pub fn format(&self) -> i16 {
        self.format
    }

    pub fn value(&self) -> Option<&[u8]> {
        self.value.as_deref()
    }

    pub fn is_null(&self) -> bool {
        self.value.is_none()
    }
}

impl From<PgValue> for PgParam {
    fn from(value: PgValue) -> Self {
        match value {
            PgValue::Null => Self::null(0),
            PgValue::Bool(value) => Self::bool(value),
            PgValue::Int(value) => Self::i64(value),
            PgValue::Float(value) => Self::f64(value),
            PgValue::Text(value) => Self::text_typed(value, 0),
            PgValue::Bytes(value) => Self::bytea(value),
        }
    }
}

impl From<&PgValue> for PgParam {
    fn from(value: &PgValue) -> Self {
        value.clone().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructors_set_oid_format_and_payload() {
        let value = PgParam::i32(7);
        assert_eq!(value.oid(), 23);
        assert_eq!(value.format(), FORMAT_BINARY);
        assert_eq!(value.value(), Some(&7i32.to_be_bytes()[..]));

        assert_eq!(PgParam::i16(-2).value(), Some(&(-2i16).to_be_bytes()[..]));
        assert_eq!(PgParam::i64(-3).value(), Some(&(-3i64).to_be_bytes()[..]));
        assert_eq!(PgParam::f32(1.5).oid(), 700);
        assert_eq!(PgParam::f64(-2.5).oid(), 701);
        assert_eq!(PgParam::bool(true).value(), Some(&[1u8][..]));
        assert_eq!(PgParam::bool(false).value(), Some(&[0u8][..]));
        assert_eq!(
            PgParam::bytea([0xde, 0xad]).value(),
            Some(&[0xde, 0xad][..])
        );
    }

    #[test]
    fn text_and_null_keep_oid() {
        let text = PgParam::text("привет");
        assert_eq!(text.oid(), 25);
        assert_eq!(text.format(), FORMAT_TEXT);
        assert_eq!(text.value(), Some("привет".as_bytes()));

        let null = PgParam::null(23);
        assert_eq!(null.oid(), 23);
        assert!(null.is_null());
        assert_eq!(null.value(), None);

        let custom = PgParam::text("x").with_oid(0);
        assert_eq!(custom.oid(), 0);
        assert_eq!(custom.format(), FORMAT_TEXT);
    }

    #[test]
    fn converts_pg_values() {
        assert_eq!(PgParam::from(PgValue::Null), PgParam::null(0));
        assert_eq!(PgParam::from(PgValue::Bool(true)), PgParam::bool(true));
        assert_eq!(PgParam::from(PgValue::Int(7)), PgParam::i64(7));
        assert_eq!(PgParam::from(PgValue::Float(1.5)), PgParam::f64(1.5));
        assert_eq!(
            PgParam::from(PgValue::Text("x".to_owned())),
            PgParam::text_typed("x", 0)
        );
        assert_eq!(
            PgParam::from(PgValue::Bytes(vec![1, 2])),
            PgParam::bytea(vec![1, 2])
        );
    }
}
