use std::collections::HashMap;
use std::net::SocketAddr;

use silent_io::{Shutdown, TcpStream};

use crate::postgres::auth::{md5_password, ScramClient};
use crate::postgres::codec;
use crate::postgres::config::{PgConfig, SslMode};
use crate::postgres::error::{PgError, SqlState};
use crate::postgres::message::{
    self, AuthenticationRequest, BackendMessage, PgValue, QueryResult, TxStatus,
};
use crate::postgres::transport::PgTransport;

const MAX_MESSAGE_SIZE: usize = 64 * 1024 * 1024;

pub struct PgClient {
    transport: PgTransport,
    address: SocketAddr,
    config: PgConfig,
    read_buffer: Vec<u8>,
    read_position: usize,
    parameters: HashMap<String, String>,
    backend_key: Option<(i32, i32)>,
    transaction: TxStatus,
}

impl PgClient {
    pub async fn connect(config: PgConfig) -> Result<Self, PgError> {
        let address = config.resolve()?;
        let stream = match config.connect_timeout {
            Some(timeout) => TcpStream::connect_timeout(address, timeout).await,
            None => TcpStream::connect(address).await,
        }
        .map_err(PgError::Io)?;
        let transport = open_transport(stream, &config).await?;
        let mut client = Self {
            transport,
            address,
            config,
            read_buffer: Vec::new(),
            read_position: 0,
            parameters: HashMap::new(),
            backend_key: None,
            transaction: TxStatus::Idle,
        };
        client.startup().await?;
        Ok(client)
    }

    async fn startup(&mut self) -> Result<(), PgError> {
        let params = [
            ("user", self.config.user.as_str()),
            ("database", self.config.database.as_str()),
            ("client_encoding", "UTF8"),
            ("application_name", self.config.application_name.as_str()),
        ];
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
                        let password = self.password()?.to_owned();
                        self.send(&message::password_message(&password)?).await?;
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
        self.send(&message::simple_query(sql)?).await?;
        self.collect_results().await
    }

    pub async fn query_params(
        &mut self,
        sql: &str,
        parameters: &[PgValue],
    ) -> Result<QueryResult, PgError> {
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

    pub async fn execute(&mut self, sql: &str, parameters: &[PgValue]) -> Result<u64, PgError> {
        Ok(self.query_params(sql, parameters).await?.affected)
    }

    pub async fn prepare(
        &mut self,
        name: &str,
        sql: &str,
        parameter_oids: &[u32],
    ) -> Result<(), PgError> {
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
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&message::bind("", name, parameters)?);
        buffer.extend_from_slice(&message::describe_portal("")?);
        buffer.extend_from_slice(&message::execute("", 0)?);
        buffer.extend_from_slice(&message::sync_message());
        self.send(&buffer).await?;
        self.collect_results().await
    }

    /// Отправляет CancelRequest по отдельному незашифрованному соединению.
    /// Протокол Postgres не предусматривает TLS для CancelRequest: libpq
    /// также открывает для отмены обычное TCP-соединение, даже если основная
    /// сессия защищена TLS.
    pub async fn cancel(&self) -> Result<(), PgError> {
        let (process_id, secret_key) = self
            .backend_key
            .ok_or(PgError::Unsupported("CancelRequest без BackendKeyData"))?;
        let stream = TcpStream::connect(self.address)
            .await
            .map_err(PgError::Io)?;
        stream
            .write_all(&codec::cancel_request(process_id, secret_key))
            .await
            .map_err(PgError::Io)?;
        let _ = stream.shutdown(Shutdown::Both).await;
        Ok(())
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
                BackendMessage::Notification { .. } => {}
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

    async fn read_message(&mut self) -> Result<BackendMessage, PgError> {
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
        let mut body = vec![0u8; body_length];
        self.read_exact(&mut body).await?;
        BackendMessage::parse(tag, &body)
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

    async fn send(&mut self, data: &[u8]) -> Result<(), PgError> {
        self.transport.write_all(data).await
    }

    fn password(&self) -> Result<&str, PgError> {
        self.config
            .password
            .as_deref()
            .ok_or_else(|| PgError::Authentication("сервер требует пароль".to_owned()))
    }
}

async fn open_transport(stream: TcpStream, config: &PgConfig) -> Result<PgTransport, PgError> {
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
        b'S' => PgTransport::upgrade(stream, config).await,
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
            .finish()
    }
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
