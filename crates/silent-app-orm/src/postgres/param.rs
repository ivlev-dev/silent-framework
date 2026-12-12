use crate::postgres::binary::{
    encode_array, encode_array_1d, OID_BOOL, OID_BOOL_ARRAY, OID_BYTEA, OID_FLOAT4, OID_FLOAT8,
    OID_FLOAT8_ARRAY, OID_INT2, OID_INT4, OID_INT4_ARRAY, OID_INT8, OID_INT8_ARRAY, OID_JSON,
    OID_JSONB, OID_TEXT, OID_TEXT_ARRAY,
};
use crate::postgres::error::PgError;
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

    /// Одномерный массив `int4[]`. Пустой срез кодируется как массив с нулём
    /// измерений, как это делает PostgreSQL.
    pub fn int4_array(values: &[Option<i32>]) -> Self {
        let elements = values
            .iter()
            .map(|value| value.map(|item| item.to_be_bytes().to_vec()))
            .collect::<Vec<_>>();
        Self::array_1d(OID_INT4_ARRAY, OID_INT4, &elements)
    }

    pub fn int8_array(values: &[Option<i64>]) -> Self {
        let elements = values
            .iter()
            .map(|value| value.map(|item| item.to_be_bytes().to_vec()))
            .collect::<Vec<_>>();
        Self::array_1d(OID_INT8_ARRAY, OID_INT8, &elements)
    }

    pub fn text_array(values: &[Option<&str>]) -> Self {
        let elements = values
            .iter()
            .map(|value| value.map(|item| item.as_bytes().to_vec()))
            .collect::<Vec<_>>();
        Self::array_1d(OID_TEXT_ARRAY, OID_TEXT, &elements)
    }

    pub fn float8_array(values: &[Option<f64>]) -> Self {
        let elements = values
            .iter()
            .map(|value| value.map(|item| item.to_be_bytes().to_vec()))
            .collect::<Vec<_>>();
        Self::array_1d(OID_FLOAT8_ARRAY, OID_FLOAT8, &elements)
    }

    pub fn bool_array(values: &[Option<bool>]) -> Self {
        let elements = values
            .iter()
            .map(|value| value.map(|item| vec![u8::from(item)]))
            .collect::<Vec<_>>();
        Self::array_1d(OID_BOOL_ARRAY, OID_BOOL, &elements)
    }

    /// Кодирует `json` как UTF-8 без служебного байта версии.
    pub fn json(value: &serde_json::Value) -> Self {
        Self::binary(OID_JSON as u32, value.to_string().into_bytes())
    }

    /// Кодирует `jsonb` как байт версии `1` и UTF-8 JSON.
    pub fn jsonb(value: &serde_json::Value) -> Self {
        let mut bytes = Vec::with_capacity(1 + value.to_string().len());
        bytes.push(1);
        bytes.extend_from_slice(value.to_string().as_bytes());
        Self::binary(OID_JSONB as u32, bytes)
    }

    /// Многомерный массив из уже закодированных элементов. `dimensions`
    /// задают длину каждого измерения (нижняя граница всегда 1), элементы
    /// идут в порядке построчного обхода. Пустой `dimensions` кодирует пустой
    /// массив; произведение размерностей обязано совпадать с числом элементов.
    pub fn array_nd(
        array_oid: u32,
        element_oid: i32,
        dimensions: &[i32],
        elements: &[Option<Vec<u8>>],
    ) -> Result<Self, PgError> {
        let value = encode_array(element_oid, dimensions, elements)?;
        Ok(Self::binary(array_oid, value))
    }

    fn array_1d(array_oid: i32, element_oid: i32, elements: &[Option<Vec<u8>>]) -> Self {
        match encode_array_1d(element_oid, elements) {
            Ok(value) => Self::binary(array_oid as u32, value),
            Err(_) => Self::null(array_oid as u32),
        }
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

    fn push_i32(buffer: &mut Vec<u8>, value: i32) {
        buffer.extend_from_slice(&value.to_be_bytes());
    }

    fn array_expected(element_oid: i32, dimensions: &[i32], elements: &[Option<&[u8]>]) -> Vec<u8> {
        let mut expected = Vec::new();
        push_i32(&mut expected, i32::try_from(dimensions.len()).unwrap());
        let has_nulls = i32::from(elements.iter().any(Option::is_none));
        push_i32(&mut expected, has_nulls);
        push_i32(&mut expected, element_oid);
        for dimension in dimensions {
            push_i32(&mut expected, *dimension);
            push_i32(&mut expected, 1);
        }
        for element in elements {
            match element {
                Some(value) => {
                    push_i32(&mut expected, i32::try_from(value.len()).unwrap());
                    expected.extend_from_slice(value);
                }
                None => push_i32(&mut expected, -1),
            }
        }
        expected
    }

    #[test]
    fn integer_arrays_encode_exact_binary_format() {
        let ints = PgParam::int4_array(&[Some(1), None, Some(-7)]);
        assert_eq!(ints.oid(), 1007);
        assert_eq!(ints.format(), FORMAT_BINARY);
        assert_eq!(
            ints.value(),
            Some(
                &array_expected(
                    23,
                    &[3],
                    &[
                        Some(&1i32.to_be_bytes()),
                        None,
                        Some(&(-7i32).to_be_bytes())
                    ],
                )[..]
            )
        );

        let longs = PgParam::int8_array(&[Some(5), Some(-5)]);
        assert_eq!(longs.oid(), 1016);
        assert_eq!(
            longs.value(),
            Some(
                &array_expected(
                    20,
                    &[2],
                    &[Some(&5i64.to_be_bytes()), Some(&(-5i64).to_be_bytes())],
                )[..]
            )
        );
    }

    #[test]
    fn text_float_and_bool_arrays_encode_exact_binary_format() {
        let texts = PgParam::text_array(&[Some("привет"), None, Some("")]);
        assert_eq!(texts.oid(), 1009);
        assert_eq!(
            texts.value(),
            Some(&array_expected(25, &[3], &[Some("привет".as_bytes()), None, Some(b"")],)[..])
        );

        let floats = PgParam::float8_array(&[Some(1.5), Some(-2.25)]);
        assert_eq!(floats.oid(), 1022);
        assert_eq!(
            floats.value(),
            Some(
                &array_expected(
                    701,
                    &[2],
                    &[Some(&1.5f64.to_be_bytes()), Some(&(-2.25f64).to_be_bytes())],
                )[..]
            )
        );

        let bools = PgParam::bool_array(&[Some(true), Some(false)]);
        assert_eq!(bools.oid(), 1000);
        assert_eq!(
            bools.value(),
            Some(&array_expected(16, &[2], &[Some(&[1]), Some(&[0])])[..])
        );
    }

    #[test]
    fn empty_array_has_zero_dimensions() {
        let empty_int = PgParam::int4_array(&[]);
        assert_eq!(
            empty_int.value(),
            Some(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 23][..])
        );
        assert_eq!(empty_int.value().map(<[u8]>::len), Some(12));

        let empty_text = PgParam::text_array(&[]);
        assert_eq!(empty_text.oid(), 1009);
        assert_eq!(empty_text.value().map(<[u8]>::len), Some(12));
        assert_eq!(
            PgParam::bool_array(&[]).value(),
            Some(&array_expected(16, &[], &[])[..])
        );
    }

    #[test]
    fn json_and_jsonb_params_use_expected_layout() {
        let document = serde_json::json!({"a": 1, "b": [true, null]});
        let json = PgParam::json(&document);
        assert_eq!(json.oid(), 114);
        assert_eq!(json.format(), FORMAT_BINARY);
        assert_eq!(
            json.value(),
            Some(document.to_string().as_bytes()),
            "json кодируется как UTF-8 без заголовка"
        );

        let jsonb = PgParam::jsonb(&document);
        assert_eq!(jsonb.oid(), 3802);
        let mut expected = vec![1u8];
        expected.extend_from_slice(document.to_string().as_bytes());
        assert_eq!(jsonb.value(), Some(&expected[..]));
    }

    #[test]
    fn multidimensional_array_and_shape_errors() {
        let value = PgParam::array_nd(
            1007,
            23,
            &[2, 2],
            &[
                Some(1i32.to_be_bytes().to_vec()),
                Some(2i32.to_be_bytes().to_vec()),
                Some(3i32.to_be_bytes().to_vec()),
                Some(4i32.to_be_bytes().to_vec()),
            ],
        )
        .unwrap();
        assert_eq!(value.oid(), 1007);
        assert_eq!(
            value.value(),
            Some(
                &array_expected(
                    23,
                    &[2, 2],
                    &[
                        Some(&1i32.to_be_bytes()),
                        Some(&2i32.to_be_bytes()),
                        Some(&3i32.to_be_bytes()),
                        Some(&4i32.to_be_bytes()),
                    ],
                )[..]
            )
        );

        assert!(matches!(
            PgParam::array_nd(1007, 23, &[2, 2], &[Some(1i32.to_be_bytes().to_vec())],),
            Err(PgError::Conversion(_))
        ));
        assert!(matches!(
            PgParam::array_nd(1007, 23, &[-1], &[],),
            Err(PgError::Conversion(_))
        ));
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
