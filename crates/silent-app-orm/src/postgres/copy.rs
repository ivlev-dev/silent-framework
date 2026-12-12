use crate::postgres::binary::{decode_value, PgType};
use crate::postgres::client::PgClient;
use crate::postgres::error::PgError;
use crate::postgres::message::PgValue;
use crate::postgres::param::PgParam;

pub const COPY_BINARY_SIGNATURE: [u8; 11] = *b"PGCOPY\n\xff\r\n\0";
pub const MAX_COPY_FIELDS: usize = 1664;
pub const DEFAULT_MAX_COPY_ROW_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_MAX_COPY_BUFFER_BYTES: usize = 64 * 1024 * 1024;

const COPY_BINARY_HEADER_LEN: usize = 19;
const DEFAULT_COPY_FLUSH_BYTES: usize = 64 * 1024;

pub(crate) fn binary_header() -> [u8; COPY_BINARY_HEADER_LEN] {
    let mut header = [0u8; COPY_BINARY_HEADER_LEN];
    header[..COPY_BINARY_SIGNATURE.len()].copy_from_slice(&COPY_BINARY_SIGNATURE);
    header
}

fn encode_row(fields: &[Option<&[u8]>], max_row_bytes: usize) -> Result<Vec<u8>, PgError> {
    if fields.len() > MAX_COPY_FIELDS {
        return Err(PgError::Config("слишком много полей в строке binary COPY"));
    }
    let count = i16::try_from(fields.len())
        .map_err(|_| PgError::Config("слишком много полей в строке binary COPY"))?;
    let mut size = 2usize;
    for field in fields {
        let length = field.map_or(0, <[u8]>::len);
        if i32::try_from(length).is_err() {
            return Err(PgError::Config("поле binary COPY превышает i32"));
        }
        size = size
            .checked_add(4)
            .and_then(|value| value.checked_add(length))
            .ok_or(PgError::Conversion("размер строки binary COPY переполнен"))?;
    }
    if size > max_row_bytes {
        return Err(PgError::Conversion("строка binary COPY превышает лимит"));
    }
    let mut row = Vec::with_capacity(size);
    row.extend_from_slice(&count.to_be_bytes());
    for field in fields {
        match field {
            Some(value) => {
                row.extend_from_slice(&(value.len() as i32).to_be_bytes());
                row.extend_from_slice(value);
            }
            None => row.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    Ok(row)
}

fn encode_value(value: &PgValue) -> Option<Vec<u8>> {
    match value {
        PgValue::Null => None,
        PgValue::Bool(value) => Some(vec![u8::from(*value)]),
        PgValue::Int(value) => Some(value.to_be_bytes().to_vec()),
        PgValue::Float(value) => Some(value.to_be_bytes().to_vec()),
        PgValue::Text(value) => Some(value.as_bytes().to_vec()),
        PgValue::Bytes(value) => Some(value.clone()),
    }
}

/// Сессия `COPY ... FROM STDIN WITH (FORMAT binary)`. Заголовок формата
/// отправляется при открытии сессии, строки буферизуются и уходят чанками.
/// Незавершённую сессию освобождает `PgClient::recover_copy`.
pub struct CopyInBinary<'a> {
    client: Option<&'a mut PgClient>,
    buffer: Vec<u8>,
    max_row_bytes: usize,
    max_buffer_bytes: usize,
    flush_threshold: usize,
    rows_written: u64,
}

impl<'a> CopyInBinary<'a> {
    pub(crate) fn new(client: &'a mut PgClient) -> Self {
        Self {
            client: Some(client),
            buffer: Vec::new(),
            max_row_bytes: DEFAULT_MAX_COPY_ROW_BYTES,
            max_buffer_bytes: DEFAULT_MAX_COPY_BUFFER_BYTES,
            flush_threshold: DEFAULT_COPY_FLUSH_BYTES,
            rows_written: 0,
        }
    }

    pub fn with_max_row_bytes(mut self, limit: usize) -> Self {
        self.max_row_bytes = limit;
        self
    }

    pub fn with_max_buffer_bytes(mut self, limit: usize) -> Self {
        self.max_buffer_bytes = limit;
        self
    }

    pub fn rows_written(&self) -> u64 {
        self.rows_written
    }

    /// Пишет одну строку. Каждое поле уже должно быть в бинарном формате
    /// PostgreSQL, `None` соответствует NULL.
    pub async fn write_row(&mut self, fields: &[Option<&[u8]>]) -> Result<(), PgError> {
        let row = encode_row(fields, self.max_row_bytes)?;
        if row.len() > self.max_buffer_bytes {
            return Err(PgError::Config("строка binary COPY больше лимита буфера"));
        }
        if self.buffer.len().saturating_add(row.len()) > self.max_buffer_bytes {
            self.flush().await?;
        }
        self.buffer.extend_from_slice(&row);
        self.rows_written += 1;
        if self.buffer.len() >= self.flush_threshold {
            self.flush().await?;
        }
        Ok(())
    }

    /// Пишет строку из `PgValue`. `Int` кодируется как int8, `Float` как
    /// float8, `Text` как байты UTF-8, `Bytes` как bytea без заголовка.
    pub async fn write_row_values(&mut self, values: &[PgValue]) -> Result<(), PgError> {
        let encoded: Vec<Option<Vec<u8>>> = values.iter().map(encode_value).collect();
        let fields: Vec<Option<&[u8]>> = encoded.iter().map(|value| value.as_deref()).collect();
        self.write_row(&fields).await
    }

    /// Пишет строку из параметров: ширина int2/int4/int8/float4/float8/bool/
    /// bytea берётся из OID параметра, `PgParam::null` даёт NULL.
    pub async fn write_row_params(&mut self, parameters: &[PgParam]) -> Result<(), PgError> {
        let fields: Vec<Option<&[u8]>> = parameters.iter().map(PgParam::value).collect();
        self.write_row(&fields).await
    }

    pub async fn flush(&mut self) -> Result<(), PgError> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let result = match self.client.as_deref_mut() {
            Some(client) => client.copy_in_write(&self.buffer).await,
            None => Err(PgError::Closed),
        };
        match result {
            Ok(()) => {
                self.buffer.clear();
                Ok(())
            }
            Err(error) => {
                self.buffer.clear();
                self.client = None;
                Err(error)
            }
        }
    }

    pub async fn finish(mut self) -> Result<u64, PgError> {
        if self.buffer.len().saturating_add(2) > self.max_buffer_bytes {
            self.flush().await?;
        }
        self.buffer.extend_from_slice(&(-1i16).to_be_bytes());
        self.flush().await?;
        let client = self.client.take().ok_or(PgError::Closed)?;
        client.copy_in_finish().await
    }

    pub async fn abort(mut self) -> Result<(), PgError> {
        self.buffer.clear();
        let client = self.client.take().ok_or(PgError::Closed)?;
        client.copy_in_abort().await
    }
}

