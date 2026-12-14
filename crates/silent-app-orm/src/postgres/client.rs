use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use silent_io::{Shutdown, TcpStream};
use silent_tls::TlsConnector;

use crate::postgres::auth::{md5_password, ScramClient};
use crate::postgres::codec;
use crate::postgres::config::{PgConfig, SslMode};
use crate::postgres::copy::{binary_header, CopyIn, CopyInBinary, CopyOut, CopyOutBinary};
use crate::postgres::error::{PgError, PgServerError, SqlState};
use crate::postgres::message::{
    self, AuthenticationRequest, BackendMessage, CopyDirection, Notification, PgValue, QueryResult,
    TxStatus, MAX_CHANNEL_NAME, MAX_NOTIFICATION_PAYLOAD,
};
use crate::postgres::param::PgParam;
use crate::postgres::portal::PgPortalStream;
use crate::postgres::stream::PgRowStream;
use crate::postgres::transport::{self, PgTransport};

const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024;
const MAX_COPY_CHUNK_SIZE: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum CopyState {
    #[default]
    None,
    In,
    Out,
}

pub struct PgClient {
    transport: PgTransport,
    address: SocketAddr,
    config: PgConfig,
    read_buffer: Vec<u8>,
    read_position: usize,
    parameters: HashMap<String, String>,
    backend_key: Option<(i32, i32)>,
    transaction: TxStatus,
    copy_state: CopyState,
    pending_notifications: VecDeque<Notification>,
    pub(crate) pending_advisory_unlocks: VecDeque<i64>,
    stream_active: bool,
    portal_active: bool,
    broken: bool,
    transaction_depth: usize,
    pending_rollback: bool,
}

impl PgClient {
    pub async fn connect(mut config: PgConfig) -> Result<Self, PgError> {
        config.sslmode = config.effective_sslmode();
        let tls = transport::build_tls(&config).await?;
        Self::connect_with(config, tls).await
    }

    pub(crate) async fn connect_with(
        config: PgConfig,
        tls: Option<Arc<TlsConnector>>,
    ) -> Result<Self, PgError> {
        let address = config.resolve_async().await?;
        let stream = match config.connect_timeout {
            Some(limit) => TcpStream::connect_timeout(address, limit).await,
            None => TcpStream::connect(address).await,
        }
        .map_err(PgError::Io)?;
        let transport = Box::pin(open_transport(stream, &config, tls)).await?;
        let mut client = Self {
            transport,
            address,
            config,
            read_buffer: Vec::new(),
            read_position: 0,
            parameters: HashMap::new(),
            backend_key: None,
            transaction: TxStatus::Idle,
            copy_state: CopyState::None,
            pending_notifications: VecDeque::new(),
            pending_advisory_unlocks: VecDeque::new(),
            stream_active: false,
            portal_active: false,
            broken: false,
            transaction_depth: 0,
            pending_rollback: false,
        };
        match client.config.startup_timeout {
            Some(limit) => match silent_io::timeout(limit, Box::pin(client.startup())).await {
                Ok(result) => result?,
                Err(silent_io::Error::TimedOut) => return Err(PgError::Timeout),
                Err(error) => return Err(PgError::Io(error)),
            },
            None => Box::pin(client.startup()).await?,
        }
        Ok(client)
    }

    async fn startup(&mut self) -> Result<(), PgError> {
        let options = self
            .config
            .statement_timeout
            .map(|limit| format!("-c statement_timeout={}", limit.as_millis().max(1)));
        let mut params = vec![
            ("user", self.config.user.as_str()),
            ("database", self.config.database.as_str()),
            ("client_encoding", "UTF8"),
            ("application_name", self.config.application_name.as_str()),
        ];
        if let Some(options) = options.as_deref() {
            params.push(("options", options));
        }
        let startup = codec::startup(&params)?;
        self.send(&startup).await?;
        self.authenticate().await
    }

    async fn authenticate(&mut self) -> Result<(), PgError> {
        let mut scram: Option<ScramClient> = None;
        let mut authenticated = false;
        loop {
            match self.read_message().await? {
                BackendMessage::Authentication(request) => match request {
                    AuthenticationRequest::Ok => authenticated = true,
                    AuthenticationRequest::CleartextPassword => {
                        if !self.config.allow_legacy_auth {
                            return Err(PgError::Authentication(
                                "сервер запросил cleartext-пароль; включите allow_legacy_auth"
                                    .to_owned(),
                            ));
                        }
                        let password = self.password()?.to_owned();
                        self.send(&message::password_message(&password)?).await?;
                    }
                    AuthenticationRequest::Md5Password(_) if !self.config.allow_legacy_auth => {
                        return Err(PgError::Authentication(
                            "сервер запросил md5-аутентификацию; включите allow_legacy_auth"
                                .to_owned(),
                        ));
                    }
                    AuthenticationRequest::Md5Password(salt) => {
                        let user = self.config.user.clone();
                        let password = self.password()?.to_owned();
                        let hash = md5_password(&user, &password, salt);
                        self.send(&message::password_message(&hash)?).await?;
                    }
                    AuthenticationRequest::Sasl(mechanisms) => {
                        if !mechanisms.iter().any(|item| item == "SCRAM-SHA-256") {
                            return Err(PgError::Unsupported("механизм SASL"));
                        }
                        let password = self.password()?.to_owned();
                        let (client, initial) = ScramClient::start(&password)?;
                        scram = Some(client);
                        self.send(&message::sasl_initial("SCRAM-SHA-256", &initial)?)
                            .await?;
                    }
                    AuthenticationRequest::SaslContinue(data) => {
                        let client = scram.as_mut().ok_or_else(|| {
                            PgError::Authentication("SCRAM: продолжение без начала".to_owned())
                        })?;
                        let response = client.finish(&data)?;
                        self.send(&message::sasl_response(&response)).await?;
                    }
                    AuthenticationRequest::SaslFinal(data) => {
                        let client = scram.as_ref().ok_or_else(|| {
                            PgError::Authentication("SCRAM: финал без начала".to_owned())
                        })?;
                        client.verify(&data)?;
                    }
                    AuthenticationRequest::Other(code) => {
                        let _ = code;
                        return Err(PgError::Unsupported("метод аутентификации"));
                    }
                },
                BackendMessage::ParameterStatus { name, value } => {
                    self.parameters.insert(name, value);
                }
                BackendMessage::BackendKeyData {
                    process_id,
                    secret_key,
                } => self.backend_key = Some((process_id, secret_key)),
                BackendMessage::NoticeResponse(_) => {}
                BackendMessage::ErrorResponse(error) => return Err(PgError::Server(error)),
                BackendMessage::ReadyForQuery(status) => {
                    self.transaction = status;
                    if authenticated {
                        return Ok(());
                    }
                    return Err(PgError::Authentication(
                        "сервер не подтвердил вход".to_owned(),
                    ));
                }
                other => {
                    return Err(PgError::protocol(format!(
                        "неожиданное сообщение при аутентификации: {other:?}"
                    )))
                }
            }
        }
    }

