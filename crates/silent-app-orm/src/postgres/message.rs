use crate::postgres::codec::{self, Reader, Writer};
use crate::postgres::error::{PgError, PgServerError, SqlState};
use crate::postgres::param::PgParam;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TxStatus {
    #[default]
    Idle,
    InTransaction,
    Failed,
}

impl TxStatus {
    fn parse(value: u8) -> Result<Self, PgError> {
        match value {
            b'I' => Ok(Self::Idle),
            b'T' => Ok(Self::InTransaction),
            b'E' => Ok(Self::Failed),
            _ => Err(PgError::protocol("неизвестный статус транзакции")),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PgValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl PgValue {
    pub fn encode_text(&self) -> Option<Vec<u8>> {
        match self {
            Self::Null => None,
            Self::Bool(value) => Some(if *value { b"t".to_vec() } else { b"f".to_vec() }),
            Self::Int(value) => Some(value.to_string().into_bytes()),
            Self::Float(value) => Some(value.to_string().into_bytes()),
            Self::Text(value) => Some(value.as_bytes().to_vec()),
            Self::Bytes(value) => {
                let mut encoded = Vec::with_capacity(value.len() * 2 + 2);
                encoded.extend_from_slice(b"\\x");
                for byte in value {
                    encoded.push(hex_digit(byte >> 4));
                    encoded.push(hex_digit(byte & 0x0f));
                }
                Some(encoded)
            }
        }
    }
}

fn hex_digit(value: u8) -> u8 {
    match value {
        0..=9 => b'0' + value,
        _ => b'a' + value - 10,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FieldDescription {
    pub name: String,
    pub table_oid: i32,
    pub column_id: i16,
    pub type_oid: i32,
    pub type_size: i16,
    pub type_modifier: i32,
    pub format: i16,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PgRow {
    columns: Vec<Option<Vec<u8>>>,
}

impl PgRow {
    pub fn new(columns: Vec<Option<Vec<u8>>>) -> Self {
        Self { columns }
    }

    pub fn len(&self) -> usize {
        self.columns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    pub fn raw(&self, index: usize) -> Option<&[u8]> {
        self.columns.get(index).and_then(|value| value.as_deref())
    }

    pub fn is_null(&self, index: usize) -> bool {
        matches!(self.columns.get(index), Some(None))
    }

    pub fn get_text(&self, index: usize) -> Result<Option<&str>, PgError> {
        match self.raw(index) {
            None => Ok(None),
            Some(bytes) => std::str::from_utf8(bytes)
                .map(Some)
                .map_err(|_| PgError::Conversion("значение не является UTF-8")),
        }
    }

    pub fn get_str(&self, index: usize) -> Result<&str, PgError> {
        self.get_text(index)?
            .ok_or(PgError::Conversion("неожиданное NULL-значение"))
    }

    pub fn get_i64(&self, index: usize) -> Result<Option<i64>, PgError> {
        match self.get_text(index)? {
            None => Ok(None),
            Some(value) => value
                .parse::<i64>()
                .map(Some)
                .map_err(|_| PgError::Conversion("значение не является целым числом")),
        }
    }

    pub fn get_i32(&self, index: usize) -> Result<Option<i32>, PgError> {
        match self.get_i64(index)? {
            None => Ok(None),
            Some(value) => i32::try_from(value)
                .map(Some)
                .map_err(|_| PgError::Conversion("значение не помещается в i32")),
        }
    }

    pub fn get_bool(&self, index: usize) -> Result<Option<bool>, PgError> {
        match self.get_text(index)? {
            None => Ok(None),
            Some("t") | Some("true") | Some("1") => Ok(Some(true)),
            Some("f") | Some("false") | Some("0") => Ok(Some(false)),
            Some(_) => Err(PgError::Conversion("значение не является булевым")),
        }
    }

    pub fn get_f64(&self, index: usize) -> Result<Option<f64>, PgError> {
        match self.get_text(index)? {
            None => Ok(None),
            Some(value) => value
                .parse::<f64>()
                .map(Some)
                .map_err(|_| PgError::Conversion("значение не является числом")),
        }
    }

    pub fn get_bytes(&self, index: usize) -> Result<Option<&[u8]>, PgError> {
        Ok(self.raw(index))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueryResult {
    pub fields: Vec<FieldDescription>,
    pub rows: Vec<PgRow>,
    pub command_tag: String,
    pub affected: u64,
}

impl QueryResult {
    pub fn first(&self) -> Option<&PgRow> {
        self.rows.first()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthenticationRequest {
    Ok,
    CleartextPassword,
    Md5Password([u8; 4]),
    Sasl(Vec<String>),
    SaslContinue(Vec<u8>),
    SaslFinal(Vec<u8>),
    Other(i32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyDirection {
    In,
    Out,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub process_id: i32,
    pub channel: String,
    pub payload: String,
}

pub const MAX_CHANNEL_NAME: usize = 63;
pub const MAX_NOTIFICATION_PAYLOAD: usize = 8000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackendMessage {
    Authentication(AuthenticationRequest),
    BackendKeyData {
        process_id: i32,
        secret_key: i32,
    },
    ParameterStatus {
        name: String,
        value: String,
    },
    ReadyForQuery(TxStatus),
    RowDescription(Vec<FieldDescription>),
    DataRow(PgRow),
    CommandComplete(String),
    EmptyQueryResponse,
    ErrorResponse(PgServerError),
    NoticeResponse(PgServerError),
    ParseComplete,
    BindComplete,
    CloseComplete,
    NoData,
    ParameterDescription(Vec<i32>),
    PortalSuspended,
    Notification {
        process_id: i32,
        channel: String,
        payload: String,
    },
    CopyResponse {
        direction: CopyDirection,
        format: i16,
        columns: i16,
    },
    CopyData(Vec<u8>),
    CopyDone,
    Unknown(u8),
}

impl BackendMessage {
    pub(crate) fn parse(tag: u8, body: &[u8]) -> Result<Self, PgError> {
        match tag {
            b'R' => Ok(Self::Authentication(parse_authentication(body)?)),
            b'K' => {
                let mut reader = Reader::new(body);
                Ok(Self::BackendKeyData {
                    process_id: reader.i32()?,
                    secret_key: reader.i32()?,
                })
            }
            b'S' => {
                let mut reader = Reader::new(body);
                Ok(Self::ParameterStatus {
                    name: reader.string()?.to_owned(),
                    value: reader.string()?.to_owned(),
                })
            }
            b'Z' => {
                let mut reader = Reader::new(body);
                Ok(Self::ReadyForQuery(TxStatus::parse(reader.u8()?)?))
            }
            b'T' => Ok(Self::RowDescription(parse_row_description(body)?)),
            b'D' => Ok(Self::DataRow(parse_data_row(body)?)),
            b'C' => {
                let mut reader = Reader::new(body);
                Ok(Self::CommandComplete(reader.string()?.to_owned()))
            }
            b'I' => Ok(Self::EmptyQueryResponse),
            b'E' => Ok(Self::ErrorResponse(parse_error(body)?)),
            b'N' => Ok(Self::NoticeResponse(parse_error(body)?)),
            b'1' => Ok(Self::ParseComplete),
            b'2' => Ok(Self::BindComplete),
            b'3' => Ok(Self::CloseComplete),
            b'n' => Ok(Self::NoData),
            b't' => Ok(Self::ParameterDescription(parse_parameter_description(
                body,
            )?)),
            b's' => Ok(Self::PortalSuspended),
            b'A' => Ok(parse_notification(body)?),
            b'G' => Ok(parse_copy(body, CopyDirection::In)?),
            b'H' => Ok(parse_copy(body, CopyDirection::Out)?),
            b'W' => Ok(parse_copy(body, CopyDirection::Both)?),
            b'd' => Ok(Self::CopyData(body.to_vec())),
            b'c' => Ok(Self::CopyDone),
            b'v' => Ok(Self::Unknown(tag)),
            _ => Ok(Self::Unknown(tag)),
        }
    }
}

fn parse_authentication(body: &[u8]) -> Result<AuthenticationRequest, PgError> {
    let mut reader = Reader::new(body);
    let code = reader.i32()?;
    match code {
        0 => Ok(AuthenticationRequest::Ok),
        3 => Ok(AuthenticationRequest::CleartextPassword),
        5 => {
            let salt = reader.take(4)?;
            let salt: [u8; 4] = salt
                .try_into()
                .map_err(|_| PgError::protocol("неверная длина соли MD5"))?;
            Ok(AuthenticationRequest::Md5Password(salt))
        }
        10 => {
            let mut mechanisms = Vec::new();
            loop {
                let mechanism = reader.string()?;
                if mechanism.is_empty() {
                    break;
                }
                mechanisms.push(mechanism.to_owned());
            }
            Ok(AuthenticationRequest::Sasl(mechanisms))
        }
        11 => Ok(AuthenticationRequest::SaslContinue(reader.rest().to_vec())),
        12 => Ok(AuthenticationRequest::SaslFinal(reader.rest().to_vec())),
        other => Ok(AuthenticationRequest::Other(other)),
    }
}

fn parse_row_description(body: &[u8]) -> Result<Vec<FieldDescription>, PgError> {
    let mut reader = Reader::new(body);
    let count = reader.i16()?;
    if count < 0 {
        return Err(PgError::protocol("отрицательное число колонок"));
    }
    let mut fields = Vec::with_capacity(count as usize);
    for _ in 0..count {
        fields.push(FieldDescription {
            name: reader.string()?.to_owned(),
            table_oid: reader.i32()?,
            column_id: reader.i16()?,
            type_oid: reader.i32()?,
            type_size: reader.i16()?,
            type_modifier: reader.i32()?,
            format: reader.i16()?,
        });
    }
    Ok(fields)
}

fn parse_data_row(body: &[u8]) -> Result<PgRow, PgError> {
    let mut reader = Reader::new(body);
    let count = reader.i16()?;
    if count < 0 {
        return Err(PgError::protocol("отрицательное число колонок"));
    }
    let mut columns = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let len = reader.i32()?;
        if len < 0 {
            columns.push(None);
        } else {
            columns.push(Some(reader.take(len as usize)?.to_vec()));
        }
    }
    Ok(PgRow::new(columns))
}

fn parse_parameter_description(body: &[u8]) -> Result<Vec<i32>, PgError> {
    let mut reader = Reader::new(body);
    let count = reader.i16()?;
    if count < 0 {
        return Err(PgError::protocol("отрицательное число параметров"));
    }
    let mut types = Vec::with_capacity(count as usize);
    for _ in 0..count {
        types.push(reader.i32()?);
    }
    Ok(types)
}

fn parse_error(body: &[u8]) -> Result<PgServerError, PgError> {
    let mut reader = Reader::new(body);
    let mut error = PgServerError::default();
    loop {
        let field = reader.u8()?;
        if field == 0 {
            break;
        }
        let value = reader.string()?;
        match field {
            b'S' => error.severity = value.to_owned(),
            b'V' if error.severity.is_empty() => error.severity = value.to_owned(),
            b'C' => {
                if let Some(code) = SqlState::parse(value.as_bytes()) {
                    error.code = code;
                }
            }
            b'M' => error.message = value.to_owned(),
            b'D' => error.detail = Some(value.to_owned()),
            b'H' => error.hint = Some(value.to_owned()),
            b'P' => error.position = value.parse::<i32>().ok(),
            _ => {}
        }
    }
    Ok(error)
}

fn parse_notification(body: &[u8]) -> Result<BackendMessage, PgError> {
    let mut reader = Reader::new(body);
    Ok(BackendMessage::Notification {
        process_id: reader.i32()?,
        channel: reader.string()?.to_owned(),
        payload: reader.string()?.to_owned(),
    })
}

fn parse_copy(body: &[u8], direction: CopyDirection) -> Result<BackendMessage, PgError> {
    let mut reader = Reader::new(body);
    let format = reader.u8()?;
    let columns = reader.i16()?;
    Ok(BackendMessage::CopyResponse {
        direction,
        format: i16::from(format),
        columns,
    })
}

pub(crate) fn simple_query(sql: &str) -> Result<Vec<u8>, PgError> {
    let mut writer = Writer::new();
    writer.cstr(sql)?;
    Ok(codec::tagged(b'Q', &writer.into_inner()))
}

pub(crate) fn password_message(password: &str) -> Result<Vec<u8>, PgError> {
    let mut writer = Writer::new();
    writer.cstr(password)?;
    Ok(codec::tagged(b'p', &writer.into_inner()))
}

pub(crate) fn sasl_initial(mechanism: &str, payload: &[u8]) -> Result<Vec<u8>, PgError> {
    let mut writer = Writer::new();
    writer.cstr(mechanism)?;
    writer.i32(payload.len() as i32);
    writer.bytes(payload);
    Ok(codec::tagged(b'p', &writer.into_inner()))
}

pub(crate) fn sasl_response(payload: &[u8]) -> Vec<u8> {
    codec::tagged(b'p', payload)
}

pub(crate) fn parse_statement(
    name: &str,
    sql: &str,
    parameter_oids: &[u32],
) -> Result<Vec<u8>, PgError> {
    let count = i16::try_from(parameter_oids.len())
        .map_err(|_| PgError::Config("слишком много типов параметров"))?;
    let mut writer = Writer::new();
    writer.cstr(name)?;
    writer.cstr(sql)?;
    writer.i16(count);
    for oid in parameter_oids {
        writer.u32(*oid);
    }
    Ok(codec::tagged(b'P', &writer.into_inner()))
}

pub(crate) fn parameter_oids(parameters: &[PgParam]) -> Vec<u32> {
    parameters.iter().map(PgParam::oid).collect()
}

pub(crate) fn bind_params(
    portal: &str,
    statement: &str,
    parameters: &[PgParam],
    result_formats: &[i16],
) -> Result<Vec<u8>, PgError> {
    let parameter_count =
        i16::try_from(parameters.len()).map_err(|_| PgError::Config("слишком много параметров"))?;
    let result_count = i16::try_from(result_formats.len())
        .map_err(|_| PgError::Config("слишком много форматов результата"))?;
    let formats = parameter_format_codes(parameters);
    let mut writer = Writer::new();
    writer.cstr(portal)?;
    writer.cstr(statement)?;
    writer.i16(formats.len() as i16);
    for format in &formats {
        writer.i16(*format);
    }
    writer.i16(parameter_count);
    for parameter in parameters {
        match parameter.value() {
            Some(value) => {
                let length = i32::try_from(value.len())
                    .map_err(|_| PgError::Config("параметр превышает лимит протокола"))?;
                writer.i32(length);
                writer.bytes(value);
            }
            None => writer.i32(-1),
        }
    }
    writer.i16(result_count);
    for format in result_formats {
        writer.i16(*format);
    }
    Ok(codec::tagged(b'B', &writer.into_inner()))
}

fn parameter_format_codes(parameters: &[PgParam]) -> Vec<i16> {
    if parameters.is_empty() || parameters.iter().all(|param| param.format() == 0) {
        Vec::new()
    } else if parameters.iter().all(|param| param.format() == 1) {
        vec![1]
    } else {
        parameters.iter().map(PgParam::format).collect()
    }
}

pub(crate) fn bind(
    portal: &str,
    statement: &str,
    parameters: &[PgValue],
) -> Result<Vec<u8>, PgError> {
    bind_with_formats(portal, statement, parameters, &[], &[])
}

pub(crate) fn bind_with_formats(
    portal: &str,
    statement: &str,
    parameters: &[PgValue],
    parameter_formats: &[i16],
    result_formats: &[i16],
) -> Result<Vec<u8>, PgError> {
    let mut writer = Writer::new();
    writer.cstr(portal)?;
    writer.cstr(statement)?;
    writer.i16(parameter_formats.len() as i16);
    for format in parameter_formats {
        writer.i16(*format);
    }
    writer.i16(parameters.len() as i16);
    for parameter in parameters {
        match parameter.encode_text() {
            Some(value) => {
                writer.i32(value.len() as i32);
                writer.bytes(&value);
            }
            None => writer.i32(-1),
        }
    }
    writer.i16(result_formats.len() as i16);
    for format in result_formats {
        writer.i16(*format);
    }
    Ok(codec::tagged(b'B', &writer.into_inner()))
}

pub(crate) fn copy_data(data: &[u8]) -> Vec<u8> {
    codec::tagged(b'd', data)
}

pub(crate) fn copy_done() -> Vec<u8> {
    codec::tagged(b'c', &[])
}

pub(crate) fn copy_fail(reason: &str) -> Result<Vec<u8>, PgError> {
    let mut writer = Writer::new();
    writer.cstr(reason)?;
    Ok(codec::tagged(b'f', &writer.into_inner()))
}

pub(crate) fn describe_portal(portal: &str) -> Result<Vec<u8>, PgError> {
    let mut writer = Writer::new();
    writer.u8(b'P');
    writer.cstr(portal)?;
    Ok(codec::tagged(b'D', &writer.into_inner()))
}

pub(crate) fn execute(portal: &str, max_rows: i32) -> Result<Vec<u8>, PgError> {
    let mut writer = Writer::new();
    writer.cstr(portal)?;
    writer.i32(max_rows);
    Ok(codec::tagged(b'E', &writer.into_inner()))
}

pub(crate) fn close_portal(portal: &str) -> Result<Vec<u8>, PgError> {
    let mut writer = Writer::new();
    writer.u8(b'P');
    writer.cstr(portal)?;
    Ok(codec::tagged(b'C', &writer.into_inner()))
}

pub(crate) fn sync_message() -> Vec<u8> {
    codec::tagged(b'S', &[])
}

pub(crate) fn flush_message() -> Vec<u8> {
    codec::tagged(b'H', &[])
}

pub(crate) fn terminate_message() -> Vec<u8> {
    codec::tagged(b'X', &[])
}

pub(crate) fn command_affected(tag: &str) -> u64 {
    tag.rsplit(' ')
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row_description() -> Vec<u8> {
        let mut writer = Writer::new();
        writer.i16(2);
        writer.cstr("id").unwrap();
        writer.i32(0);
        writer.i16(0);
        writer.i32(23);
        writer.i16(4);
        writer.i32(-1);
        writer.i16(0);
        writer.cstr("name").unwrap();
        writer.i32(0);
        writer.i16(0);
        writer.i32(25);
        writer.i16(-1);
        writer.i32(-1);
        writer.i16(0);
        writer.into_inner()
    }

    #[test]
    fn parses_row_description() {
        let message = BackendMessage::parse(b'T', &sample_row_description()).unwrap();
        match message {
            BackendMessage::RowDescription(fields) => {
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].name, "id");
                assert_eq!(fields[0].type_oid, 23);
                assert_eq!(fields[1].name, "name");
                assert_eq!(fields[1].type_oid, 25);
            }
            other => panic!("неожиданное сообщение: {other:?}"),
        }
    }

    #[test]
    fn parses_data_row_with_null() {
        let mut writer = Writer::new();
        writer.i16(2);
        writer.i32(1);
        writer.bytes(b"7");
        writer.i32(-1);
        let message = BackendMessage::parse(b'D', &writer.into_inner()).unwrap();
        match message {
            BackendMessage::DataRow(row) => {
                assert_eq!(row.get_i32(0).unwrap(), Some(7));
                assert!(row.is_null(1));
                assert_eq!(row.get_text(1).unwrap(), None);
            }
            other => panic!("неожиданное сообщение: {other:?}"),
        }
    }

    #[test]
    fn parses_error_response_with_sqlstate() {
        let mut writer = Writer::new();
        writer.u8(b'S');
        writer.cstr("ERROR").unwrap();
        writer.u8(b'C');
        writer.cstr("23505").unwrap();
        writer.u8(b'M');
        writer.cstr("duplicate key").unwrap();
        writer.u8(0);
        let message = BackendMessage::parse(b'E', &writer.into_inner()).unwrap();
        match message {
            BackendMessage::ErrorResponse(error) => {
                assert_eq!(error.code, SqlState::UNIQUE_VIOLATION);
                assert_eq!(error.severity, "ERROR");
                assert_eq!(error.message, "duplicate key");
            }
            other => panic!("неожиданное сообщение: {other:?}"),
        }
    }

    #[test]
    fn serializes_simple_query() {
        let message = simple_query("SELECT 1").unwrap();
        assert_eq!(message[0], b'Q');
        assert_eq!(
            i32::from_be_bytes([message[1], message[2], message[3], message[4]]),
            13
        );
        assert_eq!(&message[5..], b"SELECT 1\0");
    }

    #[test]
    fn serializes_bind_with_null() {
        let message = bind(
            "",
            "",
            &[
                PgValue::Int(1),
                PgValue::Null,
                PgValue::Text("x".to_owned()),
            ],
        )
        .unwrap();
        assert_eq!(message[0], b'B');
        assert!(message.contains(&b'x'));
    }

    #[test]
    fn affected_rows_use_last_tag_number() {
        assert_eq!(command_affected("INSERT 0 3"), 3);
        assert_eq!(command_affected("SELECT 10"), 10);
        assert_eq!(command_affected("CREATE TABLE"), 0);
    }

    #[test]
    fn bind_writes_result_format_codes() {
        let message = bind_with_formats("", "", &[], &[], &[1]).unwrap();
        assert_eq!(message[0], b'B');
        let body = &message[5..];
        let tail = &body[body.len() - 4..];
        assert_eq!(i16::from_be_bytes([tail[0], tail[1]]), 1);
        assert_eq!(i16::from_be_bytes([tail[2], tail[3]]), 1);
    }

    #[test]
    fn parses_copy_response_format_and_columns() {
        let message = BackendMessage::parse(b'G', &[1, 0, 3]).unwrap();
        match message {
            BackendMessage::CopyResponse {
                direction,
                format,
                columns,
            } => {
                assert_eq!(direction, CopyDirection::In);
                assert_eq!(format, 1);
                assert_eq!(columns, 3);
            }
            other => panic!("неожиданное сообщение: {other:?}"),
        }
    }

    #[test]
    fn bind_params_encodes_mixed_formats_and_null() {
        let message = bind_params(
            "",
            "",
            &[PgParam::i32(-5), PgParam::text("hi"), PgParam::null(23)],
            &[1],
        )
        .unwrap();
        assert_eq!(message[0], b'B');
        let mut reader = Reader::new(&message[5..]);
        assert_eq!(reader.string().unwrap(), "");
        assert_eq!(reader.string().unwrap(), "");
        assert_eq!(reader.i16().unwrap(), 3);
        assert_eq!(reader.i16().unwrap(), 1);
        assert_eq!(reader.i16().unwrap(), 0);
        assert_eq!(reader.i16().unwrap(), 0);
        assert_eq!(reader.i16().unwrap(), 3);
        assert_eq!(reader.i32().unwrap(), 4);
        assert_eq!(reader.take(4).unwrap(), &(-5i32).to_be_bytes());
        assert_eq!(reader.i32().unwrap(), 2);
        assert_eq!(reader.take(2).unwrap(), b"hi");
        assert_eq!(reader.i32().unwrap(), -1);
        assert_eq!(reader.i16().unwrap(), 1);
        assert_eq!(reader.i16().unwrap(), 1);
    }

    #[test]
    fn bind_params_uses_compact_format_codes() {
        let all_binary = bind_params("", "", &[PgParam::i16(1), PgParam::i64(2)], &[]).unwrap();
        let mut reader = Reader::new(&all_binary[5..]);
        let _ = reader.string().unwrap();
        let _ = reader.string().unwrap();
        assert_eq!(reader.i16().unwrap(), 1);
        assert_eq!(reader.i16().unwrap(), 1);

        let all_text = bind_params("", "", &[PgParam::text("a"), PgParam::text("b")], &[]).unwrap();
        let mut reader = Reader::new(&all_text[5..]);
        let _ = reader.string().unwrap();
        let _ = reader.string().unwrap();
        assert_eq!(reader.i16().unwrap(), 0);
        assert_eq!(reader.i16().unwrap(), 2);
    }

    #[test]
    fn parse_statement_writes_parameter_oids() {
        let message = parse_statement("stmt", "SELECT $1", &[23, 0]).unwrap();
        let mut reader = Reader::new(&message[5..]);
        assert_eq!(reader.string().unwrap(), "stmt");
        assert_eq!(reader.string().unwrap(), "SELECT $1");
        assert_eq!(reader.i16().unwrap(), 2);
        assert_eq!(reader.i32().unwrap(), 23);
        assert_eq!(reader.i32().unwrap(), 0);
    }
}
