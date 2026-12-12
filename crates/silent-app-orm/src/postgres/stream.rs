use crate::postgres::binary::PgType;
use crate::postgres::client::PgClient;
use crate::postgres::error::PgError;
use crate::postgres::message::{self, BackendMessage, CopyDirection, FieldDescription, PgRow};

pub const DEFAULT_MAX_ROW_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;

pub struct PgRowStream<'a> {
    client: &'a mut PgClient,
    fields: Vec<FieldDescription>,
    command_tag: Option<String>,
    affected: u64,
    total_bytes: usize,
    max_row_bytes: usize,
    max_total_bytes: usize,
    finished: bool,
}

impl<'a> PgRowStream<'a> {
    pub(crate) async fn start(client: &'a mut PgClient) -> Result<Self, PgError> {
        let mut stream = Self {
            client,
            fields: Vec::new(),
            command_tag: None,
            affected: 0,
            total_bytes: 0,
            max_row_bytes: DEFAULT_MAX_ROW_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            finished: false,
        };
        match stream.read_until_description().await {
            Ok(()) => Ok(stream),
            Err(error) => Err(error),
        }
    }

    pub fn with_max_row_bytes(mut self, limit: usize) -> Self {
        self.max_row_bytes = limit;
        self
    }

    pub fn with_max_total_bytes(mut self, limit: usize) -> Self {
        self.max_total_bytes = limit;
        self
    }

    pub fn columns(&self) -> &[FieldDescription] {
        &self.fields
    }

    pub fn column_types(&self) -> Vec<Option<PgType>> {
        self.fields.iter().map(FieldDescription::pg_type).collect()
    }

    pub fn command_tag(&self) -> Option<&str> {
        self.command_tag.as_deref()
    }

    pub fn affected(&self) -> u64 {
        self.affected
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub async fn next_row(&mut self) -> Result<Option<PgRow>, PgError> {
        if self.finished {
            return Ok(None);
        }
        loop {
            let (tag, body_length) = match self.client.read_message_header().await {
                Ok(header) => header,
                Err(error) => return Err(self.mark_fatal(error)),
            };
            if tag == b'D' {
                if body_length > self.max_row_bytes {
                    if let Err(error) = self.client.discard_message_body(body_length).await {
                        return Err(self.mark_fatal(error));
                    }
                    let error = PgError::Conversion("строка превышает лимит размера");
                    return Err(self.reject(error).await);
                }
                let next_total = self
                    .total_bytes
                    .saturating_add(body_length)
                    .saturating_add(5);
                if next_total > self.max_total_bytes {
                    if let Err(error) = self.client.discard_message_body(body_length).await {
                        return Err(self.mark_fatal(error));
                    }
                    let error = PgError::Conversion("поток строк превышает общий лимит");
                    return Err(self.reject(error).await);
                }
            }
            let body = match self.client.read_message_body(body_length).await {
                Ok(body) => body,
                Err(error) => return Err(self.mark_fatal(error)),
            };
            let message = match BackendMessage::parse(tag, &body) {
                Ok(message) => message,
                Err(error) => return Err(self.reject(error).await),
            };
            self.client.absorb_async(&message);
            match message {
                BackendMessage::DataRow(row) => {
                    self.total_bytes = self
                        .total_bytes
                        .saturating_add(body_length)
                        .saturating_add(5);
                    return Ok(Some(row));
                }
                BackendMessage::CommandComplete(tag) => self.record_command(&tag),
                BackendMessage::ReadyForQuery(_) => {
                    self.finish();
                    return Ok(None);
                }
                BackendMessage::ErrorResponse(server) => {
                    return Err(self.reject(PgError::Server(server)).await);
                }
                BackendMessage::PortalSuspended => {
                    let error = PgError::Unsupported("portal suspend в stream");
                    return Err(self.reject(error).await);
                }
                BackendMessage::CopyResponse { direction, .. } => {
                    let error = self.unsupported_copy(direction).await;
                    return Err(error);
                }
                BackendMessage::RowDescription(fields) => self.fields = fields,
                BackendMessage::EmptyQueryResponse
                | BackendMessage::ParseComplete
                | BackendMessage::BindComplete
                | BackendMessage::CloseComplete
                | BackendMessage::NoData
                | BackendMessage::ParameterDescription(_)
                | BackendMessage::ParameterStatus { .. }
                | BackendMessage::NoticeResponse(_)
                | BackendMessage::Notification { .. }
                | BackendMessage::BackendKeyData { .. }
                | BackendMessage::CopyData(_)
                | BackendMessage::CopyDone
                | BackendMessage::Unknown(_) => {}
                BackendMessage::Authentication(_) => {
                    let error = PgError::protocol("аутентификация после установления сессии");
                    return Err(self.reject(error).await);
                }
            }
        }
    }

    pub async fn close(mut self) -> Result<(), PgError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.client.set_stream_active(false);
        match self.client.drain_until_ready().await {
            Ok(Some(server)) => Err(PgError::Server(server)),
            Ok(None) => Ok(()),
            Err(error) => {
                self.client.set_broken(true);
                Err(error)
            }
        }
    }

