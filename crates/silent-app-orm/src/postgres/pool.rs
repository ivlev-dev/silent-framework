use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use silent_io::timeout;
use silent_tls::TlsConnector;

use crate::postgres::client::PgClient;
use crate::postgres::config::PgConfig;
use crate::postgres::error::PgError;
use crate::postgres::transaction::PgTransaction;
use crate::postgres::transport;

const MAX_POOL_SIZE: usize = 1024;
const HEALTH_CHECK_SQL: &str = "SELECT 1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgPoolConfig {
    pub max_size: usize,
    pub min_idle: usize,
    pub acquire_timeout: Option<Duration>,
    pub idle_timeout: Option<Duration>,
    pub max_lifetime: Option<Duration>,
    pub health_check: bool,
}

impl PgPoolConfig {
    pub fn new(max_size: usize) -> Self {
        Self {
            max_size,
            min_idle: 0,
            acquire_timeout: None,
            idle_timeout: None,
            max_lifetime: None,
            health_check: false,
        }
    }

    pub fn min_idle(mut self, value: usize) -> Self {
        self.min_idle = value;
        self
    }

    pub fn acquire_timeout(mut self, value: Duration) -> Self {
        self.acquire_timeout = Some(value);
        self
    }

    pub fn idle_timeout(mut self, value: Duration) -> Self {
        self.idle_timeout = Some(value);
        self
    }

    pub fn max_lifetime(mut self, value: Duration) -> Self {
        self.max_lifetime = Some(value);
        self
    }

    pub fn health_check(mut self, value: bool) -> Self {
        self.health_check = value;
        self
    }

    fn validate(&self) -> Result<(), PgError> {
        if self.max_size == 0 {
            return Err(PgError::Config("размер пула должен быть положительным"));
        }
        if self.max_size > MAX_POOL_SIZE {
            return Err(PgError::Config("размер пула превышает лимит"));
        }
        if self.min_idle > self.max_size {
            return Err(PgError::Config("min_idle превышает max_size"));
        }
        Ok(())
    }
}

impl Default for PgPoolConfig {
    fn default() -> Self {
        Self::new(10)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    pub size: usize,
    pub idle: usize,
    pub active: usize,
    pub created: u64,
    pub closed: u64,
    pub errors: u64,
}

struct IdleConnection {
    client: PgClient,
    created_at: Instant,
    idle_since: Instant,
}

struct PoolState {
    idle: VecDeque<IdleConnection>,
    total: usize,
    waiters: VecDeque<Waker>,
    closed: bool,
    created: u64,
    closed_count: u64,
    errors: u64,
}

struct PoolInner {
    config: PgConfig,
    options: PgPoolConfig,
    tls: Option<Arc<TlsConnector>>,
    state: RefCell<PoolState>,
}

pub struct PgPool {
    inner: Rc<PoolInner>,
}

impl PgPool {
    pub async fn connect(config: PgConfig, size: usize) -> Result<Self, PgError> {
        let options = PgPoolConfig::new(size).min_idle(size);
        Self::with_config(config, options).await
    }

    pub async fn with_config(config: PgConfig, options: PgPoolConfig) -> Result<Self, PgError> {
        options.validate()?;
        let mut config = config;
        config.sslmode = config.effective_sslmode();
        config.address = Some(config.resolve_async().await?);
        let tls = transport::build_tls(&config).await?;
        let pool = Self {
            inner: Rc::new(PoolInner {
                config,
                options: options.clone(),
                tls,
                state: RefCell::new(PoolState {
                    idle: VecDeque::with_capacity(options.min_idle),
                    total: 0,
                    waiters: VecDeque::new(),
                    closed: false,
                    created: 0,
                    closed_count: 0,
                    errors: 0,
                }),
            }),
        };
        for _ in 0..options.min_idle {
            match pool.open_connection().await {
                Ok(client) => {
                    let now = Instant::now();
                    let mut state = pool.inner.state.borrow_mut();
                    state.total += 1;
                    state.created += 1;
                    state.idle.push_back(IdleConnection {
                        client,
                        created_at: now,
                        idle_since: now,
                    });
                }
                Err(error) => {
                    pool.inner.state.borrow_mut().errors += 1;
                    return Err(error);
                }
            }
        }
        Ok(pool)
    }

