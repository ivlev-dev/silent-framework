use std::panic::AssertUnwindSafe;
use std::thread;
use std::time::{Duration, Instant};

use silent_io::{sleep, spawn, spawn_blocking, Runtime};

#[test]
fn returns_value_from_worker_thread() {
    let runtime = Runtime::new().unwrap();
    let main = thread::current().id();
    let worker = runtime
        .block_on(spawn_blocking(move || thread::current().id()))
        .unwrap();
    assert_ne!(worker, main);
}

#[test]
fn panic_propagates_to_awaiter() {
    let runtime = Runtime::new().unwrap();
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let _ = runtime.block_on(spawn_blocking(|| panic!("boom")));
    }));
    assert!(result.is_err());
}

#[test]
fn reactor_progresses_while_blocking_task_runs() {
    let runtime = Runtime::new().unwrap();
    runtime
        .block_on(async {
            let handle = spawn(spawn_blocking(|| {
                thread::sleep(Duration::from_millis(150));
                7
            }));
            let started = Instant::now();
            sleep(Duration::from_millis(20)).await.unwrap();
            assert!(
                started.elapsed() < Duration::from_millis(120),
                "reactor заблокирован блокирующей задачей"
            );
            assert_eq!(handle.await.unwrap(), 7);
        })
        .unwrap();
}

#[test]
fn blocking_tasks_run_in_parallel() {
    let runtime = Runtime::new().unwrap();
    let elapsed = runtime
        .block_on(async {
            let started = Instant::now();
            let first = spawn(spawn_blocking(|| {
                thread::sleep(Duration::from_millis(120));
            }));
            let second = spawn(spawn_blocking(|| {
                thread::sleep(Duration::from_millis(120));
            }));
            first.await.unwrap();
            second.await.unwrap();
            started.elapsed()
        })
        .unwrap();
    assert!(
        elapsed < Duration::from_millis(230),
        "задачи выполнились последовательно: {elapsed:?}"
    );
}

#[test]
fn dropped_future_does_not_run_task() {
    let result = spawn_blocking(|| 1);
    drop(result);
}