    pub async fn simple_query(&mut self, sql: &str) -> Result<QueryResult, PgError> {
        self.ready_for_command().await?;
        self.send(&message::simple_query(sql)?).await?;
        Box::pin(self.collect_results()).await
    }

    pub async fn query_params(
        &mut self,
        sql: &str,
        parameters: &[PgValue],
    ) -> Result<QueryResult, PgError> {
        self.ready_for_command().await?;
        let mut buffer = Vec::new();
        let oids = vec![0u32; parameters.len()];
        buffer.extend_from_slice(&message::parse_statement("", sql, &oids)?);
        buffer.extend_from_slice(&message::bind("", "", parameters)?);
        buffer.extend_from_slice(&message::describe_portal("")?);
        buffer.extend_from_slice(&message::execute("", 0)?);
        buffer.extend_from_slice(&message::sync_message());
        self.send(&buffer).await?;
        self.collect_results().await
    }

    /// Запрашивает все колонки в бинарном формате. Декодирование выполняется
    /// методами `PgRow::get_binary_*` и `PgRow::get_binary`. Параметры
    /// по-прежнему кодируются в text: binary-параметры не поддерживаются.
    pub async fn query_binary(
        &mut self,
        sql: &str,
        parameters: &[PgValue],
    ) -> Result<QueryResult, PgError> {
        self.query_with_result_formats(sql, parameters, &[1]).await
    }

    /// `result_formats`: 0 — text, 1 — binary. Пустой срез означает text для
    /// всех колонок, один код применяется ко всем колонкам.
    pub async fn query_with_result_formats(
        &mut self,
        sql: &str,
        parameters: &[PgValue],
        result_formats: &[i16],
    ) -> Result<QueryResult, PgError> {
        self.ready_for_command().await?;
        validate_result_formats(result_formats)?;
        let mut buffer = Vec::new();
        let oids = vec![0u32; parameters.len()];
        buffer.extend_from_slice(&message::parse_statement("", sql, &oids)?);
        buffer.extend_from_slice(&message::bind_with_formats(
            "",
            "",
            parameters,
            &[],
            result_formats,
        )?);
        buffer.extend_from_slice(&message::describe_portal("")?);
        buffer.extend_from_slice(&message::execute("", 0)?);
        buffer.extend_from_slice(&message::sync_message());
        self.send(&buffer).await?;
        self.collect_results().await
    }

    /// Выполняет запрос с параметрами в text или binary формате и бинарными
    /// результатами. OID параметра задаётся в `PgParam`.
    pub async fn query_params_binary(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
    ) -> Result<QueryResult, PgError> {
        self.query_params_with_formats(sql, parameters, &[1]).await
    }

