use crate::postgres::codec::Reader;
use crate::postgres::error::PgError;
use crate::postgres::message::{FieldDescription, PgRow, PgValue};

pub const OID_BOOL: i32 = 16;
pub const OID_BYTEA: i32 = 17;
pub const OID_INT8: i32 = 20;
pub const OID_INT2: i32 = 21;
pub const OID_INT4: i32 = 23;
pub const OID_TEXT: i32 = 25;
pub const OID_JSON: i32 = 114;
pub const OID_FLOAT4: i32 = 700;
pub const OID_FLOAT8: i32 = 701;
pub const OID_BOOL_ARRAY: i32 = 1000;
pub const OID_INT4_ARRAY: i32 = 1007;
pub const OID_TEXT_ARRAY: i32 = 1009;
pub const OID_INT8_ARRAY: i32 = 1016;
pub const OID_FLOAT8_ARRAY: i32 = 1022;
pub const OID_TIMESTAMP: i32 = 1114;
pub const OID_TIMESTAMP_TZ: i32 = 1184;
pub const OID_JSONB: i32 = 3802;

pub const MAX_ARRAY_DIMENSIONS: usize = 6;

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
    BoolArray,
    Int4Array,
    Int8Array,
    Float8Array,
    TextArray,
    Json,
    Jsonb,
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
            OID_BOOL_ARRAY => Some(Self::BoolArray),
            OID_INT4_ARRAY => Some(Self::Int4Array),
            OID_INT8_ARRAY => Some(Self::Int8Array),
            OID_FLOAT8_ARRAY => Some(Self::Float8Array),
            OID_TEXT_ARRAY => Some(Self::TextArray),
            OID_JSON => Some(Self::Json),
            OID_JSONB => Some(Self::Jsonb),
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
            Self::BoolArray => OID_BOOL_ARRAY,
            Self::Int4Array => OID_INT4_ARRAY,
            Self::Int8Array => OID_INT8_ARRAY,
            Self::Float8Array => OID_FLOAT8_ARRAY,
            Self::TextArray => OID_TEXT_ARRAY,
            Self::Json => OID_JSON,
            Self::Jsonb => OID_JSONB,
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
            Self::BoolArray => "bool[]",
            Self::Int4Array => "int4[]",
            Self::Int8Array => "int8[]",
            Self::Float8Array => "float8[]",
            Self::TextArray => "text[]",
            Self::Json => "json",
            Self::Jsonb => "jsonb",
        }
    }

    pub fn is_array(self) -> bool {
        matches!(
            self,
            Self::BoolArray
                | Self::Int4Array
                | Self::Int8Array
                | Self::Float8Array
                | Self::TextArray
        )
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
        PgType::Json => Ok(PgValue::Text(decode_text(bytes)?.to_owned())),
        PgType::Jsonb => Ok(PgValue::Text(decode_jsonb_text(bytes)?.to_owned())),
        PgType::Timestamp | PgType::TimestampTz => {
            Err(PgError::Unsupported("бинарный timestamp в PgValue"))
        }
        PgType::BoolArray
        | PgType::Int4Array
        | PgType::Int8Array
        | PgType::Float8Array
        | PgType::TextArray => Err(PgError::Unsupported("бинарный массив в PgValue")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PgArrayHeader {
    pub element_oid: i32,
    pub dimensions: Vec<i32>,
    pub lower_bounds: Vec<i32>,
    pub has_nulls: bool,
}

impl PgArrayHeader {
    pub fn element_count(&self) -> Result<usize, PgError> {
        if self.dimensions.is_empty() {
            return Ok(0);
        }
        let mut count = 1usize;
        for dimension in &self.dimensions {
            let dimension = usize::try_from(*dimension)
                .map_err(|_| PgError::Conversion("отрицательная размерность массива"))?;
            count = count
                .checked_mul(dimension)
                .ok_or(PgError::Conversion("переполнение размера массива"))?;
        }
        Ok(count)
    }

    pub fn shape(&self) -> Vec<(i32, i32)> {
        self.dimensions
            .iter()
            .zip(self.lower_bounds.iter())
            .map(|(length, lower)| (*length, *lower))
            .collect()
    }
}

fn parse_array_header(bytes: &[u8]) -> Result<(PgArrayHeader, Reader<'_>), PgError> {
    let mut reader = Reader::new(bytes);
    let ndim = reader.i32()?;
    if ndim < 0 {
        return Err(PgError::Conversion("отрицательное число измерений массива"));
    }
    let ndim = usize::try_from(ndim)
        .map_err(|_| PgError::Conversion("неверное число измерений массива"))?;
    if ndim > MAX_ARRAY_DIMENSIONS {
        return Err(PgError::Conversion("слишком много измерений массива"));
    }
    let flags = reader.i32()?;
    let element_oid = reader.i32()?;
    let mut dimensions = Vec::with_capacity(ndim);
    let mut lower_bounds = Vec::with_capacity(ndim);
    for _ in 0..ndim {
        let length = reader.i32()?;
        if length < 0 {
            return Err(PgError::Conversion("отрицательная длина измерения массива"));
        }
        dimensions.push(length);
        lower_bounds.push(reader.i32()?);
    }
    Ok((
        PgArrayHeader {
            element_oid,
            dimensions,
            lower_bounds,
            has_nulls: flags & 1 != 0,
        },
        reader,
    ))
}

pub fn decode_array_header(bytes: &[u8]) -> Result<PgArrayHeader, PgError> {
    parse_array_header(bytes).map(|(header, _)| header)
}

pub fn encode_array(
    element_oid: i32,
    dimensions: &[i32],
    elements: &[Option<Vec<u8>>],
) -> Result<Vec<u8>, PgError> {
    if dimensions.len() > MAX_ARRAY_DIMENSIONS {
        return Err(PgError::Unsupported(
            "массив с более чем шестью измерениями",
        ));
    }
    let expected = if dimensions.is_empty() {
        0
    } else {
        let mut product = 1usize;
        for dimension in dimensions {
            let dimension = usize::try_from(*dimension)
                .map_err(|_| PgError::Conversion("отрицательная размерность массива"))?;
            product = product
                .checked_mul(dimension)
                .ok_or(PgError::Conversion("переполнение размера массива"))?;
        }
        product
    };
    if expected != elements.len() {
        return Err(PgError::Conversion(
            "число элементов не соответствует размерностям массива",
        ));
    }
    let mut capacity = 12usize + dimensions.len() * 8;
    for element in elements {
        capacity = capacity.saturating_add(4 + element.as_ref().map_or(0, Vec::len));
    }
    let mut body = Vec::with_capacity(capacity);
    let dimension_count = i32::try_from(dimensions.len())
        .map_err(|_| PgError::Config("слишком много измерений массива"))?;
    body.extend_from_slice(&dimension_count.to_be_bytes());
    let flags = i32::from(elements.iter().any(Option::is_none));
    body.extend_from_slice(&flags.to_be_bytes());
    body.extend_from_slice(&element_oid.to_be_bytes());
    for dimension in dimensions {
        body.extend_from_slice(&dimension.to_be_bytes());
        body.extend_from_slice(&1i32.to_be_bytes());
    }
    for element in elements {
        match element {
            Some(value) => {
                let length = i32::try_from(value.len())
                    .map_err(|_| PgError::Config("элемент массива превышает лимит протокола"))?;
                body.extend_from_slice(&length.to_be_bytes());
                body.extend_from_slice(value);
            }
            None => body.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    Ok(body)
}

pub fn encode_array_1d(element_oid: i32, elements: &[Option<Vec<u8>>]) -> Result<Vec<u8>, PgError> {
    if elements.is_empty() {
        return encode_array(element_oid, &[], elements);
    }
    let length = i32::try_from(elements.len())
        .map_err(|_| PgError::Config("массив превышает лимит протокола"))?;
    encode_array(element_oid, &[length], elements)
}

fn check_array_element_oid(header: &PgArrayHeader, expected: i32) -> Result<(), PgError> {
    if header.element_oid == expected || header.element_oid == 0 {
        Ok(())
    } else {
        Err(PgError::Conversion("неверный OID элемента массива"))
    }
}

fn array_element_count(header: &PgArrayHeader, bytes: &[u8]) -> Result<usize, PgError> {
    let count = header.element_count()?;
    let minimum = 4usize;
    if count.saturating_mul(minimum) > bytes.len() {
        return Err(PgError::Conversion(
            "недостаточно данных для элементов массива",
        ));
    }
    Ok(count)
}

fn next_array_element<'a>(reader: &mut Reader<'a>) -> Result<Option<&'a [u8]>, PgError> {
    let length = reader.i32()?;
    if length < 0 {
        return Ok(None);
    }
    let length = usize::try_from(length)
        .map_err(|_| PgError::Conversion("отрицательная длина элемента массива"))?;
    reader.take(length).map(Some)
}

fn finish_array(reader: &mut Reader<'_>) -> Result<(), PgError> {
    if reader.rest().is_empty() {
        Ok(())
    } else {
        Err(PgError::Conversion("лишние данные после элементов массива"))
    }
}

fn decode_array<T, F>(
    bytes: &[u8],
    expected_oid: i32,
    mut decode: F,
) -> Result<Vec<Option<T>>, PgError>
where
    F: FnMut(&[u8]) -> Result<T, PgError>,
{
    let (header, mut reader) = parse_array_header(bytes)?;
    check_array_element_oid(&header, expected_oid)?;
    let count = array_element_count(&header, bytes)?;
    let mut values = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        match next_array_element(&mut reader)? {
            Some(element) => values.push(Some(decode(element)?)),
            None => values.push(None),
        }
    }
    finish_array(&mut reader)?;
    Ok(values)
}

pub fn decode_array_i32(bytes: &[u8]) -> Result<Vec<Option<i32>>, PgError> {
    decode_array(bytes, OID_INT4, decode_i32)
}

pub fn decode_array_i64(bytes: &[u8]) -> Result<Vec<Option<i64>>, PgError> {
    decode_array(bytes, OID_INT8, decode_i64)
}

pub fn decode_array_f64(bytes: &[u8]) -> Result<Vec<Option<f64>>, PgError> {
    decode_array(bytes, OID_FLOAT8, decode_f64)
}

pub fn decode_array_bool(bytes: &[u8]) -> Result<Vec<Option<bool>>, PgError> {
    decode_array(bytes, OID_BOOL, decode_bool)
}

pub fn decode_array_text(bytes: &[u8]) -> Result<Vec<Option<&str>>, PgError> {
    let (header, mut reader) = parse_array_header(bytes)?;
    check_array_element_oid(&header, OID_TEXT)?;
    let count = array_element_count(&header, bytes)?;
    let mut values = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        match next_array_element(&mut reader)? {
            Some(element) => values.push(Some(decode_text(element)?)),
            None => values.push(None),
        }
    }
    finish_array(&mut reader)?;
    Ok(values)
}

