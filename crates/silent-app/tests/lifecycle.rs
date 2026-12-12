mod support;

use std::future::Ready;
use std::sync::{Arc, Mutex};

use silent_app::{App, AppError};
use support::block_on;

type Log = Arc<Mutex<Vec<&'static str>>>;

fn record(log: &Log, name: &'static str) -> impl Fn() -> Ready<Result<(), AppError>> + Send + Sync {
    let log = Arc::clone(log);
    move || {
        match log.lock() {
            Ok(mut entries) => entries.push(name),
            Err(poisoned) => poisoned.into_inner().push(name),
        }
        std::future::ready(Ok(()))
    }
}

fn fail(name: &'static str) -> impl Fn() -> Ready<Result<(), AppError>> + Send + Sync {
    move || std::future::ready(Err(AppError::internal(name)))
}

fn entries(log: &Log) -> Vec<&'static str> {
    match log.lock() {
        Ok(entries) => entries.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

#[test]
fn startup_runs_in_registration_order_and_shutdown_reverses_it() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let app = App::new()
        .on_startup(record(&log, "start-1"))
        .on_startup(record(&log, "start-2"))
        .on_shutdown(record(&log, "stop-1"))
        .on_shutdown(record(&log, "stop-2"));

    block_on(app.startup()).expect("startup");
    assert_eq!(entries(&log), ["start-1", "start-2"]);

    block_on(app.shutdown()).expect("shutdown");
    assert_eq!(entries(&log), ["start-1", "start-2", "stop-2", "stop-1"]);
}

#[test]
fn startup_error_stops_the_chain() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let app = App::new()
        .on_startup(record(&log, "first"))
        .on_startup(fail("boom"))
        .on_startup(record(&log, "third"));

    let result = block_on(app.startup());

    assert!(result.is_err());
    assert_eq!(entries(&log), ["first"]);
}

#[test]
fn shutdown_error_does_not_block_remaining_hooks() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let app = App::new()
        .on_shutdown(record(&log, "first"))
        .on_shutdown(fail("first-failure"))
        .on_shutdown(record(&log, "third"))
        .on_shutdown(fail("second-failure"));

    let errors = block_on(app.shutdown()).expect_err("errors");

    assert_eq!(errors.len(), 2);
    assert!(!errors.is_empty());
    assert_eq!(errors.errors().len(), 2);
    assert_eq!(entries(&log), ["third", "first"]);
}

#[test]
fn clones_share_registered_hooks() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let app = App::new().on_startup(record(&log, "start"));

    block_on(app.clone().startup()).expect("clone startup");
    block_on(app.startup()).expect("original startup");

    assert_eq!(entries(&log), ["start", "start"]);
}

#[test]
fn empty_hooks_are_successful() {
    let app = App::new();

    block_on(app.startup()).expect("startup");
    block_on(app.shutdown()).expect("shutdown");
}

#[test]
fn scope_and_mount_preserve_hook_order() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let mounted = App::new().on_startup(record(&log, "mounted"));

    let app = App::new()
        .on_startup(record(&log, "outer-1"))
        .scope("/api", |app| app.on_startup(record(&log, "scope")))
        .mount("/mounted", mounted)
        .on_startup(record(&log, "outer-2"));

    block_on(app.startup()).expect("startup");

    assert_eq!(entries(&log), ["outer-1", "scope", "mounted", "outer-2"]);
}

#[test]
fn hooks_can_capture_shared_state() {
    let counter = Arc::new(Mutex::new(0_u32));
    let startup_counter = Arc::clone(&counter);
    let shutdown_counter = Arc::clone(&counter);

    let app = App::new()
        .on_startup(move || {
            let counter = Arc::clone(&startup_counter);
            async move {
                match counter.lock() {
                    Ok(mut value) => *value += 1,
                    Err(poisoned) => *poisoned.into_inner() += 1,
                }
                Ok(())
            }
        })
        .on_shutdown(move || {
            let counter = Arc::clone(&shutdown_counter);
            async move {
                match counter.lock() {
                    Ok(mut value) => *value += 1,
                    Err(poisoned) => *poisoned.into_inner() += 1,
                }
                Ok(())
            }
        });

    block_on(app.startup()).expect("startup");
    block_on(app.shutdown()).expect("shutdown");

    assert_eq!(counter.lock().map(|value| *value).unwrap_or_default(), 2);
}
