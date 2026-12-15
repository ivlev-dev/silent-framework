use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::postgres::message::Notification;

const DEFAULT_MAX_SUBSCRIBERS: usize = 1024;
const DEFAULT_MAX_CHANNELS: usize = 1024;
const DEFAULT_QUEUE_CAPACITY: usize = 1024;
const WILDCARD_CHANNEL: &str = "*";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverflowPolicy {
    #[default]
    DropOldest,
    DropNewest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotifyHubConfig {
    pub max_subscribers: usize,
    pub max_channels: usize,
    pub queue_capacity: usize,
    pub overflow: OverflowPolicy,
}

impl Default for NotifyHubConfig {
    fn default() -> Self {
        Self {
            max_subscribers: DEFAULT_MAX_SUBSCRIBERS,
            max_channels: DEFAULT_MAX_CHANNELS,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            overflow: OverflowPolicy::DropOldest,
        }
    }
}

impl NotifyHubConfig {
    pub fn max_subscribers(mut self, value: usize) -> Self {
        self.max_subscribers = value;
        self
    }

    pub fn max_channels(mut self, value: usize) -> Self {
        self.max_channels = value;
        self
    }

    pub fn queue_capacity(mut self, value: usize) -> Self {
        self.queue_capacity = value;
        self
    }

    pub fn overflow(mut self, value: OverflowPolicy) -> Self {
        self.overflow = value;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyHubError {
    Closed,
    SubscriberLimit(usize),
    ChannelLimit(usize),
    InvalidChannel,
}

impl fmt::Display for NotifyHubError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => formatter.write_str("шина уведомлений закрыта"),
            Self::SubscriberLimit(limit) => {
                write!(formatter, "достигнут лимит подписок: {limit}")
            }
            Self::ChannelLimit(limit) => {
                write!(formatter, "достигнут лимит каналов: {limit}")
            }
            Self::InvalidChannel => formatter.write_str("некорректное имя канала"),
        }
    }
}

impl Error for NotifyHubError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NotifyHubStats {
    pub subscribers: usize,
    pub channels: usize,
    pub dispatched: u64,
    pub delivered: u64,
    pub dropped: u64,
    pub closed: bool,
}

#[derive(Debug)]
struct SubscriberState {
    channel: String,
    queue: VecDeque<Notification>,
    dropped: u64,
}

#[derive(Debug)]
struct HubState {
    closed: bool,
    next_id: u64,
    subscribers: HashMap<u64, SubscriberState>,
    channels: HashMap<String, Vec<u64>>,
    dispatched: u64,
    delivered: u64,
    dropped: u64,
}

impl HubState {
    fn new() -> Self {
        Self {
            closed: false,
            next_id: 1,
            subscribers: HashMap::new(),
            channels: HashMap::new(),
            dispatched: 0,
            delivered: 0,
            dropped: 0,
        }
    }
}

fn lock_state(inner: &Mutex<HubState>) -> MutexGuard<'_, HubState> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone)]
pub struct PgNotifyHub {
    inner: Arc<Mutex<HubState>>,
    config: NotifyHubConfig,
}

impl Default for PgNotifyHub {
    fn default() -> Self {
        Self::new(NotifyHubConfig::default())
    }
}

