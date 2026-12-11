use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::rc::Rc;
use std::task::{Poll, Waker};

use crate::postgres::client::PgClient;
use crate::postgres::config::PgConfig;
use crate::postgres::error::PgError;

const MAX_POOL_SIZE: usize = 1024;

struct PoolState {
    idle: VecDeque<PgClient>,
    total: usize,
    waiters: VecDeque<Waker>,
    closed: bool,
}

struct PoolInner {
    config: PgConfig,
    max_size: usize,
    state: RefCell<PoolState>,
}

pub struct PgPool {
    inner: Rc<PoolInner>,
}

impl PgPool {
    pub async fn connect(config: PgConfig, size: usize) -> Result<Self, PgError> {
        if size == 0 {
            return Err(PgError::Config("размер пула должен быть положительным"));
        }
        if size > MAX_POOL_SIZE {
            return Err(PgError::Config("размер пула превышает лимит"));
        }
        let pool = Self {
            inner: Rc::new(PoolInner {
                config,
                max_size: size,
                state: RefCell::new(PoolState {
                    idle: VecDeque::with_capacity(size),
                    total: 0,
                    waiters: VecDeque::new(),
                    closed: false,
                }),
            }),
        };
        for _ in 0..size {
            let client = PgClient::connect(pool.inner.config.clone()).await?;
            {
                let mut state = pool.inner.state.borrow_mut();
                state.total += 1;
                state.idle.push_back(client);
            }
        }
        Ok(pool)
    }

    pub async fn acquire(&self) -> Result<PgConnection, PgError> {
        if let Some(client) = self.take_idle()? {
            return Ok(self.guard(client));
        }
        if self.reserve()? {
            match PgClient::connect(self.inner.config.clone()).await {
                Ok(client) => return Ok(self.guard(client)),
                Err(error) => {
                    self.release_reservation();
                    self.wake_one();
                    return Err(error);
                }
            }
        }
        let client = poll_fn(|context| self.poll_idle(context)).await?;
        Ok(self.guard(client))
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
            std::mem::take(&mut state.waiters)
        };
        for waiter in waiters {
            waiter.wake();
        }
    }

    pub fn size(&self) -> usize {
        self.inner.state.borrow().total
    }

    pub fn idle(&self) -> usize {
        self.inner.state.borrow().idle.len()
    }

    pub fn config(&self) -> &PgConfig {
        &self.inner.config
    }

    pub fn is_closed(&self) -> bool {
        self.inner.state.borrow().closed
    }

    fn guard(&self, client: PgClient) -> PgConnection {
        PgConnection {
            inner: Rc::clone(&self.inner),
            client: Some(client),
        }
    }

    fn take_idle(&self) -> Result<Option<PgClient>, PgError> {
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
        if state.total < self.inner.max_size {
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

    fn poll_idle(&self, context: &mut std::task::Context<'_>) -> Poll<Result<PgClient, PgError>> {
        let mut state = self.inner.state.borrow_mut();
        if let Some(client) = state.idle.pop_front() {
            return Poll::Ready(Ok(client));
        }
        if state.closed {
            return Poll::Ready(Err(PgError::PoolClosed));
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
        formatter
            .debug_struct("PgPool")
            .field("size", &self.size())
            .field("idle", &self.idle())
            .field("closed", &self.is_closed())
            .finish()
    }
}

pub struct PgConnection {
    inner: Rc<PoolInner>,
    client: Option<PgClient>,
}

impl PgConnection {
    pub fn client(&mut self) -> Result<&mut PgClient, PgError> {
        self.client.as_mut().ok_or(PgError::Closed)
    }

    pub fn is_closed(&self) -> bool {
        self.client.is_none()
    }
}

impl Drop for PgConnection {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            release_connection(&self.inner, client);
        }
    }
}

fn release_connection(inner: &Rc<PoolInner>, client: PgClient) {
    let waiter = {
        let mut state = inner.state.borrow_mut();
        if state.closed {
            state.total = state.total.saturating_sub(1);
            None
        } else {
            state.idle.push_back(client);
            state.waiters.pop_front()
        }
    };
    if let Some(waiter) = waiter {
        waiter.wake();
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
}