    /// `result_formats` управляет форматом колонок результата.
    pub async fn query_params_with_formats(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        result_formats: &[i16],
    ) -> Result<QueryResult, PgError> {
        self.ready_for_command().await?;
        validate_result_formats(result_formats)?;
        let oids = message::parameter_oids(parameters);
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&message::parse_statement("", sql, &oids)?);
        buffer.extend_from_slice(&message::bind_params("", "", parameters, result_formats)?);
        buffer.extend_from_slice(&message::describe_portal("")?);
        buffer.extend_from_slice(&message::execute("", 0)?);
        buffer.extend_from_slice(&message::sync_message());
        self.send(&buffer).await?;
        self.collect_results().await
    }

    pub async fn execute_binary(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
    ) -> Result<u64, PgError> {
        Ok(self.query_params_binary(sql, parameters).await?.affected)
    }

    /// Запускает поток строк в бинарном формате. Строки читаются по одной,
    /// весь результат в память не собирается.
    pub async fn query_stream(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
    ) -> Result<PgRowStream<'_>, PgError> {
        self.query_stream_with_formats(sql, parameters, &[1]).await
    }

    pub async fn query_stream_text(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
    ) -> Result<PgRowStream<'_>, PgError> {
        self.query_stream_with_formats(sql, parameters, &[0]).await
    }

    pub async fn query_stream_with_formats(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        result_formats: &[i16],
    ) -> Result<PgRowStream<'_>, PgError> {
        self.ready_for_command().await?;
        validate_result_formats(result_formats)?;
        let oids = message::parameter_oids(parameters);
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&message::parse_statement("", sql, &oids)?);
        buffer.extend_from_slice(&message::bind_params("", "", parameters, result_formats)?);
        buffer.extend_from_slice(&message::describe_portal("")?);
        buffer.extend_from_slice(&message::execute("", 0)?);
        buffer.extend_from_slice(&message::sync_message());
        self.send(&buffer).await?;
        self.stream_active = true;
        PgRowStream::start(self).await
    }

    pub async fn execute(&mut self, sql: &str, parameters: &[PgValue]) -> Result<u64, PgError> {
        Ok(self.query_params(sql, parameters).await?.affected)
    }

    /// Запускает portal с ограничением `batch_size` строк на один `Execute`.
    /// Результат приходит в бинарном формате.
    pub async fn query_portal(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        batch_size: usize,
    ) -> Result<PgPortalStream<'_>, PgError> {
        self.query_portal_with_formats(sql, parameters, batch_size, &[1])
            .await
    }

    pub async fn query_portal_text(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        batch_size: usize,
    ) -> Result<PgPortalStream<'_>, PgError> {
        self.query_portal_with_formats(sql, parameters, batch_size, &[0])
            .await
    }

    pub async fn query_portal_with_formats(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        batch_size: usize,
        result_formats: &[i16],
    ) -> Result<PgPortalStream<'_>, PgError> {
        if batch_size == 0 {
            return Err(PgError::Config("размер батча должен быть больше нуля"));
        }
        let batch =
            i32::try_from(batch_size).map_err(|_| PgError::Config("размер батча превышает i32"))?;
        self.ready_for_command().await?;
        validate_result_formats(result_formats)?;
        let oids = message::parameter_oids(parameters);
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&message::parse_statement("", sql, &oids)?);
        buffer.extend_from_slice(&message::bind_params("", "", parameters, result_formats)?);
        buffer.extend_from_slice(&message::describe_portal("")?);
        buffer.extend_from_slice(&message::execute("", batch)?);
        buffer.extend_from_slice(&message::flush_message());
        self.send(&buffer).await?;
        self.stream_active = true;
        self.portal_active = true;
        PgPortalStream::start(self, batch).await
    }

    pub async fn prepare(
        &mut self,
        name: &str,
        sql: &str,
        parameter_oids: &[u32],
    ) -> Result<(), PgError> {
        self.ready_for_command().await?;
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&message::parse_statement(name, sql, parameter_oids)?);
        buffer.extend_from_slice(&message::sync_message());
        self.send(&buffer).await?;
        self.collect_results().await.map(|_| ())
    }

    pub async fn query_prepared(
        &mut self,
        name: &str,
        parameters: &[PgValue],
    ) -> Result<QueryResult, PgError> {
        self.ready_for_command().await?;
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&message::bind("", name, parameters)?);
        buffer.extend_from_slice(&message::describe_portal("")?);
        buffer.extend_from_slice(&message::execute("", 0)?);
        buffer.extend_from_slice(&message::sync_message());
        self.send(&buffer).await?;
        self.collect_results().await
    }

    pub async fn copy_in(&mut self, sql: &str) -> Result<CopyIn<'_>, PgError> {
        self.begin_copy_in(sql, false).await?;
        Ok(CopyIn::new(self))
    }

    /// Открывает `COPY ... FROM STDIN WITH (FORMAT binary)`. Заголовок формата
    /// отправляется сразу после `CopyInResponse`.
    pub async fn copy_in_binary(&mut self, sql: &str) -> Result<CopyInBinary<'_>, PgError> {
        self.begin_copy_in(sql, true).await?;
        Ok(CopyInBinary::new(self))
    }

    pub async fn copy_out(&mut self, sql: &str) -> Result<CopyOut<'_>, PgError> {
        self.begin_copy_out(sql, false).await?;
        Ok(CopyOut::new(self))
    }

    /// Открывает `COPY ... TO STDOUT (FORMAT binary)` и проверяет заголовок.
    pub async fn copy_out_binary(&mut self, sql: &str) -> Result<CopyOutBinary<'_>, PgError> {
        self.begin_copy_out(sql, true).await?;
        CopyOutBinary::start(self).await
    }

    /// Возвращает соединение в рабочее состояние после незавершённой COPY.
    pub async fn recover_copy(&mut self) -> Result<(), PgError> {
        match self.copy_state {
            CopyState::None => Ok(()),
            CopyState::In => {
                self.send(&message::copy_fail("сеанс COPY прерван клиентом")?)
                    .await?;
                let _ = self.drain_until_ready().await?;
                self.copy_state = CopyState::None;
                Ok(())
            }
            CopyState::Out => {
                let _ = self.drain_until_ready().await?;
                self.copy_state = CopyState::None;
                Ok(())
            }
        }
    }

    /// Возвращает соединение в рабочее состояние после прерванного stream или
    /// portal. Для приостановленного portal сначала отправляется `Sync`, чтобы
    /// сервер завершил неявную транзакцию и прислал `ReadyForQuery`.
    pub async fn recover(&mut self) -> Result<(), PgError> {
        if self.broken {
            return Err(PgError::protocol("соединение помечено как повреждённое"));
        }
        self.flush_pending_transaction_rollback().await?;
        if !self.stream_active && !self.portal_active {
            return Ok(());
        }
        if self.portal_active {
            match self.send(&message::sync_message()).await {
                Ok(()) => self.portal_active = false,
                Err(error) => {
                    self.stream_active = false;
                    self.broken = true;
                    return Err(error);
                }
            }
        }
        let result = self.drain_until_ready().await;
        self.stream_active = false;
        match result {
            Ok(Some(server)) => Err(PgError::Server(server)),
            Ok(None) => Ok(()),
            Err(error) => {
                self.broken = true;
                Err(error)
            }
        }
    }

    pub async fn listen(&mut self, channel: &str) -> Result<(), PgError> {
        validate_channel(channel)?;
        let sql = format!("LISTEN \"{channel}\"");
        self.simple_query(&sql).await.map(|_| ())
    }

    pub async fn unlisten(&mut self, channel: &str) -> Result<(), PgError> {
        validate_channel(channel)?;
        let sql = format!("UNLISTEN \"{channel}\"");
        self.simple_query(&sql).await.map(|_| ())
    }

    pub async fn unlisten_all(&mut self) -> Result<(), PgError> {
        self.simple_query("UNLISTEN *").await.map(|_| ())
    }

    pub async fn notify(&mut self, channel: &str, payload: &str) -> Result<(), PgError> {
        validate_channel(channel)?;
        validate_payload(payload)?;
        self.query_params(
            "SELECT pg_notify($1, $2)",
            &[
                PgValue::Text(channel.to_owned()),
                PgValue::Text(payload.to_owned()),
            ],
        )
        .await
        .map(|_| ())
    }

    /// Polling-модель: фоновых задач нет, уведомления читаются только при
    /// вызове этого метода. `Ok(None)` означает истечение таймаута.
    pub async fn next_notification(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<Notification>, PgError> {
        self.ready_for_command().await?;
        match timeout {
            Some(duration) => match silent_io::timeout(duration, self.read_notification()).await {
                Ok(result) => result.map(Some),
                Err(silent_io::Error::TimedOut) => Ok(None),
                Err(error) => Err(PgError::Io(error)),
            },
            None => self.read_notification().await.map(Some),
        }
    }

    /// Забирает уведомление, уже разобранное во время предыдущей команды, без
    /// чтения из сокета.
    pub fn poll_notification(&mut self) -> Option<Notification> {
        self.pending_notifications.pop_front()
    }

    pub fn pending_notification_count(&self) -> usize {
        self.pending_notifications.len()
    }

    /// Отправляет CancelRequest по отдельному незашифрованному соединению.
    /// Протокол Postgres не предусматривает TLS для CancelRequest: libpq
    /// также открывает для отмены обычное TCP-соединение, даже если основная
    /// сессия защищена TLS.
    pub async fn cancel(&self) -> Result<(), PgError> {
        let token = self
            .cancel_token()
            .ok_or(PgError::Unsupported("CancelRequest без BackendKeyData"))?;
        token.cancel().await
    }

    /// Токен отмены можно сохранить до запуска stream и вызвать из другого
    /// соединения или задачи, пока основной клиент занят чтением строк.
    pub fn cancel_token(&self) -> Option<CancelToken> {
        let (process_id, secret_key) = self.backend_key?;
        Some(CancelToken {
            address: self.address,
            process_id,
            secret_key,
        })
    }

    pub async fn terminate(mut self) -> Result<(), PgError> {
        self.send(&message::terminate_message()).await?;
        self.transport.close().await;
        Ok(())
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn config(&self) -> &PgConfig {
        &self.config
    }

    pub fn transaction_status(&self) -> TxStatus {
        self.transaction
    }

    pub fn backend_key(&self) -> Option<(i32, i32)> {
        self.backend_key
    }

    pub fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters.get(name).map(String::as_str)
    }

    pub fn parameters(&self) -> &HashMap<String, String> {
        &self.parameters
    }

    pub fn sql_state(&self, error: &PgError) -> Option<SqlState> {
        error.sql_state()
    }

    fn ensure_ready(&self) -> Result<(), PgError> {
        if self.broken {
            return Err(PgError::protocol("соединение помечено как повреждённое"));
        }
        if self.stream_active || self.portal_active {
            return Err(PgError::protocol(
                "соединение занято активным stream: закройте поток или вызовите recover()",
            ));
        }
        if self.copy_state == CopyState::None {
            Ok(())
        } else {
            Err(PgError::protocol(
                "соединение занято незавершённой операцией COPY",
            ))
        }
    }

    async fn ready_for_command(&mut self) -> Result<(), PgError> {
        self.ensure_ready()?;
        self.flush_pending_transaction_rollback().await?;
        self.flush_pending_advisory_unlocks().await
    }

    async fn flush_pending_transaction_rollback(&mut self) -> Result<(), PgError> {
        if !self.pending_rollback {
            return Ok(());
        }
        self.pending_rollback = false;
        self.transaction_depth = 0;
        let message = message::simple_query("ROLLBACK")?;
        if let Err(error) = self.send(&message).await {
            self.broken = true;
            return Err(error);
        }
        match self.drain_until_ready().await {
            Ok(_) => Ok(()),
            Err(error) => {
                self.broken = true;
                Err(error)
            }
        }
    }

    async fn flush_pending_advisory_unlocks(&mut self) -> Result<(), PgError> {
        if self.pending_advisory_unlocks.is_empty() {
            return Ok(());
        }
        let keys: Vec<i64> = self.pending_advisory_unlocks.drain(..).collect();
        for key in keys {
            let mut buffer = Vec::new();
            buffer.extend_from_slice(&message::parse_statement(
                "",
                "SELECT pg_advisory_unlock($1)",
                &[0],
            )?);
            buffer.extend_from_slice(&message::bind("", "", &[PgValue::Int(key)])?);
            buffer.extend_from_slice(&message::describe_portal("")?);
            buffer.extend_from_slice(&message::execute("", 0)?);
            buffer.extend_from_slice(&message::sync_message());
            self.send(&buffer).await?;
            self.collect_results().await?;
        }
        Ok(())
    }

    async fn begin_copy_in(&mut self, sql: &str, binary: bool) -> Result<(), PgError> {
        self.ready_for_command().await?;
        self.send(&message::simple_query(sql)?).await?;
        loop {
            match self.read_message().await? {
                BackendMessage::CopyResponse {
                    direction: CopyDirection::In,
                    format,
                    ..
                } => {
                    let expected = if binary { 1 } else { 0 };
                    if format != expected {
                        self.copy_state = CopyState::In;
                        let reason = if binary {
                            "SQL не задаёт FORMAT binary"
                        } else {
                            "binary COPY не поддерживается"
                        };
                        let _ = self.send(&message::copy_fail(reason)?).await;
                        let _ = self.drain_until_ready().await;
                        self.copy_state = CopyState::None;
                        return Err(if binary {
                            PgError::Config("COPY FROM STDIN указан без FORMAT binary")
                        } else {
                            PgError::Unsupported("binary COPY FROM STDIN")
                        });
                    }
                    self.copy_state = CopyState::In;
                    if binary {
                        let header = binary_header();
                        self.send(&message::copy_data(&header)).await?;
                    }
                    return Ok(());
                }
                BackendMessage::CopyResponse { direction, .. } => {
                    self.copy_state = CopyState::In;
                    let _ = self
                        .send(&message::copy_fail("неподдерживаемое направление COPY")?)
                        .await;
                    let _ = self.drain_until_ready().await;
                    self.copy_state = CopyState::None;
                    return Err(copy_direction_error(&direction));
                }
                BackendMessage::ErrorResponse(server) => {
                    let _ = self.drain_until_ready().await;
                    return Err(PgError::Server(server));
                }
                BackendMessage::ParameterStatus { name, value } => {
                    self.parameters.insert(name, value);
                }
                BackendMessage::NoticeResponse(_) => {}
                BackendMessage::Notification {
                    process_id,
                    channel,
                    payload,
                } => self.pending_notifications.push_back(Notification {
                    process_id,
                    channel,
                    payload,
                }),
                _ => {
                    return Err(PgError::protocol(
                        "неожиданное сообщение перед COPY FROM STDIN",
                    ));
                }
            }
        }
    }

    pub(crate) async fn copy_in_write(&mut self, data: &[u8]) -> Result<(), PgError> {
        if self.copy_state != CopyState::In {
            return Err(PgError::protocol("нет активной COPY FROM STDIN"));
        }
        self.send(&message::copy_data(data)).await
    }

    pub(crate) async fn copy_in_finish(&mut self) -> Result<u64, PgError> {
        if self.copy_state != CopyState::In {
            return Err(PgError::protocol("нет активной COPY FROM STDIN"));
        }
        self.send(&message::copy_done()).await?;
        let mut affected = 0u64;
        let mut error = None;
        loop {
            match self.read_message().await? {
                BackendMessage::CommandComplete(tag) => {
                    affected = message::command_affected(&tag);
                }
                BackendMessage::ErrorResponse(server) => error = Some(PgError::Server(server)),
                BackendMessage::ParameterStatus { name, value } => {
                    self.parameters.insert(name, value);
                }
                BackendMessage::NoticeResponse(_) => {}
                BackendMessage::Notification {
                    process_id,
                    channel,
                    payload,
                } => self.pending_notifications.push_back(Notification {
                    process_id,
                    channel,
                    payload,
                }),
                BackendMessage::CopyData(_) | BackendMessage::CopyDone => {}
                BackendMessage::ReadyForQuery(status) => {
                    self.transaction = status;
                    self.copy_state = CopyState::None;
                    break;
                }
                _ => {
                    return Err(PgError::protocol(
                        "неожиданное сообщение при завершении COPY FROM STDIN",
                    ));
                }
            }
        }
        match error {
            Some(error) => Err(error),
            None => Ok(affected),
        }
    }

    pub(crate) async fn copy_in_abort(&mut self) -> Result<(), PgError> {
        if self.copy_state == CopyState::None {
            return Ok(());
        }
        if self.copy_state != CopyState::In {
            return Err(PgError::protocol("нет активной COPY FROM STDIN"));
        }
        self.send(&message::copy_fail("COPY отменена клиентом")?)
            .await?;
        let _ = self.drain_until_ready().await?;
        self.copy_state = CopyState::None;
        Ok(())
    }

    async fn begin_copy_out(&mut self, sql: &str, binary: bool) -> Result<(), PgError> {
        self.ready_for_command().await?;
        self.send(&message::simple_query(sql)?).await?;
        loop {
            match self.read_message().await? {
                BackendMessage::CopyResponse {
                    direction: CopyDirection::Out,
                    format,
                    ..
                } => {
                    let expected = if binary { 1 } else { 0 };
                    if format != expected {
                        let _ = self.drain_until_ready().await;
                        self.copy_state = CopyState::None;
                        return Err(if binary {
                            PgError::Config("COPY TO STDOUT указан без FORMAT binary")
                        } else {
                            PgError::Unsupported("binary COPY TO STDOUT")
                        });
                    }
                    self.copy_state = CopyState::Out;
                    return Ok(());
                }
                BackendMessage::CopyResponse { direction, .. } => {
                    if direction == CopyDirection::In {
                        let _ = self
                            .send(&message::copy_fail("ожидался COPY TO STDOUT")?)
                            .await;
                    }
                    let _ = self.drain_until_ready().await;
                    return Err(copy_direction_error(&direction));
                }
                BackendMessage::ErrorResponse(server) => {
                    let _ = self.drain_until_ready().await;
                    return Err(PgError::Server(server));
                }
                BackendMessage::ParameterStatus { name, value } => {
                    self.parameters.insert(name, value);
                }
                BackendMessage::NoticeResponse(_) => {}
                BackendMessage::Notification {
                    process_id,
                    channel,
                    payload,
                } => self.pending_notifications.push_back(Notification {
                    process_id,
                    channel,
                    payload,
                }),
                _ => {
                    return Err(PgError::protocol(
                        "неожиданное сообщение перед COPY TO STDOUT",
                    ));
                }
            }
        }
    }

    pub(crate) async fn copy_out_read_chunk(
        &mut self,
        buffer: &mut Vec<u8>,
    ) -> Result<Option<usize>, PgError> {
        if self.copy_state != CopyState::Out {
            return Err(PgError::protocol("нет активной COPY TO STDOUT"));
        }
        loop {
            match self.read_message().await? {
                BackendMessage::CopyData(data) => {
                    if data.len() > MAX_COPY_CHUNK_SIZE {
                        let _ = self.drain_until_ready().await;
                        self.copy_state = CopyState::None;
                        return Err(PgError::Conversion("чанк COPY превышает лимит буфера"));
                    }
                    buffer.clear();
                    buffer.extend_from_slice(&data);
                    return Ok(Some(data.len()));
                }
                BackendMessage::CopyDone => {
                    let error = self.drain_until_ready().await?;
                    self.copy_state = CopyState::None;
                    return match error {
                        Some(server) => Err(PgError::Server(server)),
                        None => Ok(None),
                    };
                }
                BackendMessage::ErrorResponse(server) => {
                    let _ = self.drain_until_ready().await;
                    self.copy_state = CopyState::None;
                    return Err(PgError::Server(server));
                }
                BackendMessage::ParameterStatus { name, value } => {
                    self.parameters.insert(name, value);
                }
                BackendMessage::NoticeResponse(_) => {}
                BackendMessage::Notification {
                    process_id,
                    channel,
                    payload,
                } => self.pending_notifications.push_back(Notification {
                    process_id,
                    channel,
                    payload,
                }),
                BackendMessage::CommandComplete(_) => {}
                BackendMessage::ReadyForQuery(status) => {
                    self.transaction = status;
                    self.copy_state = CopyState::None;
                    return Ok(None);
                }
                _ => {
                    return Err(PgError::protocol(
                        "неожиданное сообщение при чтении COPY TO STDOUT",
                    ));
                }
            }
        }
    }

    async fn read_notification(&mut self) -> Result<Notification, PgError> {
        if let Some(notification) = self.pending_notifications.pop_front() {
            return Ok(notification);
        }
        loop {
            match self.read_message_retained().await? {
                BackendMessage::Notification {
                    process_id,
                    channel,
                    payload,
                } => {
                    return Ok(Notification {
                        process_id,
                        channel,
                        payload,
                    });
                }
                BackendMessage::ParameterStatus { name, value } => {
                    self.parameters.insert(name, value);
                }
                BackendMessage::NoticeResponse(_) => {}
                BackendMessage::BackendKeyData {
                    process_id,
                    secret_key,
                } => self.backend_key = Some((process_id, secret_key)),
                BackendMessage::ReadyForQuery(status) => self.transaction = status,
                BackendMessage::ErrorResponse(server) => return Err(PgError::Server(server)),
                BackendMessage::Unknown(_) => {}
                _ => {
                    return Err(PgError::protocol(
                        "неожиданное сообщение при ожидании NOTIFY",
                    ));
                }
            }
        }
    }

    pub(crate) async fn drain_until_ready(&mut self) -> Result<Option<PgServerError>, PgError> {
        let mut error = None;
        loop {
            match self.read_message().await? {
                BackendMessage::ErrorResponse(server) => error = Some(server),
                BackendMessage::ParameterStatus { name, value } => {
                    self.parameters.insert(name, value);
                }
                BackendMessage::Notification {
                    process_id,
                    channel,
                    payload,
                } => self.pending_notifications.push_back(Notification {
                    process_id,
                    channel,
                    payload,
                }),
                BackendMessage::ReadyForQuery(status) => {
                    self.transaction = status;
                    return Ok(error);
                }
                _ => {}
            }
        }
    }

    async fn collect_results(&mut self) -> Result<QueryResult, PgError> {
        let mut result = QueryResult::default();
        let mut error = None;
        loop {
            match self.read_message().await? {
                BackendMessage::RowDescription(fields) => {
                    result.fields = fields;
                    result.rows.clear();
                }
                BackendMessage::DataRow(row) => result.rows.push(row),
                BackendMessage::CommandComplete(tag) => {
                    result.affected = message::command_affected(&tag);
                    result.command_tag = tag;
                }
                BackendMessage::EmptyQueryResponse => {
                    result = QueryResult::default();
                }
                BackendMessage::ErrorResponse(server) => {
                    error = Some(PgError::Server(server));
                }
                BackendMessage::NoticeResponse(_) => {}
                BackendMessage::ParameterStatus { name, value } => {
                    self.parameters.insert(name, value);
                }
                BackendMessage::Notification {
                    process_id,
                    channel,
                    payload,
                } => self.pending_notifications.push_back(Notification {
                    process_id,
                    channel,
                    payload,
                }),
                BackendMessage::ReadyForQuery(status) => {
                    self.transaction = status;
                    break;
                }
                BackendMessage::CopyResponse { direction, .. } => {
                    let feature = match direction {
                        message::CopyDirection::In => "COPY FROM STDIN",
                        message::CopyDirection::Out => "COPY TO STDOUT",
                        message::CopyDirection::Both => "COPY BOTH",
                    };
                    if direction == message::CopyDirection::In {
                        self.send(&message::copy_fail(
                            "COPY FROM STDIN требует CopyIn-сессию",
                        )?)
                        .await?;
                    }
                    error = Some(PgError::Unsupported(feature));
                }
                BackendMessage::CopyData(_) | BackendMessage::CopyDone => {}
                BackendMessage::ParseComplete
                | BackendMessage::BindComplete
                | BackendMessage::CloseComplete
                | BackendMessage::NoData
                | BackendMessage::ParameterDescription(_)
                | BackendMessage::PortalSuspended
                | BackendMessage::BackendKeyData { .. }
                | BackendMessage::Unknown(_) => {}
                BackendMessage::Authentication(_) => {
                    error = Some(PgError::protocol(
                        "аутентификация после установления сессии",
                    ));
                }
            }
        }
        match error {
            Some(error) => Err(error),
            None => Ok(result),
        }
    }

    pub(crate) async fn read_message(&mut self) -> Result<BackendMessage, PgError> {
        let (tag, body_length) = self.read_message_header().await?;
        let body = self.read_message_body(body_length).await?;
        BackendMessage::parse(tag, &body)
    }

    pub(crate) async fn read_message_header(&mut self) -> Result<(u8, usize), PgError> {
        let mut header = [0u8; 5];
        self.read_exact(&mut header).await?;
        let tag = header[0];
        let length = i32::from_be_bytes([header[1], header[2], header[3], header[4]]);
        if length < 4 {
            return Err(PgError::protocol("длина сообщения меньше 4"));
        }
        let body_length = (length - 4) as usize;
        if body_length > MAX_MESSAGE_SIZE {
            return Err(PgError::protocol("сообщение сервера слишком велико"));
        }
        Ok((tag, body_length))
    }

    pub(crate) async fn read_message_body(
        &mut self,
        body_length: usize,
    ) -> Result<Vec<u8>, PgError> {
        if body_length > MAX_MESSAGE_SIZE {
            return Err(PgError::protocol("сообщение сервера слишком велико"));
        }
        let mut body = vec![0u8; body_length];
        self.read_exact(&mut body).await?;
        Ok(body)
    }

    pub(crate) async fn discard_message_body(&mut self, body_length: usize) -> Result<(), PgError> {
        if body_length > MAX_MESSAGE_SIZE {
            return Err(PgError::protocol("сообщение сервера слишком велико"));
        }
        let mut remaining = body_length;
        let mut chunk = [0u8; 8192];
        while remaining > 0 {
            let take = remaining.min(chunk.len());
            self.read_exact(&mut chunk[..take]).await?;
            remaining -= take;
        }
        Ok(())
    }

    pub(crate) async fn send(&mut self, data: &[u8]) -> Result<(), PgError> {
        self.transport.write_all(data).await
    }

    pub(crate) fn absorb_async(&mut self, message: &BackendMessage) {
        match message {
            BackendMessage::ParameterStatus { name, value } => {
                self.parameters.insert(name.clone(), value.clone());
            }
            BackendMessage::Notification {
                process_id,
                channel,
                payload,
            } => self.pending_notifications.push_back(Notification {
                process_id: *process_id,
                channel: channel.clone(),
                payload: payload.clone(),
            }),
            BackendMessage::BackendKeyData {
                process_id,
                secret_key,
            } => self.backend_key = Some((*process_id, *secret_key)),
            BackendMessage::ReadyForQuery(status) => self.transaction = *status,
            _ => {}
        }
    }

    pub(crate) fn set_stream_active(&mut self, active: bool) {
        self.stream_active = active;
    }

    pub(crate) fn set_portal_active(&mut self, active: bool) {
        self.portal_active = active;
    }

    pub(crate) fn set_broken(&mut self, broken: bool) {
        self.broken = broken;
    }

    pub(crate) fn finish_transaction(&mut self) {
        self.transaction_depth = 0;
        self.pending_rollback = false;
    }

    pub(crate) fn queue_transaction_rollback(&mut self) {
        if self.transaction_depth > 0 {
            self.pending_rollback = true;
        }
    }

    pub(crate) fn enter_transaction(&mut self) {
        self.transaction_depth = 1;
        self.pending_rollback = false;
    }

    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Число активных вложений `PgTransaction`. Значение больше нуля означает,
    /// что новый `begin` будет отклонён до завершения текущей транзакции.
    pub fn transaction_depth(&self) -> usize {
        self.transaction_depth
    }

    /// Транзакция была оставлена без `commit`/`rollback`: перед следующей
    /// командой или в `recover()` будет отправлен `ROLLBACK`.
    pub fn has_pending_rollback(&self) -> bool {
        self.pending_rollback
    }

    /// Соединение требует восстановления перед повторным использованием.
    pub fn needs_recovery(&self) -> bool {
        self.broken
            || self.pending_rollback
            || self.stream_active
            || self.portal_active
            || self.copy_state != CopyState::None
    }

    pub fn is_stream_active(&self) -> bool {
        self.stream_active
    }

    pub fn is_portal_active(&self) -> bool {
        self.portal_active
    }

    pub(crate) fn is_copy_active(&self) -> bool {
        self.copy_state != CopyState::None
    }

    async fn read_message_retained(&mut self) -> Result<BackendMessage, PgError> {
        loop {
            if self.read_position >= self.read_buffer.len() {
                self.read_buffer.clear();
                self.read_position = 0;
            }
            let total = {
                let available = &self.read_buffer[self.read_position..];
                if available.len() < 5 {
                    None
                } else {
                    let length = i32::from_be_bytes([
                        available[1],
                        available[2],
                        available[3],
                        available[4],
                    ]);
                    if length < 4 {
                        return Err(PgError::protocol("длина сообщения меньше 4"));
                    }
                    let body_length = (length - 4) as usize;
                    if body_length > MAX_MESSAGE_SIZE {
                        return Err(PgError::protocol("сообщение сервера слишком велико"));
                    }
                    let total = 5 + body_length;
                    (available.len() >= total).then_some(total)
                }
            };
            if let Some(total) = total {
                let start = self.read_position;
                let tag = self.read_buffer[start];
                let body = self.read_buffer[start + 5..start + total].to_vec();
                self.read_position += total;
                return BackendMessage::parse(tag, &body);
            }
            if self.read_position > 0 {
                self.read_buffer.drain(..self.read_position);
                self.read_position = 0;
            }
            let mut chunk = [0u8; 8192];
            let read = self.transport.read(&mut chunk).await?;
            if read == 0 {
                return Err(PgError::Closed);
            }
            self.read_buffer.extend_from_slice(&chunk[..read]);
        }
    }

    async fn read_exact(&mut self, output: &mut [u8]) -> Result<(), PgError> {
        let mut filled = 0usize;
        while filled < output.len() {
            if self.read_position < self.read_buffer.len() {
                let available = &self.read_buffer[self.read_position..];
                let take = available.len().min(output.len() - filled);
                output[filled..filled + take].copy_from_slice(&available[..take]);
                self.read_position += take;
                filled += take;
                continue;
            }
            self.read_buffer.clear();
            self.read_position = 0;
            let mut chunk = [0u8; 8192];
            let read = self.transport.read(&mut chunk).await?;
            if read == 0 {
                return Err(PgError::Closed);
            }
            self.read_buffer.extend_from_slice(&chunk[..read]);
        }
        Ok(())
    }

    fn password(&self) -> Result<&str, PgError> {
        self.config
            .password
            .as_deref()
            .ok_or_else(|| PgError::Authentication("сервер требует пароль".to_owned()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelToken {
    address: SocketAddr,
    process_id: i32,
    secret_key: i32,
}

impl CancelToken {
    /// Отменяет выполняющийся запрос на сервере. Токен можно использовать из
    /// другого соединения или задачи, пока исходный клиент читает stream.
    pub async fn cancel(self) -> Result<(), PgError> {
        let stream = TcpStream::connect(self.address)
            .await
            .map_err(PgError::Io)?;
        stream
            .write_all(&codec::cancel_request(self.process_id, self.secret_key))
            .await
            .map_err(PgError::Io)?;
        let _ = stream.shutdown(Shutdown::Both).await;
        Ok(())
    }
}

async fn open_transport(
    stream: TcpStream,
    config: &PgConfig,
    tls: Option<Arc<TlsConnector>>,
) -> Result<PgTransport, PgError> {
    if config.sslmode == SslMode::Disable {
        return Ok(PgTransport::plain(stream));
    }
    stream
        .write_all(&codec::ssl_request())
        .await
        .map_err(PgError::Io)?;
    let mut response = [0u8; 1];
    let mut filled = 0usize;
    while filled < response.len() {
        let read = stream
            .read(&mut response[filled..])
            .await
            .map_err(PgError::Io)?;
        if read == 0 {
            return Err(PgError::Closed);
        }
        filled += read;
    }
    match response[0] {
        b'N' if config.sslmode == SslMode::Prefer => Ok(PgTransport::plain(stream)),
        b'N' => Err(PgError::TlsUnsupported),
        b'S' => match tls {
            Some(connector) => PgTransport::upgrade(stream, config, connector).await,
            None => Err(PgError::TlsUnsupported),
        },
        _ => Err(PgError::protocol("неожиданный ответ на SSLRequest")),
    }
}

impl std::fmt::Debug for PgClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgClient")
            .field("address", &self.address)
            .field("database", &self.config.database)
            .field("user", &self.config.user)
            .field("transaction", &self.transaction)
            .field("copy_state", &self.copy_state)
            .finish()
    }
}

fn copy_direction_error(direction: &CopyDirection) -> PgError {
    match direction {
        CopyDirection::In => PgError::Unsupported("COPY FROM STDIN"),
        CopyDirection::Out => PgError::Unsupported("COPY TO STDOUT"),
        CopyDirection::Both => PgError::Unsupported("COPY BOTH"),
    }
}

fn validate_result_formats(result_formats: &[i16]) -> Result<(), PgError> {
    if result_formats.iter().any(|format| !matches!(format, 0 | 1)) {
        Err(PgError::Config("формат результата должен быть 0 или 1"))
    } else {
        Ok(())
    }
}

fn validate_channel(channel: &str) -> Result<(), PgError> {
    if channel.is_empty() || channel.len() > MAX_CHANNEL_NAME {
        return Err(PgError::Config("некорректная длина имени канала"));
    }
    let mut chars = channel.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return Err(PgError::Config("некорректное имя канала")),
    }
    if !chars.all(|value| value.is_ascii_alphanumeric() || value == '_' || value == '$') {
        return Err(PgError::Config("некорректное имя канала"));
    }
    Ok(())
}

fn validate_payload(payload: &str) -> Result<(), PgError> {
    if payload.len() > MAX_NOTIFICATION_PAYLOAD {
        return Err(PgError::Config("payload NOTIFY превышает 8000 байт"));
    }
    if payload.as_bytes().contains(&0) {
        return Err(PgError::Config("payload NOTIFY содержит нулевой байт"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::postgres::message::PgValue;

    #[test]
    fn value_text_encoding() {
        assert_eq!(PgValue::Null.encode_text(), None);
        assert_eq!(PgValue::Bool(true).encode_text(), Some(b"t".to_vec()));
        assert_eq!(PgValue::Int(-5).encode_text(), Some(b"-5".to_vec()));
        assert_eq!(
            PgValue::Text("привет".to_owned()).encode_text(),
            Some("привет".as_bytes().to_vec())
        );
        assert_eq!(
            PgValue::Bytes(vec![0x0a, 0xff]).encode_text(),
            Some(b"\\x0aff".to_vec())
        );
    }
}