fn decode_json(bytes: &[u8]) -> Result<serde_json::Value, PgError> {
    serde_json::from_slice(bytes).map_err(|_| PgError::Conversion("значение не является JSON"))
}

fn decode_jsonb(bytes: &[u8]) -> Result<serde_json::Value, PgError> {
    match bytes.split_first() {
        Some((1, rest)) => decode_json(rest),
        Some(_) => Err(PgError::Conversion("неизвестная версия jsonb")),
        None => Err(PgError::Conversion("пустое значение jsonb")),
    }
}

fn decode_jsonb_text(bytes: &[u8]) -> Result<&str, PgError> {
    match bytes.split_first() {
        Some((1, rest)) => {
            std::str::from_utf8(rest).map_err(|_| PgError::Conversion("значение не является UTF-8"))
        }
        Some(_) => Err(PgError::Conversion("неизвестная версия jsonb")),
        None => Err(PgError::Conversion("пустое значение jsonb")),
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

    pub fn get_binary_array_i32(&self, index: usize) -> Result<Option<Vec<Option<i32>>>, PgError> {
        self.raw(index).map(decode_array_i32).transpose()
    }

    pub fn get_binary_array_i64(&self, index: usize) -> Result<Option<Vec<Option<i64>>>, PgError> {
        self.raw(index).map(decode_array_i64).transpose()
    }

    pub fn get_binary_array_f64(&self, index: usize) -> Result<Option<Vec<Option<f64>>>, PgError> {
        self.raw(index).map(decode_array_f64).transpose()
    }

    pub fn get_binary_array_bool(
        &self,
        index: usize,
    ) -> Result<Option<Vec<Option<bool>>>, PgError> {
        self.raw(index).map(decode_array_bool).transpose()
    }

    pub fn get_binary_array_text(
        &self,
        index: usize,
    ) -> Result<Option<Vec<Option<&str>>>, PgError> {
        self.raw(index).map(decode_array_text).transpose()
    }

    pub fn get_json(&self, index: usize) -> Result<Option<serde_json::Value>, PgError> {
        self.raw(index).map(decode_json).transpose()
    }

    pub fn get_jsonb(&self, index: usize) -> Result<Option<serde_json::Value>, PgError> {
        self.raw(index).map(decode_jsonb).transpose()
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

    fn array_body(element_oid: i32, dims: &[(i32, i32)], elements: &[Option<&[u8]>]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(dims.len() as i32).to_be_bytes());
        body.extend_from_slice(&1i32.to_be_bytes());
        body.extend_from_slice(&element_oid.to_be_bytes());
        for (length, lower) in dims {
            body.extend_from_slice(&length.to_be_bytes());
            body.extend_from_slice(&lower.to_be_bytes());
        }
        for element in elements {
            match element {
                Some(value) => {
                    body.extend_from_slice(&(value.len() as i32).to_be_bytes());
                    body.extend_from_slice(value);
                }
                None => body.extend_from_slice(&(-1i32).to_be_bytes()),
            }
        }
        body
    }

    #[test]
    fn decodes_typed_arrays_with_nulls() {
        let ints = array_body(
            OID_INT4,
            &[(3, 1)],
            &[
                Some(&1i32.to_be_bytes()),
                None,
                Some(&(-7i32).to_be_bytes()),
            ],
        );
        assert_eq!(
            decode_array_i32(&ints).unwrap(),
            vec![Some(1), None, Some(-7)]
        );

        let longs = array_body(
            OID_INT8,
            &[(2, 1)],
            &[Some(&5i64.to_be_bytes()), Some(&(-5i64).to_be_bytes())],
        );
        assert_eq!(decode_array_i64(&longs).unwrap(), vec![Some(5), Some(-5)]);

        let floats = array_body(
            OID_FLOAT8,
            &[(2, 1)],
            &[Some(&1.5f64.to_be_bytes()), Some(&(-2.25f64).to_be_bytes())],
        );
        assert_eq!(
            decode_array_f64(&floats).unwrap(),
            vec![Some(1.5), Some(-2.25)]
        );

        let bools = array_body(OID_BOOL, &[(3, 1)], &[Some(&[1]), Some(&[0]), None]);
        assert_eq!(
            decode_array_bool(&bools).unwrap(),
            vec![Some(true), Some(false), None]
        );

        let texts = array_body(OID_TEXT, &[(2, 1)], &[Some("привет".as_bytes()), None]);
        assert_eq!(
            decode_array_text(&texts).unwrap(),
            vec![Some("привет"), None]
        );
    }

    #[test]
    fn decodes_empty_and_multidimensional_arrays() {
        let empty = array_body(OID_INT4, &[], &[]);
        assert_eq!(decode_array_i32(&empty).unwrap(), Vec::<Option<i32>>::new());
        assert_eq!(
            decode_array_header(&empty)
                .unwrap()
                .element_count()
                .unwrap(),
            0
        );

        let nested = array_body(
            OID_INT4,
            &[(2, 1), (2, 1)],
            &[
                Some(&1i32.to_be_bytes()),
                Some(&2i32.to_be_bytes()),
                Some(&3i32.to_be_bytes()),
                Some(&4i32.to_be_bytes()),
            ],
        );
        assert_eq!(
            decode_array_i32(&nested).unwrap(),
            vec![Some(1), Some(2), Some(3), Some(4)]
        );
        let header = decode_array_header(&nested).unwrap();
        assert_eq!(header.shape(), vec![(2, 1), (2, 1)]);
    }

    #[test]
    fn rejects_broken_arrays() {
        let wrong_oid = array_body(OID_INT8, &[(1, 1)], &[Some(&1i32.to_be_bytes())]);
        assert!(decode_array_i32(&wrong_oid).is_err());

        let truncated = array_body(OID_INT4, &[(2, 1)], &[Some(&1i32.to_be_bytes())]);
        assert!(decode_array_i32(&truncated).is_err());

        let mut extra = array_body(OID_INT4, &[(1, 1)], &[Some(&1i32.to_be_bytes())]);
        extra.push(0x7f);
        assert!(decode_array_i32(&extra).is_err());

        let mut negative = Vec::new();
        negative.extend_from_slice(&1i32.to_be_bytes());
        negative.extend_from_slice(&0i32.to_be_bytes());
        negative.extend_from_slice(&OID_INT4.to_be_bytes());
        negative.extend_from_slice(&(-3i32).to_be_bytes());
        negative.extend_from_slice(&1i32.to_be_bytes());
        assert!(decode_array_i32(&negative).is_err());

        let mut too_many_dims = Vec::new();
        too_many_dims.extend_from_slice(&(MAX_ARRAY_DIMENSIONS as i32 + 1).to_be_bytes());
        too_many_dims.extend_from_slice(&0i32.to_be_bytes());
        too_many_dims.extend_from_slice(&OID_INT4.to_be_bytes());
        assert!(decode_array_i32(&too_many_dims).is_err());

        let mut overflow = Vec::new();
        overflow.extend_from_slice(&2i32.to_be_bytes());
        overflow.extend_from_slice(&0i32.to_be_bytes());
        overflow.extend_from_slice(&OID_INT4.to_be_bytes());
        overflow.extend_from_slice(&i32::MAX.to_be_bytes());
        overflow.extend_from_slice(&1i32.to_be_bytes());
        overflow.extend_from_slice(&i32::MAX.to_be_bytes());
        overflow.extend_from_slice(&1i32.to_be_bytes());
        assert!(decode_array_i32(&overflow).is_err());

        assert!(decode_array_i32(&[0]).is_err());
    }

    #[test]
    fn encodes_arrays_and_rejects_bad_shape() {
        let encoded =
            encode_array_1d(OID_INT4, &[Some(1i32.to_be_bytes().to_vec()), None]).unwrap();
        assert_eq!(decode_array_i32(&encoded).unwrap(), vec![Some(1), None]);

        let empty = encode_array_1d(OID_INT4, &[]).unwrap();
        assert_eq!(decode_array_i32(&empty).unwrap(), Vec::<Option<i32>>::new());

        let nested = encode_array(
            OID_INT4,
            &[2, 2],
            &[
                Some(1i32.to_be_bytes().to_vec()),
                Some(2i32.to_be_bytes().to_vec()),
                Some(3i32.to_be_bytes().to_vec()),
                Some(4i32.to_be_bytes().to_vec()),
            ],
        )
        .unwrap();
        assert_eq!(
            decode_array_header(&nested).unwrap().shape(),
            vec![(2, 1), (2, 1)]
        );

        assert!(encode_array(OID_INT4, &[2], &[Some(vec![1])]).is_err());
        assert!(encode_array(OID_INT4, &[-1], &[]).is_err());
        assert!(encode_array(OID_INT4, &[1; MAX_ARRAY_DIMENSIONS + 1], &[]).is_err());
    }

    #[test]
    fn decodes_json_and_jsonb() {
        let json = br#"{"a":[1,true,null]}"#;
        assert_eq!(
            decode_json(json).unwrap(),
            serde_json::json!({"a": [1, true, null]})
        );
        let mut jsonb = vec![1u8];
        jsonb.extend_from_slice(json);
        assert_eq!(
            decode_jsonb(&jsonb).unwrap(),
            serde_json::json!({"a": [1, true, null]})
        );
        assert_eq!(
            decode_value(PgType::Jsonb, &jsonb).unwrap(),
            PgValue::Text(String::from_utf8(json.to_vec()).unwrap())
        );

        assert!(decode_json(b"{").is_err());
        assert!(decode_jsonb(&[]).is_err());
        let mut wrong_version = vec![2u8];
        wrong_version.extend_from_slice(json);
        assert!(decode_jsonb(&wrong_version).is_err());
    }

    #[test]
    fn row_array_and_json_getters() {
        let ints = array_body(OID_INT4, &[(2, 1)], &[Some(&1i32.to_be_bytes()), None]);
        let mut jsonb = vec![1u8];
        jsonb.extend_from_slice(b"[1,2]");
        let row = PgRow::new(vec![
            Some(ints),
            Some(jsonb),
            Some(b"{\"x\":1}".to_vec()),
            None,
        ]);
        assert_eq!(
            row.get_binary_array_i32(0).unwrap(),
            Some(vec![Some(1), None])
        );
        assert_eq!(row.get_jsonb(1).unwrap(), Some(serde_json::json!([1, 2])));
        assert_eq!(row.get_json(2).unwrap(), Some(serde_json::json!({"x": 1})));
        assert_eq!(row.get_jsonb(3).unwrap(), None);
        assert_eq!(row.get_binary_array_i32(3).unwrap(), None);
    }
}