    async fn read_until_description(&mut self) -> Result<(), PgError> {
        loop {
            let message = match self.client.read_message().await {
                Ok(message) => message,
                Err(error) => return Err(self.mark_fatal(error)),
            };
            self.client.absorb_async(&message);
            match message {
                BackendMessage::RowDescription(fields) => {
                    self.fields = fields;
                    return Ok(());
                }
                BackendMessage::CommandComplete(tag) => self.record_command(&tag),
                BackendMessage::ReadyForQuery(_) => {
                    self.finish();
                    return Ok(());
                }
                BackendMessage::ErrorResponse(server) => {
                    return Err(self.reject(PgError::Server(server)).await);
                }
                BackendMessage::CopyResponse { direction, .. } => {
                    return Err(self.unsupported_copy(direction).await);
                }
                BackendMessage::PortalSuspended => {
                    let error = PgError::Unsupported("portal suspend в stream");
                    return Err(self.reject(error).await);
                }
                BackendMessage::DataRow(_) => {
                    let error = PgError::protocol("DataRow до RowDescription");
                    return Err(self.reject(error).await);
                }
                BackendMessage::EmptyQueryResponse
                | BackendMessage::NoData
                | BackendMessage::ParseComplete
                | BackendMessage::BindComplete
                | BackendMessage::CloseComplete
                | BackendMessage::ParameterDescription(_)
                | BackendMessage::ParameterStatus { .. }
                | BackendMessage::NoticeResponse(_)
                | BackendMessage::Notification { .. }
                | BackendMessage::BackendKeyData { .. }
                | BackendMessage::CopyData(_)
                | BackendMessage::CopyDone
                | BackendMessage::Unknown(_) => {}
                BackendMessage::Authentication(_) => {
                    let error = PgError::protocol("аутентификация после установления сессии");
                    return Err(self.reject(error).await);
                }
            }
        }
    }

    async fn unsupported_copy(&mut self, direction: CopyDirection) -> PgError {
        if direction == CopyDirection::In {
            match message::copy_fail("stream не поддерживает COPY FROM STDIN") {
                Ok(fail) => {
                    if let Err(error) = self.client.send(&fail).await {
                        return self.mark_fatal(error);
                    }
                }
                Err(error) => return self.mark_fatal(error),
            }
        }
        let feature = match direction {
            CopyDirection::In => "COPY FROM STDIN в stream",
            CopyDirection::Out => "COPY TO STDOUT в stream",
            CopyDirection::Both => "COPY BOTH в stream",
        };
        self.reject(PgError::Unsupported(feature)).await
    }

    async fn reject(&mut self, error: PgError) -> PgError {
        self.finished = true;
        self.client.set_stream_active(false);
        match self.client.drain_until_ready().await {
            Ok(_) => error,
            Err(drain) => {
                self.client.set_broken(true);
                drain
            }
        }
    }

    fn mark_fatal(&mut self, error: PgError) -> PgError {
        self.finished = true;
        self.client.set_stream_active(false);
        self.client.set_broken(true);
        error
    }

    fn finish(&mut self) {
        self.finished = true;
        self.client.set_stream_active(false);
    }

    fn record_command(&mut self, tag: &str) {
        self.affected = message::command_affected(tag);
        self.command_tag = Some(tag.to_owned());
    }
}

impl Drop for PgRowStream<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.client.set_stream_active(true);
        }
    }
}

impl std::fmt::Debug for PgRowStream<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgRowStream")
            .field("columns", &self.fields.len())
            .field("finished", &self.finished)
            .field("command_tag", &self.command_tag)
            .finish()
    }
}