    async fn open_connection(&self) -> Result<PgClient, PgError> {
        Box::pin(PgClient::connect_with(
            self.inner.config.clone(),
            self.inner.tls.clone(),
        ))
        .await
    }

    pub async fn acquire(&self) -> Result<PgConnection, PgError> {
        match self.inner.options.acquire_timeout {
            Some(duration) => match timeout(duration, Box::pin(self.acquire_inner())).await {
                Ok(result) => result,
                Err(silent_io::Error::TimedOut) => Err(PgError::Timeout),
                Err(error) => Err(PgError::Io(error)),
            },
            None => Box::pin(self.acquire_inner()).await,
        }
    }

    async fn acquire_inner(&self) -> Result<PgConnection, PgError> {
        loop {
            if let Some(idle) = self.take_idle()? {
                let mut checkout = IdleCheckout::new(self, idle);
                if self.expired(checkout.created_at, checkout.idle_since) {
                    checkout.discard(false);
                    continue;
                }
                if self.inner.options.health_check {
                    let healthy = match checkout.client_mut() {
                        Some(client) => client.simple_query(HEALTH_CHECK_SQL).await.is_ok(),
                        None => false,
                    };
                    if !healthy {
                        checkout.discard(true);
                        continue;
                    }
                }
                let created_at = checkout.created_at;
                if let Some(client) = checkout.take() {
                    return Ok(self.guard(client, created_at));
                }
                continue;
            }
            if self.reserve()? {
                let reservation = Reservation::new(self);
                match self.open_connection().await {
                    Ok(client) => {
                        reservation.commit();
                        self.record_created();
                        return Ok(self.guard(client, Instant::now()));
                    }
                    Err(error) => {
                        self.record_error();
                        drop(reservation);
                        self.wake_one();
                        return Err(error);
                    }
                }
            }
            let idle = poll_fn(|context| self.poll_idle(context)).await?;
            if let Some(idle) = idle {
                let mut checkout = IdleCheckout::new(self, idle);
                if self.expired(checkout.created_at, checkout.idle_since) {
                    checkout.discard(false);
                    continue;
                }
                if self.inner.options.health_check {
                    let healthy = match checkout.client_mut() {
                        Some(client) => client.simple_query(HEALTH_CHECK_SQL).await.is_ok(),
                        None => false,
                    };
                    if !healthy {
                        checkout.discard(true);
                        continue;
                    }
                }
                let created_at = checkout.created_at;
                if let Some(client) = checkout.take() {
                    return Ok(self.guard(client, created_at));
                }
            }
        }
    }

    pub fn close(&self) {
        let waiters = {
            let mut state = self.inner.state.borrow_mut();
            if state.closed {
                return;
            }
            state.closed = true;
            let idle = state.idle.len();
            state.idle.clear();
            state.total = state.total.saturating_sub(idle);
            state.closed_count += idle as u64;
            std::mem::take(&mut state.waiters)
        };
        for waiter in waiters {
            waiter.wake();
        }
    }

    /// Закрывает все простаивающие соединения, оставляя пул открытым.
    pub fn close_idle(&self) -> usize {
        let (count, waiters) = {
            let mut state = self.inner.state.borrow_mut();
            let count = state.idle.len();
            state.idle.clear();
            state.total = state.total.saturating_sub(count);
            state.closed_count += count as u64;
            (count, std::mem::take(&mut state.waiters))
        };
        for waiter in waiters {
            waiter.wake();
        }
        count
    }

