use crate::postgres::client::PgClient;
use crate::postgres::error::PgError;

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
