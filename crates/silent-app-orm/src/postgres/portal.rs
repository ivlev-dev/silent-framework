use std::collections::VecDeque;

use crate::postgres::binary::PgType;
use crate::postgres::client::PgClient;
use crate::postgres::error::PgError;
use crate::postgres::message::{self, BackendMessage, CopyDirection, FieldDescription, PgRow};
use crate::postgres::stream::{DEFAULT_MAX_ROW_BYTES, DEFAULT_MAX_TOTAL_BYTES};

pub const DEFAULT_BATCH_SIZE: usize = 100;

/// Поток строк с ограниченным размером батча. После каждого `Execute`
/// отправляется `Flush`: сервер отдаёт строки и `PortalSuspended`, не закрывая
/// portal. Только финальный `CommandComplete` завершается `Sync`.
pub struct PgPortalStream<'a> {
    client: &'a mut PgClient,
    fields: Vec<FieldDescription>,
    batch_size: i32,
    pending: VecDeque<PgRow>,
    command_tag: Option<String>,
    affected: u64,
    total_rows: u64,
    total_bytes: usize,
    max_row_bytes: usize,
    max_total_bytes: usize,
    max_total_rows: Option<u64>,
    suspended: bool,
    executing: bool,
    sync_sent: bool,
    finished: bool,
}

impl<'a> PgPortalStream<'a> {
    pub(crate) async fn start(client: &'a mut PgClient, batch_size: i32) -> Result<Self, PgError> {
        let mut stream = Self {
            client,
            fields: Vec::new(),
            batch_size,
            pending: VecDeque::new(),
            command_tag: None,
            affected: 0,
            total_rows: 0,
            total_bytes: 0,
            max_row_bytes: DEFAULT_MAX_ROW_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            max_total_rows: None,
            suspended: false,
            executing: true,
            sync_sent: false,
            finished: false,
        };
        stream.read_until_description().await?;
        Ok(stream)
    }

    pub fn batch_size(&self) -> usize {
        usize::try_from(self.batch_size).unwrap_or_default()
    }

    pub fn with_max_row_bytes(mut self, limit: usize) -> Self {
        self.max_row_bytes = limit;
        self
    }

    pub fn with_max_total_bytes(mut self, limit: usize) -> Self {
        self.max_total_bytes = limit;
        self
    }

    pub fn with_max_total_rows(mut self, limit: u64) -> Self {
        self.max_total_rows = Some(limit);
        self
    }

    pub fn columns(&self) -> &[FieldDescription] {
        &self.fields
    }

    pub fn column_types(&self) -> Vec<Option<PgType>> {
        self.fields.iter().map(FieldDescription::pg_type).collect()
    }

    /// Тег `CommandComplete`. Для portal, разбитого на батчи, счётчик в теге
    /// относится только к последнему `Execute` (поведение PostgreSQL).
    pub fn command_tag(&self) -> Option<&str> {
        self.command_tag.as_deref()
    }

    /// Число строк из `CommandComplete` последнего `Execute`.
    pub fn affected(&self) -> u64 {
        self.affected
    }