    pub fn size(&self) -> usize {
        self.inner.state.borrow().total
    }

    pub fn idle(&self) -> usize {
        self.inner.state.borrow().idle.len()
    }

    pub fn active(&self) -> usize {
        let state = self.inner.state.borrow();
        state.total.saturating_sub(state.idle.len())
    }

    pub fn stats(&self) -> PoolStats {
        let state = self.inner.state.borrow();
        PoolStats {
            size: state.total,
            idle: state.idle.len(),
            active: state.total.saturating_sub(state.idle.len()),
            created: state.created,
            closed: state.closed_count,
            errors: state.errors,
        }
    }

    pub fn config(&self) -> &PgConfig {
        &self.inner.config
    }

    pub fn options(&self) -> &PgPoolConfig {
        &self.inner.options
    }

    pub fn is_closed(&self) -> bool {
        self.inner.state.borrow().closed
    }

    fn guard(&self, client: PgClient, created_at: Instant) -> PgConnection {
        PgConnection {
            inner: Rc::clone(&self.inner),
            client: Some(client),
            created_at,
        }
    }

    fn expired(&self, created_at: Instant, idle_since: Instant) -> bool {
        let now = Instant::now();
        if let Some(limit) = self.inner.options.idle_timeout {
            if now.duration_since(idle_since) >= limit {
                return true;
            }
        }
        if let Some(limit) = self.inner.options.max_lifetime {
            if now.duration_since(created_at) >= limit {
                return true;
            }
        }
        false
    }

    fn take_idle(&self) -> Result<Option<IdleConnection>, PgError> {
        let mut state = self.inner.state.borrow_mut();
        if state.closed {
            return Err(PgError::PoolClosed);
        }
        Ok(state.idle.pop_front())
    }

    fn reserve(&self) -> Result<bool, PgError> {
        let mut state = self.inner.state.borrow_mut();
        if state.closed {
            return Err(PgError::PoolClosed);
        }
        if state.total < self.inner.options.max_size {
            state.total += 1;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn release_reservation(&self) {
        let mut state = self.inner.state.borrow_mut();
        state.total = state.total.saturating_sub(1);
    }

    fn record_created(&self) {
        self.inner.state.borrow_mut().created += 1;
    }

    fn record_error(&self) {
        self.inner.state.borrow_mut().errors += 1;
    }

    fn discard(&self, count_as_error: bool) {
        let mut state = self.inner.state.borrow_mut();
        state.total = state.total.saturating_sub(1);
        state.closed_count += 1;
        if count_as_error {
            state.errors += 1;
        }
    }

    fn restore_idle(&self, idle: IdleConnection) {
        let waiter = {
            let mut state = self.inner.state.borrow_mut();
            if state.closed {
                state.total = state.total.saturating_sub(1);
                state.closed_count += 1;
                None
            } else {
                state.idle.push_back(idle);
                state.waiters.pop_front()
            }
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }

    fn poll_idle(
        &self,
        context: &mut std::task::Context<'_>,
    ) -> Poll<Result<Option<IdleConnection>, PgError>> {
        let mut state = self.inner.state.borrow_mut();
        if let Some(client) = state.idle.pop_front() {
            return Poll::Ready(Ok(Some(client)));
        }
        if state.closed {
            return Poll::Ready(Err(PgError::PoolClosed));
        }
        if state.total < self.inner.options.max_size {
            return Poll::Ready(Ok(None));
        }
        if !state
            .waiters
            .iter()
            .any(|waiter| waiter.will_wake(context.waker()))
        {
            state.waiters.push_back(context.waker().clone());
        }
        Poll::Pending
    }

    fn wake_one(&self) {
        let waiter = {
            let mut state = self.inner.state.borrow_mut();
            state.waiters.pop_front()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }
}

impl std::fmt::Debug for PgPool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stats = self.stats();
        formatter
            .debug_struct("PgPool")
            .field("stats", &stats)
            .field("closed", &self.is_closed())
            .finish()
    }
}

pub struct PgConnection {
    inner: Rc<PoolInner>,
    client: Option<PgClient>,
    created_at: Instant,
}

impl PgConnection {
    pub fn client(&mut self) -> Result<&mut PgClient, PgError> {
        self.client.as_mut().ok_or(PgError::Closed)
    }

    pub async fn begin(&mut self) -> Result<PgTransaction<'_>, PgError> {
        let client = self.client.as_mut().ok_or(PgError::Closed)?;
        client.begin().await
    }

    pub async fn begin_with(
        &mut self,
        isolation: crate::postgres::transaction::IsolationLevel,
    ) -> Result<PgTransaction<'_>, PgError> {
        let client = self.client.as_mut().ok_or(PgError::Closed)?;
        client.begin_with(isolation).await
    }

