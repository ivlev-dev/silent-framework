use std::future::{poll_fn, Future};
use std::pin::{pin, Pin};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::op::TimeoutOp;

enum SleepState {
    Running(TimeoutOp),
    Done,
}

pub struct Sleep {
    duration: Duration,
    state: Option<SleepState>,
}

impl Sleep {
    fn new(duration: Duration) -> Self {
        Self {
            duration,
            state: None,
        }
    }

    fn start(&mut self) -> Result<()> {
        match TimeoutOp::new(self.duration) {
            Ok(op) => {
                self.state = Some(SleepState::Running(op));
                Ok(())
            }
            Err(error) => {
                self.state = Some(SleepState::Done);
                Err(error)
            }
        }
    }
}

impl Future for Sleep {
    type Output = Result<()>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if this.state.is_none() {
            if let Err(error) = this.start() {
                return Poll::Ready(Err(error));
            }
        }
        let Some(SleepState::Running(op)) = this.state.as_mut() else {
            return Poll::Ready(Ok(()));
        };
        match Pin::new(op).poll(context) {
            Poll::Ready(Ok(())) => {
                this.state = Some(SleepState::Done);
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(error)) => {
                this.state = Some(SleepState::Done);
                Poll::Ready(Err(error))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl std::fmt::Debug for Sleep {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Sleep")
    }
}

pub fn sleep(duration: Duration) -> Sleep {
    Sleep::new(duration)
}

pub async fn timeout<F: Future>(duration: Duration, future: F) -> Result<F::Output> {
    let mut future = pin!(future);
    let mut timer: Option<Pin<Box<Sleep>>> = None;
    poll_fn(|context| {
        if let Poll::Ready(output) = future.as_mut().poll(context) {
            return Poll::Ready(Ok(output));
        }
        let timer = timer.get_or_insert_with(|| Box::pin(sleep(duration)));
        match timer.as_mut().poll(context) {
            Poll::Ready(Ok(())) => Poll::Ready(Err(Error::TimedOut)),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}
