use std::collections::VecDeque;
use std::time::Duration;

use crate::postgres::client::PgClient;
use crate::postgres::config::PgConfig;
use crate::postgres::error::PgError;
use crate::postgres::message::Notification;
use crate::postgres::notify_hub::PgNotifyHub;

const DEFAULT_MAX_QUEUED: usize = 1024;
const DEFAULT_RECONNECT_ATTEMPTS: usize = 5;
const DEFAULT_RECONNECT_DELAY: Duration = Duration::from_millis(100);
const DEFAULT_MAX_RECONNECT_DELAY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerOptions {
    pub max_queued: usize,
    pub reconnect_attempts: usize,
    pub reconnect_initial_delay: Duration,
    pub reconnect_max_delay: Duration,
    pub auto_reconnect: bool,
}

impl Default for ListenerOptions {
    fn default() -> Self {
        Self {
            max_queued: DEFAULT_MAX_QUEUED,
            reconnect_attempts: DEFAULT_RECONNECT_ATTEMPTS,
            reconnect_initial_delay: DEFAULT_RECONNECT_DELAY,
            reconnect_max_delay: DEFAULT_MAX_RECONNECT_DELAY,
            auto_reconnect: true,
        }
    }
}

impl ListenerOptions {
    pub fn max_queued(mut self, value: usize) -> Self {
        self.max_queued = value;
        self
    }

    pub fn reconnect_attempts(mut self, value: usize) -> Self {
        self.reconnect_attempts = value;
        self
    }

    pub fn reconnect_delay(mut self, initial: Duration, maximum: Duration) -> Self {
        self.reconnect_initial_delay = initial;
        self.reconnect_max_delay = maximum;
        self
    }

    pub fn auto_reconnect(mut self, value: bool) -> Self {
        self.auto_reconnect = value;
        self
    }
}

/// Слушатель LISTEN/NOTIFY на собственном соединении.
///
/// Как и [`PgClient`], слушатель не реализует `Send`: соединение и его буферы
/// привязаны к воркеру, на котором создан слушатель. Не переносите его между
/// потоками и воркерами.
pub struct PgListener {
    client: PgClient,
    config: PgConfig,
    channels: Vec<String>,
    pending: VecDeque<Notification>,
    options: ListenerOptions,
    connected: bool,
    dropped: u64,
}

impl PgListener {
    pub async fn connect(config: PgConfig) -> Result<Self, PgError> {
        Self::connect_with_options(config, ListenerOptions::default()).await
    }

    pub async fn connect_with_options(
        config: PgConfig,
        options: ListenerOptions,
    ) -> Result<Self, PgError> {
        let client = PgClient::connect(config.clone()).await?;
        Ok(Self {
            client,
            config,
            channels: Vec::new(),
            pending: VecDeque::new(),
            options,
            connected: true,
            dropped: 0,
        })
    }

    pub fn config(&self) -> &PgConfig {
        &self.config
    }

    pub fn options(&self) -> &ListenerOptions {
        &self.options
    }

    pub fn channels(&self) -> &[String] {
        &self.channels
    }

