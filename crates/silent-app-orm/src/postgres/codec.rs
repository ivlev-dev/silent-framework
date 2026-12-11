use crate::postgres::error::PgError;

pub(crate) const SSL_REQUEST_CODE: i32 = 80877103;
pub(crate) const CANCEL_REQUEST_CODE: i32 = 80877102;
pub(crate) const PROTOCOL_VERSION: i32 = 196608;

pub(crate) struct Writer {
    buffer: Vec<u8>,
}

impl Writer {
    pub(crate) fn new() -> Self {
        Self { buffer: Vec::new() }
    }

    pub(crate) fn u8(&mut self, value: u8) {
        self.buffer.push(value);
    }

    pub(crate) fn i16(&mut self, value: i16) {
        self.buffer.extend_from_slice(&value.to_be_bytes());
    }

    pub(crate) fn i32(&mut self, value: i32) {
        self.buffer.extend_from_slice(&value.to_be_bytes());
    }

    pub(crate) fn u32(&mut self, value: u32) {
        self.buffer.extend_from_slice(&value.to_be_bytes());
    }

    pub(crate) fn bytes(&mut self, value: &[u8]) {
        self.buffer.extend_from_slice(value);
    }

    pub(crate) fn cstr(&mut self, value: &str) -> Result<(), PgError> {
        if value.as_bytes().contains(&0) {
            return Err(PgError::protocol("строка содержит нулевой байт"));
        }
        self.buffer.extend_from_slice(value.as_bytes());
        self.buffer.push(0);
        Ok(())
    }

    pub(crate) fn into_inner(self) -> Vec<u8> {
        self.buffer
    }
}

pub(crate) fn tagged(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(body.len() + 5);
    buffer.push(tag);
    buffer.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    buffer.extend_from_slice(body);
    buffer
}

pub(crate) fn startup(params: &[(&str, &str)]) -> Result<Vec<u8>, PgError> {
    let mut body = Writer::new();
    body.i32(PROTOCOL_VERSION);
    for (name, value) in params {
        body.cstr(name)?;
        body.cstr(value)?;
    }
    body.u8(0);
    let body = body.into_inner();
    let mut buffer = Vec::with_capacity(body.len() + 4);
    buffer.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    buffer.extend_from_slice(&body);
    Ok(buffer)
}

pub(crate) fn ssl_request() -> Vec<u8> {
    let mut buffer = Vec::with_capacity(8);
    buffer.extend_from_slice(&8i32.to_be_bytes());
    buffer.extend_from_slice(&SSL_REQUEST_CODE.to_be_bytes());
    buffer
}

pub(crate) fn cancel_request(process_id: i32, secret_key: i32) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(16);
    buffer.extend_from_slice(&16i32.to_be_bytes());
    buffer.extend_from_slice(&CANCEL_REQUEST_CODE.to_be_bytes());
    buffer.extend_from_slice(&process_id.to_be_bytes());
    buffer.extend_from_slice(&secret_key.to_be_bytes());
    buffer
}

pub(crate) struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub(crate) fn u8(&mut self) -> Result<u8, PgError> {
        let value = *self
            .data
            .get(self.position)
            .ok_or_else(|| PgError::protocol("неожиданный конец сообщения"))?;
        self.position += 1;
        Ok(value)
    }

    pub(crate) fn i16(&mut self) -> Result<i16, PgError> {
        let bytes = self.take(2)?;
        Ok(i16::from_be_bytes([bytes[0], bytes[1]]))
    }

    pub(crate) fn i32(&mut self) -> Result<i32, PgError> {
        let bytes = self.take(4)?;
        Ok(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub(crate) fn take(&mut self, len: usize) -> Result<&'a [u8], PgError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or_else(|| PgError::protocol("переполнение длины сообщения"))?;
        let value = self
            .data
            .get(self.position..end)
            .ok_or_else(|| PgError::protocol("неожиданный конец сообщения"))?;
        self.position = end;
        Ok(value)
    }

    pub(crate) fn rest(&mut self) -> &'a [u8] {
        let value = &self.data[self.position.min(self.data.len())..];
        self.position = self.data.len();
        value
    }

    pub(crate) fn string(&mut self) -> Result<&'a str, PgError> {
        let start = self.position;
        while self.position < self.data.len() {
            if self.data[self.position] == 0 {
                let slice = &self.data[start..self.position];
                self.position += 1;
                return std::str::from_utf8(slice)
                    .map_err(|_| PgError::protocol("строка не является UTF-8"));
            }
            self.position += 1;
        }
        Err(PgError::protocol("незавершённая строка"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_has_length_prefix_and_terminator() {
        let message = startup(&[("user", "alice"), ("database", "app")]).unwrap();
        assert_eq!(
            i32::from_be_bytes([message[0], message[1], message[2], message[3]]),
            message.len() as i32
        );
        assert_eq!(&message[4..8], &PROTOCOL_VERSION.to_be_bytes());
        assert_eq!(*message.last().unwrap_or(&1), 0);
    }

    #[test]
    fn reader_rejects_truncated_input() {
        let mut reader = Reader::new(&[0, 0, 1]);
        assert!(reader.i32().is_err());
    }

    #[test]
    fn cstr_rejects_nul() {
        let mut writer = Writer::new();
        assert!(writer.cstr("a\0b").is_err());
    }
}