impl std::fmt::Debug for CopyInBinary<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CopyInBinary")
            .field("open", &self.client.is_some())
            .field("buffered", &self.buffer.len())
            .field("rows_written", &self.rows_written)
            .finish()
    }
}

/// Сессия `COPY ... TO STDOUT (FORMAT binary)`. Заголовок проверяется при
/// открытии. `CopyOutResponse` не содержит OID колонок, поэтому `next_values`
/// без `with_column_types` возвращает сырые `PgValue::Bytes`.
pub struct CopyOutBinary<'a> {
    client: Option<&'a mut PgClient>,
    buffer: Vec<u8>,
    position: usize,
    types: Vec<PgType>,
    max_row_bytes: usize,
    max_buffer_bytes: usize,
    rows_read: u64,
    finished: bool,
}

impl<'a> CopyOutBinary<'a> {
    pub(crate) async fn start(client: &'a mut PgClient) -> Result<Self, PgError> {
        let mut copy = Self {
            client: Some(client),
            buffer: Vec::new(),
            position: 0,
            types: Vec::new(),
            max_row_bytes: DEFAULT_MAX_COPY_ROW_BYTES,
            max_buffer_bytes: DEFAULT_MAX_COPY_BUFFER_BYTES,
            rows_read: 0,
            finished: false,
        };
        copy.read_header().await?;
        Ok(copy)
    }

    pub fn with_column_types(mut self, types: &[PgType]) -> Self {
        self.types = types.to_vec();
        self
    }

    pub fn with_max_row_bytes(mut self, limit: usize) -> Self {
        self.max_row_bytes = limit;
        self
    }

    pub fn with_max_buffer_bytes(mut self, limit: usize) -> Self {
        self.max_buffer_bytes = limit;
        self
    }