    pub fn queued(&self) -> usize {
        self.pending.len()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub async fn listen(&mut self, channel: &str) -> Result<(), PgError> {
        if self.channels.iter().any(|value| value == channel) {
            return Ok(());
        }
        self.client.listen(channel).await?;
        self.channels.push(channel.to_owned());
        Ok(())
    }

    pub async fn listen_many(&mut self, channels: &[&str]) -> Result<(), PgError> {
        for channel in channels {
            self.listen(channel).await?;
        }
        Ok(())
    }

    pub async fn unlisten(&mut self, channel: &str) -> Result<(), PgError> {
        self.client.unlisten(channel).await?;
        self.channels.retain(|value| value != channel);
        Ok(())
    }

    pub async fn unlisten_all(&mut self) -> Result<(), PgError> {
        self.client.unlisten_all().await?;
        self.channels.clear();
        Ok(())
    }

    /// Возвращает следующее уведомление или `None` по истечении таймаута.
    /// Таймаут не закрывает соединение. При обрыве и включённом
    /// `auto_reconnect` выполняется одна попытка переподключения с backoff.
    pub async fn next(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<Notification>, PgError> {
        if let Some(notification) = self.pending.pop_front() {
            return Ok(Some(notification));
        }
        let mut retried = false;
        loop {
            if !self.connected {
                if !self.options.auto_reconnect {
                    return Err(PgError::Closed);
                }
                self.reconnect().await?;
            }
            if let Some(notification) = self.client.poll_notification() {
                self.buffer_pending();
                return Ok(Some(notification));
            }
            match self.client.next_notification(timeout).await {
                Ok(Some(notification)) => {
                    self.buffer_pending();
                    return Ok(Some(notification));
                }
                Ok(None) => return Ok(None),
                Err(error) => {
                    if !is_connection_error(&error) {
                        return Err(error);
                    }
                    self.connected = false;
                    if !self.options.auto_reconnect || retried {
                        return Err(error);
                    }
                    retried = true;
                    self.reconnect().await?;
                }
            }
        }
    }

    pub async fn forward_once(
        &mut self,
        timeout: Option<Duration>,
        hub: &PgNotifyHub,
    ) -> Result<Option<Notification>, PgError> {
        if hub.is_closed() {
            return Err(PgError::Closed);
        }
        let notification = self.next(timeout).await?;
        if let Some(notification) = notification.as_ref() {
            hub.dispatch(notification.clone())
                .map_err(|_| PgError::Closed)?;
        }
        Ok(notification)
    }

    pub fn poll_to_hub(&mut self, hub: &PgNotifyHub) -> Result<usize, PgError> {
        if hub.is_closed() {
            return Err(PgError::Closed);
        }
        let mut forwarded = 0usize;
        while let Some(notification) = self.pending.pop_front() {
            hub.dispatch(notification).map_err(|_| PgError::Closed)?;
            forwarded = forwarded.saturating_add(1);
        }
        Ok(forwarded)
    }

    pub async fn reconnect(&mut self) -> Result<(), PgError> {
        let channels = self.channels.clone();
        let attempts = self.options.reconnect_attempts.max(1);
        let mut delay = self.options.reconnect_initial_delay;
        let mut last_error = None;
        for attempt in 0..attempts {
            match connect_with_channels(&self.config, &channels).await {
                Ok(client) => {
                    self.client = client;
                    self.connected = true;
                    return Ok(());
                }
                Err(error) => last_error = Some(error),
            }
            if attempt + 1 < attempts {
                let sleep_for = delay.min(self.options.reconnect_max_delay);
                if !sleep_for.is_zero() {
                    silent_io::sleep(sleep_for).await.map_err(PgError::Io)?;
                }
                delay = delay
                    .saturating_mul(2)
                    .min(self.options.reconnect_max_delay);
            }
        }
        self.connected = false;
        match last_error {
            Some(error) => Err(error),
            None => Err(PgError::Config("не удалось переподключиться")),
        }
    }

    pub async fn terminate(self) -> Result<(), PgError> {
        self.client.terminate().await
    }

    fn buffer_pending(&mut self) {
        while let Some(notification) = self.client.poll_notification() {
            self.push(notification);
        }
    }

    fn push(&mut self, notification: Notification) {
        if self.options.max_queued == 0 {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        if self.pending.len() >= self.options.max_queued {
            self.pending.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.pending.push_back(notification);
    }
}

impl std::fmt::Debug for PgListener {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgListener")
            .field("database", &self.config.database)
            .field("user", &self.config.user)
            .field("channels", &self.channels)
            .field("queued", &self.pending.len())
            .field("connected", &self.connected)
            .finish()
    }
}

async fn connect_with_channels(
    config: &PgConfig,
    channels: &[String],
) -> Result<PgClient, PgError> {
    let mut client = PgClient::connect(config.clone()).await?;
    for channel in channels {
        if let Err(error) = client.listen(channel).await {
            let _ = client.terminate().await;
            return Err(error);
        }
    }
    Ok(client)
}

fn is_connection_error(error: &PgError) -> bool {
    matches!(
        error,
        PgError::Io(_)
            | PgError::Closed
            | PgError::Protocol(_)
            | PgError::Tls(_)
            | PgError::TlsUnsupported
    )
}