    pub fn is_closed(&self) -> bool {
        self.client.is_none()
    }
}

impl Drop for PgConnection {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            release_connection(&self.inner, client, self.created_at);
        }
    }
}

impl std::fmt::Debug for PgConnection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgConnection")
            .field("closed", &self.is_closed())
            .finish()
    }
}

fn release_connection(inner: &Rc<PoolInner>, client: PgClient, created_at: Instant) {
    let reusable = !client.is_broken() && !client.needs_recovery();
    let broken = client.is_broken();
    let waiter = {
        let mut state = inner.state.borrow_mut();
        if state.closed || !reusable {
            state.total = state.total.saturating_sub(1);
            state.closed_count += 1;
            if broken {
                state.errors += 1;
            }
            None
        } else {
            state.idle.push_back(IdleConnection {
                client,
                created_at,
                idle_since: Instant::now(),
            });
            state.waiters.pop_front()
        }
    };
    if let Some(waiter) = waiter {
        waiter.wake();
    }
}

struct Reservation<'a> {
    pool: &'a PgPool,
    armed: bool,
}

impl<'a> Reservation<'a> {
    fn new(pool: &'a PgPool) -> Self {
        Self { pool, armed: true }
    }

    fn commit(mut self) {
        self.armed = false;
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.pool.release_reservation();
        }
    }
}

struct IdleCheckout<'a> {
    pool: &'a PgPool,
    client: Option<PgClient>,
    created_at: Instant,
    idle_since: Instant,
}

impl<'a> IdleCheckout<'a> {
    fn new(pool: &'a PgPool, idle: IdleConnection) -> Self {
        Self {
            pool,
            client: Some(idle.client),
            created_at: idle.created_at,
            idle_since: idle.idle_since,
        }
    }

    fn client_mut(&mut self) -> Option<&mut PgClient> {
        self.client.as_mut()
    }

    fn take(mut self) -> Option<PgClient> {
        self.client.take()
    }

    fn discard(mut self, count_as_error: bool) {
        self.client = None;
        self.pool.discard(count_as_error);
    }
}

impl Drop for IdleCheckout<'_> {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            self.pool.restore_idle(IdleConnection {
                client,
                created_at: self.created_at,
                idle_since: Instant::now(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;

    #[test]
    fn pool_rejects_zero_size_before_connecting() {
        let config = PgConfig::new("user", "db");
        let mut future = Box::pin(PgPool::connect(config, 0));
        let waker = Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match future.as_mut().poll(&mut context) {
            Poll::Ready(Err(PgError::Config(_))) => {}
            other => panic!("неожиданный результат: {other:?}"),
        }
    }

    #[test]
    fn pool_config_validates_bounds() {
        assert!(PgPoolConfig::new(0).validate().is_err());
        assert!(PgPoolConfig::new(MAX_POOL_SIZE + 1).validate().is_err());
        assert!(PgPoolConfig::new(2).min_idle(3).validate().is_err());
        assert!(PgPoolConfig::new(2).min_idle(2).validate().is_ok());
    }
}