    /// Общее число строк, прочитанных из portal.
    pub fn total_rows(&self) -> u64 {
        self.total_rows
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Возвращает следующий батч строк. `None` означает, что portal завершён и
    /// `CommandComplete` уже получен.
    pub async fn next_batch(&mut self) -> Result<Option<Vec<PgRow>>, PgError> {
        if self.finished && self.pending.is_empty() {
            return Ok(None);
        }
        if self.pending.is_empty() {
            if self.suspended {
                let mut buffer = match message::execute("", self.batch_size) {
                    Ok(execute) => execute,
                    Err(error) => return Err(self.reject(error).await),
                };
                buffer.extend_from_slice(&message::flush_message());
                if let Err(error) = self.client.send(&buffer).await {
                    return Err(self.mark_fatal(error));
                }
                self.suspended = false;
                self.executing = true;
            }
            if self.executing {
                self.read_batch().await?;
            }
        }
        if self.pending.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.pending.drain(..).collect()))
    }

    /// Возвращает следующую строку, автоматически подкачивая батчи.
    pub async fn next_row(&mut self) -> Result<Option<PgRow>, PgError> {
        loop {
            if let Some(row) = self.pending.pop_front() {
                return Ok(Some(row));
            }
            if self.finished {
                return Ok(None);
            }
            if let Some(batch) = self.next_batch().await? {
                self.pending.extend(batch);
            }
        }
    }

    /// Дочитывает все батчи до `CommandComplete`/`ReadyForQuery`.
    pub async fn finish(&mut self) -> Result<(), PgError> {
        while self.next_batch().await?.is_some() {}
        Ok(())
    }

    /// Закрывает portal (`Close` + `Sync`) и освобождает соединение.
    pub async fn close(mut self) -> Result<(), PgError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        self.executing = false;
        self.pending.clear();
        let result = self.close_portal().await;
        self.client.set_stream_active(false);
        result
    }

    async fn read_batch(&mut self) -> Result<(), PgError> {
        let mut batch_rows = 0usize;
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
                if let Some(limit) = self.max_total_rows {
                    if self.total_rows >= limit {
                        if let Err(error) = self.client.discard_message_body(body_length).await {
                            return Err(self.mark_fatal(error));
                        }
                        let error = PgError::Conversion("поток строк превышает лимит строк");
                        return Err(self.reject(error).await);
                    }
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
                    self.total_rows = self.total_rows.saturating_add(1);
                    self.pending.push_back(row);
                    batch_rows += 1;
                }
                BackendMessage::PortalSuspended => {
                    if batch_rows == 0 {
                        let error = PgError::protocol("portal приостановлен без строк");
                        return Err(self.reject(error).await);
                    }
                    self.suspended = true;
                    self.executing = false;
                    return Ok(());
                }
                BackendMessage::CommandComplete(tag) => {
                    self.record_command(&tag);
                    self.send_sync().await?;
                }
                BackendMessage::EmptyQueryResponse => {
                    self.command_tag = Some(String::new());
                    self.send_sync().await?;
                }
                BackendMessage::ReadyForQuery(_) => {
                    self.finish_state();
                    return Ok(());
                }
                BackendMessage::ErrorResponse(server) => {
                    return Err(self.reject(PgError::Server(server)).await);
                }
                BackendMessage::CopyResponse { direction, .. } => {
                    let error = self.unsupported_copy(direction).await;
                    return Err(error);
                }
                BackendMessage::RowDescription(fields) => self.fields = fields,
                BackendMessage::ParseComplete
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
                BackendMessage::NoData => {
                    self.fields.clear();
                    return Ok(());
                }
                BackendMessage::CommandComplete(tag) => {
                    self.record_command(&tag);
                    self.send_sync().await?;
                }
                BackendMessage::EmptyQueryResponse => {
                    self.command_tag = Some(String::new());
                    self.send_sync().await?;
                }
                BackendMessage::ReadyForQuery(_) => {
                    self.finish_state();
                    return Ok(());
                }
                BackendMessage::ErrorResponse(server) => {
                    return Err(self.reject(PgError::Server(server)).await);
                }
                BackendMessage::CopyResponse { direction, .. } => {
                    let error = self.unsupported_copy(direction).await;
                    return Err(error);
                }
                BackendMessage::PortalSuspended | BackendMessage::DataRow(_) => {
                    let error = PgError::protocol("ответ portal до RowDescription");
                    return Err(self.reject(error).await);
                }
                BackendMessage::ParseComplete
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

    async fn send_sync(&mut self) -> Result<(), PgError> {
        self.executing = false;
        if let Err(error) = self.client.send(&message::sync_message()).await {
            return Err(self.mark_fatal(error));
        }
        self.sync_sent = true;
        self.client.set_portal_active(false);
        Ok(())
    }

    async fn close_portal(&mut self) -> Result<(), PgError> {
        let mut buffer = match message::close_portal("") {
            Ok(buffer) => buffer,
            Err(error) => return Err(self.reject(error).await),
        };
        buffer.extend_from_slice(&message::sync_message());
        if let Err(error) = self.client.send(&buffer).await {
            return Err(self.mark_fatal(error));
        }
        self.sync_sent = true;
        self.client.set_portal_active(false);
        match self.client.drain_until_ready().await {
            Ok(Some(server)) => Err(PgError::Server(server)),
            Ok(None) => Ok(()),
            Err(error) => {
                self.client.set_broken(true);
                Err(error)
            }
        }
    }

    async fn unsupported_copy(&mut self, direction: CopyDirection) -> PgError {
        if direction == CopyDirection::In {
            if let Ok(fail) = message::copy_fail("portal не поддерживает COPY FROM STDIN")
            {
                if let Err(error) = self.client.send(&fail).await {
                    return self.mark_fatal(error);
                }
            }
        }
        let feature = match direction {
            CopyDirection::In => "COPY FROM STDIN в portal",
            CopyDirection::Out => "COPY TO STDOUT в portal",
            CopyDirection::Both => "COPY BOTH в portal",
        };
        self.reject(PgError::Unsupported(feature)).await
    }

    async fn reject(&mut self, error: PgError) -> PgError {
        self.finished = true;
        self.executing = false;
        self.pending.clear();
        self.client.set_stream_active(false);
        if !self.sync_sent {
            if self.client.send(&message::sync_message()).await.is_err() {
                self.client.set_portal_active(false);
                self.client.set_broken(true);
                return error;
            }
            self.sync_sent = true;
        }
        let drain = self.client.drain_until_ready().await;
        self.client.set_portal_active(false);
        match drain {
            Ok(_) => error,
            Err(error) => {
                self.client.set_broken(true);
                error
            }
        }
    }

    fn mark_fatal(&mut self, error: PgError) -> PgError {
        self.finished = true;
        self.executing = false;
        self.pending.clear();
        self.client.set_stream_active(false);
        self.client.set_portal_active(false);
        self.client.set_broken(true);
        error
    }

    fn finish_state(&mut self) {
        self.finished = true;
        self.executing = false;
        self.client.set_stream_active(false);
        self.client.set_portal_active(false);
    }

    fn record_command(&mut self, tag: &str) {
        self.affected = message::command_affected(tag);
        self.command_tag = Some(tag.to_owned());
    }
}

impl Drop for PgPortalStream<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.client.set_stream_active(true);
            self.client.set_portal_active(true);
        }
    }
}

impl std::fmt::Debug for PgPortalStream<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgPortalStream")
            .field("columns", &self.fields.len())
            .field("batch_size", &self.batch_size)
            .field("total_rows", &self.total_rows)
            .field("finished", &self.finished)
            .field("command_tag", &self.command_tag)
            .finish()
    }
}
