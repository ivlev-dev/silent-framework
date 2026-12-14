use std::any::Any;
use std::collections::VecDeque;
use std::future::Future;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll, Waker};

const MAX_QUEUED: usize = 256;
const MAX_WORKERS: usize = 8;

type Job = Box<dyn FnOnce() + Send + 'static>;
type Task<T> = Box<dyn FnOnce() -> T + Send + 'static>;

struct Queue {
    jobs: VecDeque<Job>,
    waiters: Vec<Waker>,
}

struct Pool {
    queue: Mutex<Queue>,
    ready: Condvar,
}

static POOL: OnceLock<Arc<Pool>> = OnceLock::new();

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn pool() -> &'static Arc<Pool> {
    POOL.get_or_init(|| {
        let pool = Arc::new(Pool {
            queue: Mutex::new(Queue {
                jobs: VecDeque::new(),
                waiters: Vec::new(),
            }),
            ready: Condvar::new(),
        });
        let workers = std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1)
            .clamp(2, MAX_WORKERS);
        for index in 0..workers {
            let inner = Arc::clone(&pool);
            std::thread::Builder::new()
                .name(format!("silent-blocking-{index}"))
                .spawn(move || worker(inner))
                .expect("не удалось запустить поток spawn_blocking");
        }
        pool
    })
}

fn worker(pool: Arc<Pool>) {
    loop {
        let (job, waiters) = {
            let mut queue = lock(&pool.queue);
            loop {
                if let Some(job) = queue.jobs.pop_front() {
                    let waiters = std::mem::take(&mut queue.waiters);
                    break (job, waiters);
                }
                queue = pool
                    .ready
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        for waiter in waiters {
            waiter.wake();
        }
        job();
    }
}

fn enqueue(job: Job, waker: &Waker) -> bool {
    let accepted = {
        let mut queue = lock(&pool().queue);
        if queue.jobs.len() >= MAX_QUEUED {
            if !queue
                .waiters
                .iter()
                .any(|existing| existing.will_wake(waker))
            {
                queue.waiters.push(waker.clone());
            }
            false
        } else {
            queue.jobs.push_back(job);
            true
        }
    };
    if accepted {
        pool().ready.notify_one();
    }
    accepted
}

struct Slot<T> {
    inner: Mutex<SlotInner<T>>,
}

struct SlotInner<T> {
    value: Option<T>,
    panic: Option<Box<dyn Any + Send + 'static>>,
    waker: Option<Waker>,
    done: bool,
}

impl<T> Slot<T> {
    fn new() -> Self {
        Self {
            inner: Mutex::new(SlotInner {
                value: None,
                panic: None,
                waker: None,
                done: false,
            }),
        }
    }
}

/// Будущее результат выполнения задачи в [`spawn_blocking`].
pub struct BlockingTask<T> {
    slot: Arc<Slot<T>>,
    task: Arc<Mutex<Option<Task<T>>>>,
    queued: bool,
}

impl<T: Send + 'static> BlockingTask<T> {
    fn new(task: Task<T>) -> Self {
        Self {
            slot: Arc::new(Slot::new()),
            task: Arc::new(Mutex::new(Some(task))),
            queued: false,
        }
    }
}

impl<T: Send + 'static> Future for BlockingTask<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<T> {
        let this = self.get_mut();
        {
            let mut inner = lock(&this.slot.inner);
            if inner.done {
                if let Some(value) = inner.value.take() {
                    return Poll::Ready(value);
                }
                if let Some(payload) = inner.panic.take() {
                    drop(inner);
                    resume_unwind(payload);
                }
                unreachable!("задача spawn_blocking завершилась без результата");
            }
            match &inner.waker {
                Some(existing) if existing.will_wake(context.waker()) => {}
                _ => inner.waker = Some(context.waker().clone()),
            }
        }
        if !this.queued {
            let slot = Arc::clone(&this.slot);
            let task = Arc::clone(&this.task);
            let job: Job = Box::new(move || {
                let task = lock(&task)
                    .take()
                    .expect("задача spawn_blocking уже выполнена");
                let outcome = catch_unwind(AssertUnwindSafe(task));
                let waker = {
                    let mut inner = lock(&slot.inner);
                    inner.done = true;
                    match outcome {
                        Ok(value) => inner.value = Some(value),
                        Err(payload) => inner.panic = Some(payload),
                    }
                    inner.waker.take()
                };
                if let Some(waker) = waker {
                    waker.wake();
                }
            });
            this.queued = enqueue(job, context.waker());
        }
        Poll::Pending
    }
}

impl<T> std::fmt::Debug for BlockingTask<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BlockingTask")
            .field("queued", &self.queued)
            .finish()
    }
}

/// Выполняет блокирующую задачу в ограниченном пуле потоков, не занимая
/// reactor-поток `silent-io`.
///
/// Очередь ограничена 256 задачами: при переполнении будущее ждёт, пока
/// освободится место, и не блокирует вызывающий поток. Паника задачи
/// пробрасывается в точку `await`.
pub fn spawn_blocking<F, T>(task: F) -> BlockingTask<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    BlockingTask::new(Box::new(task))
}