impl PgNotifyHub {
    pub fn new(config: NotifyHubConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HubState::new())),
            config,
        }
    }

    pub fn config(&self) -> &NotifyHubConfig {
        &self.config
    }

    pub fn subscribe(
        &self,
        channel: impl Into<String>,
    ) -> Result<NotificationSubscription, NotifyHubError> {
        let channel = channel.into();
        if channel.is_empty() {
            return Err(NotifyHubError::InvalidChannel);
        }
        let mut state = lock_state(&self.inner);
        if state.closed {
            return Err(NotifyHubError::Closed);
        }
        if state.subscribers.len() >= self.config.max_subscribers {
            return Err(NotifyHubError::SubscriberLimit(self.config.max_subscribers));
        }
        let channel_exists = state.channels.contains_key(&channel);
        if !channel_exists && state.channels.len() >= self.config.max_channels {
            return Err(NotifyHubError::ChannelLimit(self.config.max_channels));
        }
        let mut id = state.next_id.max(1);
        while state.subscribers.contains_key(&id) {
            id = id.wrapping_add(1).max(1);
        }
        state.next_id = id.wrapping_add(1).max(1);
        state.subscribers.insert(
            id,
            SubscriberState {
                channel: channel.clone(),
                queue: VecDeque::new(),
                dropped: 0,
            },
        );
        state.channels.entry(channel.clone()).or_default().push(id);
        Ok(NotificationSubscription {
            inner: Arc::clone(&self.inner),
            id,
            channel,
        })
    }

    pub fn subscribe_many<I, S>(
        &self,
        channels: I,
    ) -> Result<Vec<NotificationSubscription>, NotifyHubError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut subscriptions = Vec::new();
        for channel in channels {
            let subscription = self.subscribe(channel)?;
            subscriptions.push(subscription);
        }
        Ok(subscriptions)
    }

    pub fn dispatch(&self, notification: Notification) -> Result<usize, NotifyHubError> {
        let mut state = lock_state(&self.inner);
        if state.closed {
            return Err(NotifyHubError::Closed);
        }
        state.dispatched = state.dispatched.saturating_add(1);
        let mut targets: Vec<u64> = Vec::new();
        if let Some(exact) = state.channels.get(&notification.channel) {
            targets.extend_from_slice(exact);
        }
        if notification.channel != WILDCARD_CHANNEL {
            if let Some(wildcard) = state.channels.get(WILDCARD_CHANNEL) {
                for id in wildcard {
                    if !targets.contains(id) {
                        targets.push(*id);
                    }
                }
            }
        }
        let mut delivered = 0u64;
        let mut dropped = 0u64;
        for id in targets {
            let Some(subscriber) = state.subscribers.get_mut(&id) else {
                continue;
            };
            match push_notification(
                &mut subscriber.queue,
                notification.clone(),
                self.config.queue_capacity,
                self.config.overflow,
            ) {
                PushOutcome::Stored => delivered = delivered.saturating_add(1),
                PushOutcome::StoredWithDrop => {
                    delivered = delivered.saturating_add(1);
                    dropped = dropped.saturating_add(1);
                    subscriber.dropped = subscriber.dropped.saturating_add(1);
                }
                PushOutcome::Dropped => {
                    dropped = dropped.saturating_add(1);
                    subscriber.dropped = subscriber.dropped.saturating_add(1);
                }
            }
        }
        state.delivered = state.delivered.saturating_add(delivered);
        state.dropped = state.dropped.saturating_add(dropped);
        Ok(usize::try_from(delivered).unwrap_or(usize::MAX))
    }

    pub fn close(&self) {
        let mut state = lock_state(&self.inner);
        if state.closed {
            return;
        }
        state.closed = true;
        state.subscribers.clear();
        state.channels.clear();
    }

    pub fn is_closed(&self) -> bool {
        lock_state(&self.inner).closed
    }

    pub fn subscriber_count(&self) -> usize {
        lock_state(&self.inner).subscribers.len()
    }

    pub fn channel_count(&self) -> usize {
        lock_state(&self.inner).channels.len()
    }

    pub fn stats(&self) -> NotifyHubStats {
        let state = lock_state(&self.inner);
        NotifyHubStats {
            subscribers: state.subscribers.len(),
            channels: state.channels.len(),
            dispatched: state.dispatched,
            delivered: state.delivered,
            dropped: state.dropped,
            closed: state.closed,
        }
    }
}

enum PushOutcome {
    Stored,
    StoredWithDrop,
    Dropped,
}

fn push_notification(
    queue: &mut VecDeque<Notification>,
    notification: Notification,
    capacity: usize,
    policy: OverflowPolicy,
) -> PushOutcome {
    if capacity == 0 {
        return PushOutcome::Dropped;
    }
    if queue.len() < capacity {
        queue.push_back(notification);
        return PushOutcome::Stored;
    }
    match policy {
        OverflowPolicy::DropOldest => {
            queue.pop_front();
            queue.push_back(notification);
            PushOutcome::StoredWithDrop
        }
        OverflowPolicy::DropNewest => PushOutcome::Dropped,
    }
}

pub struct NotificationSubscription {
    inner: Arc<Mutex<HubState>>,
    id: u64,
    channel: String,
}

impl NotificationSubscription {
    pub fn channel(&self) -> &str {
        &self.channel
    }

    pub fn try_recv(&self) -> Option<Notification> {
        let mut state = lock_state(&self.inner);
        if state.closed {
            return None;
        }
        state
            .subscribers
            .get_mut(&self.id)
            .and_then(|subscriber| subscriber.queue.pop_front())
    }

    pub fn pending(&self) -> usize {
        let state = lock_state(&self.inner);
        if state.closed {
            return 0;
        }
        state
            .subscribers
            .get(&self.id)
            .map(|subscriber| subscriber.queue.len())
            .unwrap_or(0)
    }

    pub fn dropped(&self) -> u64 {
        let state = lock_state(&self.inner);
        if state.closed {
            return 0;
        }
        state
            .subscribers
            .get(&self.id)
            .map(|subscriber| subscriber.dropped)
            .unwrap_or(0)
    }

    pub fn is_closed(&self) -> bool {
        let state = lock_state(&self.inner);
        state.closed || !state.subscribers.contains_key(&self.id)
    }

    pub fn unsubscribe(self) {}

    pub fn drain(&self) -> Vec<Notification> {
        let mut state = lock_state(&self.inner);
        if state.closed {
            return Vec::new();
        }
        match state.subscribers.get_mut(&self.id) {
            Some(subscriber) => subscriber.queue.drain(..).collect(),
            None => Vec::new(),
        }
    }
}

impl Drop for NotificationSubscription {
    fn drop(&mut self) {
        let mut state = lock_state(&self.inner);
        let Some(subscriber) = state.subscribers.remove(&self.id) else {
            return;
        };
        let remove_channel = match state.channels.get_mut(&subscriber.channel) {
            Some(ids) => {
                ids.retain(|id| *id != self.id);
                ids.is_empty()
            }
            None => false,
        };
        if remove_channel {
            state.channels.remove(&subscriber.channel);
        }
    }
}

impl fmt::Debug for NotificationSubscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NotificationSubscription")
            .field("channel", &self.channel)
            .field("pending", &self.pending())
            .field("dropped", &self.dropped())
            .finish()
    }
}