    pub fn column_types(&self) -> &[PgType] {
        &self.types
    }

    pub fn rows_read(&self) -> u64 {
        self.rows_read
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub async fn next_row(&mut self) -> Result<Option<Vec<Option<Vec<u8>>>>, PgError> {
        if self.finished {
            return Ok(None);
        }
        self.fill(2).await?;
        let count = self.take_i16()?;
        if count == -1 {
            if self.position != self.buffer.len() {
                let error = PgError::protocol("лишние данные после трейлера binary COPY");
                return Err(self.reject(error).await);
            }
            self.finish_stream().await?;
            return Ok(None);
        }
        if count < 0 {
            let error = PgError::protocol("отрицательное число полей в строке binary COPY");
            return Err(self.reject(error).await);
        }
        let count = count as usize;
        if count > MAX_COPY_FIELDS {
            let error = PgError::Conversion("слишком много полей в строке binary COPY");
            return Err(self.reject(error).await);
        }
        let mut fields = Vec::with_capacity(count.min(64));
        let mut row_bytes = 2usize;
        for _ in 0..count {
            self.fill(4).await?;
            let length = self.take_i32()?;
            if length == -1 {
                fields.push(None);
                row_bytes = row_bytes.saturating_add(4);
                continue;
            }
            if length < -1 {
                let error = PgError::protocol("отрицательная длина поля binary COPY");
                return Err(self.reject(error).await);
            }
            let length = length as usize;
            row_bytes = row_bytes.saturating_add(4).saturating_add(length);
            if row_bytes > self.max_row_bytes {
                let error = PgError::Conversion("строка binary COPY превышает лимит");
                return Err(self.reject(error).await);
            }
            self.fill(length).await?;
            fields.push(Some(self.take_bytes(length)?));
        }
        self.rows_read += 1;
        Ok(Some(fields))
    }

    pub async fn next_values(&mut self) -> Result<Option<Vec<PgValue>>, PgError> {
        let fields = match self.next_row().await? {
            Some(fields) => fields,
            None => return Ok(None),
        };
        if self.types.is_empty() {
            return Ok(Some(
                fields
                    .into_iter()
                    .map(|field| match field {
                        Some(bytes) => PgValue::Bytes(bytes),
                        None => PgValue::Null,
                    })
                    .collect(),
            ));
        }
        if self.types.len() != fields.len() {
            return Err(PgError::Conversion(
                "число типов не совпадает с числом колонок binary COPY",
            ));
        }
        let mut values = Vec::with_capacity(fields.len());
        for (field, ty) in fields.into_iter().zip(self.types.iter().copied()) {
            match field {
                Some(bytes) => values.push(decode_value(ty, &bytes)?),
                None => values.push(PgValue::Null),
            }
        }
        Ok(Some(values))
    }

    async fn read_header(&mut self) -> Result<(), PgError> {
        self.fill(COPY_BINARY_HEADER_LEN).await?;
        if self.buffer[..COPY_BINARY_SIGNATURE.len()] != COPY_BINARY_SIGNATURE {
            let error = PgError::protocol("неверная подпись binary COPY");
            return Err(self.reject(error).await);
        }
        let flags = i32::from_be_bytes([
            self.buffer[11],
            self.buffer[12],
            self.buffer[13],
            self.buffer[14],
        ]);
        if flags != 0 {
            let error = PgError::protocol("неподдерживаемые флаги binary COPY");
            return Err(self.reject(error).await);
        }
        let extension = i32::from_be_bytes([
            self.buffer[15],
            self.buffer[16],
            self.buffer[17],
            self.buffer[18],
        ]);
        if extension < 0 {
            let error = PgError::protocol("отрицательная длина расширения binary COPY");
            return Err(self.reject(error).await);
        }
        let total = COPY_BINARY_HEADER_LEN
            .checked_add(extension as usize)
            .ok_or_else(|| PgError::protocol("размер заголовка binary COPY переполнен"))?;
        if total > self.max_buffer_bytes {
            let error = PgError::Conversion("заголовок binary COPY превышает лимит буфера");
            return Err(self.reject(error).await);
        }
        self.fill(total).await?;
        self.position = total;
        self.buffer.drain(..self.position);
        self.position = 0;
        Ok(())
    }

    async fn fill(&mut self, need: usize) -> Result<(), PgError> {
        loop {
            if self.buffer.len().saturating_sub(self.position) >= need {
                return Ok(());
            }
            if self.position > 0 {
                self.buffer.drain(..self.position);
                self.position = 0;
            }
            let mut chunk = Vec::new();
            let result = match self.client.as_deref_mut() {
                Some(client) => client.copy_out_read_chunk(&mut chunk).await,
                None => return Err(PgError::Closed),
            };
            match result {
                Ok(Some(_)) => {
                    if self.buffer.len().saturating_add(chunk.len()) > self.max_buffer_bytes {
                        let error = PgError::Conversion("буфер binary COPY превышает лимит");
                        return Err(self.reject(error).await);
                    }
                    self.buffer.extend_from_slice(&chunk);
                }
                Ok(None) => {
                    let error = PgError::protocol("неожиданное завершение binary COPY");
                    return Err(self.reject(error).await);
                }
                Err(error) => {
                    self.finished = true;
                    self.client = None;
                    return Err(error);
                }
            }
        }
    }

    fn take_bytes(&mut self, length: usize) -> Result<Vec<u8>, PgError> {
        let end = self
            .position
            .checked_add(length)
            .ok_or_else(|| PgError::protocol("переполнение позиции binary COPY"))?;
        let value = self
            .buffer
            .get(self.position..end)
            .ok_or_else(|| PgError::protocol("неожиданный конец строки binary COPY"))?;
        self.position = end;
        Ok(value.to_vec())
    }

    fn take_i16(&mut self) -> Result<i16, PgError> {
        let bytes = self.take_bytes(2)?;
        Ok(i16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn take_i32(&mut self) -> Result<i32, PgError> {
        let bytes = self.take_bytes(4)?;
        Ok(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    async fn finish_stream(&mut self) -> Result<(), PgError> {
        self.finished = true;
        let mut scratch = Vec::new();
        while let Some(client) = self.client.as_deref_mut() {
            if !client.is_copy_active() {
                break;
            }
            match client.copy_out_read_chunk(&mut scratch).await {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => {
                    client.set_broken(true);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    async fn reject(&mut self, error: PgError) -> PgError {
        self.finished = true;
        let mut scratch = Vec::new();
        while let Some(client) = self.client.as_deref_mut() {
            if !client.is_copy_active() {
                break;
            }
            match client.copy_out_read_chunk(&mut scratch).await {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(_) => {
                    client.set_broken(true);
                    break;
                }
            }
        }
        error
    }
}

impl std::fmt::Debug for CopyOutBinary<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CopyOutBinary")
            .field("open", &self.client.is_some())
            .field("buffered", &self.buffer.len().saturating_sub(self.position))
            .field("rows_read", &self.rows_read)
            .field("finished", &self.finished)
            .finish()
    }
}

/// Сессия COPY FROM STDIN. Пока сессия не завершена `finish`/`abort`, обычные
/// запросы к соединению возвращают ошибку протокола. После ошибки ввода-вывода
/// соединение освобождает `PgClient::recover_copy`.
pub struct CopyIn<'a> {
    client: Option<&'a mut PgClient>,
}

impl<'a> CopyIn<'a> {
    pub(crate) fn new(client: &'a mut PgClient) -> Self {
        Self {
            client: Some(client),
        }
    }

    pub async fn write(&mut self, data: &[u8]) -> Result<(), PgError> {
        self.client_mut()?.copy_in_write(data).await
    }

    pub async fn finish(mut self) -> Result<u64, PgError> {
        let client = self.client.take().ok_or(PgError::Closed)?;
        client.copy_in_finish().await
    }

    pub async fn abort(mut self) -> Result<(), PgError> {
        let client = self.client.take().ok_or(PgError::Closed)?;
        client.copy_in_abort().await
    }

    fn client_mut(&mut self) -> Result<&mut PgClient, PgError> {
        match self.client.as_deref_mut() {
            Some(client) => Ok(client),
            None => Err(PgError::Closed),
        }
    }
}

impl std::fmt::Debug for CopyIn<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CopyIn")
            .field("open", &self.client.is_some())
            .finish()
    }
}

/// Сессия COPY TO STDOUT. `read_chunk` возвращает очередной чанк до `CopyDone`;
/// чанк больше 1 MiB считается ошибкой. Незавершённую сессию освобождает
/// `PgClient::recover_copy`.
pub struct CopyOut<'a> {
    client: Option<&'a mut PgClient>,
    buffer: Vec<u8>,
}

impl<'a> CopyOut<'a> {
    pub(crate) fn new(client: &'a mut PgClient) -> Self {
        Self {
            client: Some(client),
            buffer: Vec::new(),
        }
    }

    pub async fn read_chunk(&mut self) -> Result<Option<&[u8]>, PgError> {
        let client = match self.client.as_deref_mut() {
            Some(client) => client,
            None => return Ok(None),
        };
        match client.copy_out_read_chunk(&mut self.buffer).await {
            Ok(Some(len)) => Ok(Some(&self.buffer[..len])),
            Ok(None) => {
                self.client = None;
                Ok(None)
            }
            Err(error) => {
                self.client = None;
                Err(error)
            }
        }
    }

    pub async fn read_all(&mut self, limit: usize) -> Result<Vec<u8>, PgError> {
        let mut output = Vec::new();
        while let Some(chunk) = self.read_chunk().await? {
            if output.len() + chunk.len() > limit {
                return Err(PgError::Conversion("размер COPY-выгрузки превышает лимит"));
            }
            output.extend_from_slice(chunk);
        }
        Ok(output)
    }
}

impl std::fmt::Debug for CopyOut<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CopyOut")
            .field("open", &self.client.is_some())
            .field("buffered", &self.buffer.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_has_signature_zero_flags_and_no_extension() {
        let header = binary_header();
        assert_eq!(header.len(), 19);
        assert_eq!(&header[..11], b"PGCOPY\n\xff\r\n\0");
        assert_eq!(&header[11..15], &0i32.to_be_bytes());
        assert_eq!(&header[15..19], &0i32.to_be_bytes());
    }

    #[test]
    fn encodes_row_with_null_and_big_endian_fields() {
        let row = encode_row(
            &[
                Some(&7i32.to_be_bytes()),
                None,
                Some(&1i16.to_be_bytes()),
                Some(b"hi"),
            ],
            DEFAULT_MAX_COPY_ROW_BYTES,
        )
        .unwrap();
        let mut expected = Vec::new();
        expected.extend_from_slice(&4i16.to_be_bytes());
        expected.extend_from_slice(&4i32.to_be_bytes());
        expected.extend_from_slice(&7i32.to_be_bytes());
        expected.extend_from_slice(&(-1i32).to_be_bytes());
        expected.extend_from_slice(&2i32.to_be_bytes());
        expected.extend_from_slice(&1i16.to_be_bytes());
        expected.extend_from_slice(&2i32.to_be_bytes());
        expected.extend_from_slice(b"hi");
        assert_eq!(row, expected);
    }

    #[test]
    fn encodes_empty_row_with_zero_fields() {
        let row = encode_row(&[], DEFAULT_MAX_COPY_ROW_BYTES).unwrap();
        assert_eq!(row, 0i16.to_be_bytes());
    }

    #[test]
    fn encodes_pg_values_big_endian() {
        assert_eq!(encode_value(&PgValue::Null), None);
        assert_eq!(encode_value(&PgValue::Bool(true)), Some(vec![1]));
        assert_eq!(encode_value(&PgValue::Bool(false)), Some(vec![0]));
        assert_eq!(
            encode_value(&PgValue::Int(-2)),
            Some((-2i64).to_be_bytes().to_vec())
        );
        assert_eq!(
            encode_value(&PgValue::Float(1.5)),
            Some(1.5f64.to_be_bytes().to_vec())
        );
        assert_eq!(
            encode_value(&PgValue::Text("привет".to_owned())),
            Some("привет".as_bytes().to_vec())
        );
        assert_eq!(
            encode_value(&PgValue::Bytes(vec![0xde, 0xad])),
            Some(vec![0xde, 0xad])
        );
    }

    #[test]
    fn rejects_oversized_row_and_field_count() {
        assert!(matches!(
            encode_row(&[Some(b"abcdef")], 5),
            Err(PgError::Conversion(_))
        ));
        let fields = vec![None; MAX_COPY_FIELDS + 1];
        assert!(matches!(
            encode_row(&fields, DEFAULT_MAX_COPY_ROW_BYTES),
            Err(PgError::Config(_))
        ));
    }
}
