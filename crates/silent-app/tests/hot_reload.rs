mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use silent_app::{
    App, AppError, Config, ConfigError, HotConfig, Method, RequestContext, Service, StatusCode,
};
use support::{block_on, body_text, request};
use tempfile::tempdir;

fn assert_send_sync_clone<T: Clone + Send + Sync + 'static>() {}

fn config_v1() -> Config {
    Config::new().set("app.name", "v1").set("app.port", 8080)
}

fn config_v2() -> Config {
    Config::new().set("app.name", "v2").set("app.port", 9090)
}

#[test]
fn hot_config_is_send_sync_clone() {
    assert_send_sync_clone::<HotConfig>();
}

#[test]
fn new_current_and_version() {
    let hot = HotConfig::new(config_v1());
    assert_eq!(hot.version(), 1);
    assert_eq!(hot.generation(), 1);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v1"
    );
    assert_eq!(
        hot.current().require::<u16>("app.port").expect("port"),
        8080
    );
}

#[test]
fn reload_swaps_config_and_bumps_version() {
    let hot = HotConfig::new(config_v1());
    let next = hot.reload(config_v2());
    assert_eq!(next, 2);
    assert_eq!(hot.version(), 2);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v2"
    );
    let third = hot.swap(config_v1());
    assert_eq!(third, 3);
    assert_eq!(hot.generation(), 3);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v1"
    );
}

#[test]
fn clone_shares_state() {
    let hot = HotConfig::new(config_v1());
    let clone = hot.clone();
    hot.reload(config_v2());
    assert_eq!(clone.version(), 2);
    assert_eq!(
        clone.current().require::<String>("app.name").expect("name"),
        "v2"
    );
    clone.reload(config_v1());
    assert_eq!(hot.version(), 3);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v1"
    );
}

#[test]
fn concurrent_readers_observe_consistent_snapshots() {
    let hot = HotConfig::new(
        Config::new()
            .set("left", "1")
            .set("right", "1")
            .set("generation", "1"),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let hot = hot.clone();
        let stop = Arc::clone(&stop);
        readers.push(thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let snapshot = hot.current();
                let left = snapshot.require::<String>("left").expect("left");
                let right = snapshot.require::<String>("right").expect("right");
                let generation = snapshot
                    .require::<String>("generation")
                    .expect("generation");
                assert_eq!(left, right);
                assert_eq!(left, generation);
                assert!(left == "1" || left == "2");
                let version = hot.version();
                assert!(version >= 1);
            }
        }));
    }
    for index in 0..500u32 {
        let value = if index % 2 == 0 { "2" } else { "1" };
        hot.reload(
            Config::new()
                .set("left", value)
                .set("right", value)
                .set("generation", value),
        );
    }
    stop.store(true, Ordering::Relaxed);
    for handle in readers {
        handle.join().expect("reader thread");
    }
}

#[test]
fn reload_from_file_success_and_errors_are_atomic() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"app":{"name":"v2","port":9090}}"#).expect("write");

    let hot = HotConfig::new(config_v1());
    hot.reload_from_file(&path).expect("reload");
    assert_eq!(hot.version(), 2);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v2"
    );

    std::fs::write(&path, r#"{"app":{"name":"broken""#).expect("write");
    let error = hot.reload_from_file(&path).expect_err("invalid json");
    assert!(matches!(error, ConfigError::Json { .. }));
    assert_eq!(hot.version(), 2);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v2"
    );

    std::fs::write(&path, r#"{"app":{"name":"v3","port":7070}}"#).expect("write");
    let missing = dir.path().join("missing.json");
    let error = hot.reload_from_file(&missing).expect_err("missing file");
    assert!(matches!(error, ConfigError::Io { .. }));
    assert_eq!(hot.version(), 2);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v2"
    );

    hot.reload_from_file(&path).expect("reload again");
    assert_eq!(hot.version(), 3);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v3"
    );

    std::fs::write(&path, r#"["not","object"]"#).expect("write");
    let error = hot.reload_from_file(&path).expect_err("invalid root");
    assert!(matches!(error, ConfigError::Json { .. }));
    assert_eq!(hot.version(), 3);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "v3"
    );
}

#[test]
fn reload_if_changed_detects_content_changes() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"app":{"name":"alpha","port":1000}}"#).expect("write");

    let hot = HotConfig::from_file(&path).expect("from_file");
    assert_eq!(hot.version(), 1);
    assert_eq!(hot.tracked_path().as_deref(), Some(path.as_path()));
    assert!(!hot.reload_if_changed().expect("unchanged"));
    assert_eq!(hot.version(), 1);

    std::fs::write(&path, r#"{"app":{"name":"alpha","port":1000}} "#).expect("write");
    assert!(hot.reload_from_file_if_changed(&path).expect("changed"));
    assert_eq!(hot.version(), 2);
    assert!(!hot.reload_if_changed().expect("unchanged"));
    assert_eq!(hot.version(), 2);

    std::fs::write(&path, r#"{"app":{"name":"beta","port":2000}}"#).expect("write");
    assert!(hot.reload_if_changed().expect("changed"));
    assert_eq!(hot.version(), 3);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "beta"
    );

    std::fs::write(&path, r#"{"app":{"name":"gamma"#).expect("write");
    let error = hot.reload_if_changed().expect_err("broken");
    assert!(matches!(error, ConfigError::Json { .. }));
    assert_eq!(hot.version(), 3);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "beta"
    );

    std::fs::write(&path, r#"{"app":{"name":"gamma","port":3000}}"#).expect("write");
    assert!(hot.reload_if_changed().expect("fixed"));
    assert_eq!(hot.version(), 4);
    assert_eq!(
        hot.current().require::<String>("app.name").expect("name"),
        "gamma"
    );

    std::fs::remove_file(&path).expect("remove");
    let error = hot.reload_if_changed().expect_err("missing");
    assert!(matches!(error, ConfigError::Io { .. }));
    assert_eq!(hot.version(), 4);
}

#[test]
fn reload_if_changed_without_tracked_file_errors() {
    let hot = HotConfig::new(config_v1());
    let error = hot.reload_if_changed().expect_err("no file");
    assert!(matches!(error, ConfigError::Invalid { key, .. } if key == "config"));
    assert_eq!(hot.version(), 1);
}

#[test]
fn reload_from_file_if_changed_switches_tracked_file() {
    let dir = tempdir().expect("tempdir");
    let first = dir.path().join("first.json");
    let second = dir.path().join("second.json");
    std::fs::write(&first, r#"{"value":"one"}"#).expect("write");
    std::fs::write(&second, r#"{"value":"two"}"#).expect("write");

    let hot = HotConfig::from_file(&first).expect("from_file");
    assert!(!hot.reload_from_file_if_changed(&first).expect("same"));
    assert!(hot.reload_from_file_if_changed(&second).expect("switched"));
    assert_eq!(hot.version(), 2);
    assert_eq!(hot.tracked_path().as_deref(), Some(second.as_path()));
    assert_eq!(
        hot.current().require::<String>("value").expect("value"),
        "two"
    );
    assert!(!hot.reload_if_changed().expect("same"));
    std::fs::write(&first, r#"{"value":"three"}"#).expect("write");
    assert!(hot.reload_from_file_if_changed(&first).expect("back"));
    assert_eq!(
        hot.current().require::<String>("value").expect("value"),
        "three"
    );
}

#[test]
fn app_with_hot_config_reads_current_snapshot() {
    let hot = HotConfig::new(config_v1());
    let app = App::new()
        .with_hot_config(hot.clone())
        .get("/name", |ctx: RequestContext| async move {
            ctx.config_require::<String>("app.name")
                .map_err(|error| AppError::internal(error.to_string()))
        })
        .get("/pair", |ctx: RequestContext| async move {
            let snapshot = ctx
                .config()
                .ok_or_else(|| AppError::internal("no config"))?;
            let left: String = snapshot
                .require("left")
                .map_err(|error| AppError::internal(error.to_string()))?;
            let right: String = snapshot
                .require("right")
                .map_err(|error| AppError::internal(error.to_string()))?;
            Ok::<_, AppError>(format!("{left}-{right}"))
        });

    assert_eq!(
        app.config_require::<String>("app.name").expect("name"),
        "v1"
    );
    assert_eq!(app.config_opt::<u16>("app.port"), Some(8080));
    assert_eq!(app.config_opt::<u16>("missing"), None);
    assert_eq!(app.hot_config().expect("hot").version(), 1);

    let before = block_on(app.call(request(Method::Get, "/name")));
    assert_eq!(before.status, StatusCode::OK);
    assert_eq!(body_text(&before), "v1");

    hot.reload(config_v2());
    assert_eq!(
        app.config_require::<String>("app.name").expect("name"),
        "v2"
    );
    assert_eq!(app.config_opt::<u16>("app.port"), Some(9090));

    let after = block_on(app.call(request(Method::Get, "/name")));
    assert_eq!(after.status, StatusCode::OK);
    assert_eq!(body_text(&after), "v2");

    hot.reload(
        Config::new()
            .set("left", "a")
            .set("right", "a")
            .set("app.name", "v2"),
    );
    let pair = block_on(app.call(request(Method::Get, "/pair")));
    assert_eq!(body_text(&pair), "a-a");
}

#[test]
fn app_with_regular_config_keeps_fallback_behaviour() {
    let app = App::new()
        .config(config_v1())
        .get("/name", |ctx: RequestContext| async move {
            ctx.config_require::<String>("app.name")
                .map_err(|error| AppError::internal(error.to_string()))
        });
    assert_eq!(
        app.config_require::<String>("app.name").expect("name"),
        "v1"
    );
    assert_eq!(app.config_opt::<u16>("app.port"), Some(8080));
    assert_eq!(app.config_opt::<u16>("missing"), None);
    assert!(app.hot_config().is_none());
    let response = block_on(app.call(request(Method::Get, "/name")));
    assert_eq!(body_text(&response), "v1");
}

#[test]
fn app_without_config_reports_missing_registration() {
    let app = App::new();
    let error = app
        .config_require::<String>("app.name")
        .expect_err("missing");
    assert!(matches!(error, ConfigError::Invalid { key, .. } if key == "app.name"));
    let request = request(Method::Get, "/");
    let ctx = RequestContext::new(
        request,
        std::collections::HashMap::new(),
        std::collections::HashMap::new(),
        app.state_map().clone(),
    );
    assert!(ctx.config().is_none());
    assert!(ctx.config_opt::<String>("app.name").is_none());
    let error = ctx
        .config_require::<String>("app.name")
        .expect_err("missing");
    assert!(matches!(error, ConfigError::Invalid { key, .. } if key == "app.name"));
}

#[test]
fn request_context_reads_hot_config_and_fallback() {
    let hot = HotConfig::new(config_v1());
    let app = App::new()
        .with_hot_config(hot.clone())
        .config(Config::new().set("app.name", "stale"));
    let state = app.state_map().clone();

    let ctx = RequestContext::new(
        request(Method::Get, "/"),
        std::collections::HashMap::new(),
        std::collections::HashMap::new(),
        state.clone(),
    );
    assert_eq!(
        ctx.config_require::<String>("app.name").expect("name"),
        "v1"
    );
    assert_eq!(ctx.config_opt::<u16>("app.port"), Some(8080));
    assert_eq!(ctx.hot_config().expect("hot").version(), 1);

    hot.reload(config_v2());
    let ctx = RequestContext::new(
        request(Method::Get, "/"),
        std::collections::HashMap::new(),
        std::collections::HashMap::new(),
        state.clone(),
    );
    assert_eq!(
        ctx.config_require::<String>("app.name").expect("name"),
        "v2"
    );

    let plain = App::new().config(config_v1());
    let ctx = RequestContext::new(
        request(Method::Get, "/"),
        std::collections::HashMap::new(),
        std::collections::HashMap::new(),
        plain.state_map().clone(),
    );
    assert_eq!(
        ctx.config_require::<String>("app.name").expect("name"),
        "v1"
    );
    assert_eq!(ctx.config_opt::<u16>("app.port"), Some(8080));
}

#[test]
fn failed_reload_keeps_serving_previous_config() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"app":{"name":"v1"}}"#).expect("write");
    let hot = HotConfig::from_file(&path).expect("from_file");
    let app =
        App::new()
            .with_hot_config(hot.clone())
            .get("/name", |ctx: RequestContext| async move {
                ctx.config_require::<String>("app.name")
                    .map_err(|error| AppError::internal(error.to_string()))
            });

    std::fs::write(&path, r#"{"app":{"name":"broken""#).expect("write");
    let error = hot.reload_if_changed().expect_err("broken");
    assert!(matches!(error, ConfigError::Json { .. }));
    assert_eq!(hot.version(), 1);
    let response = block_on(app.call(request(Method::Get, "/name")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "v1");
    assert_eq!(
        app.config_require::<String>("app.name").expect("name"),
        "v1"
    );
}

#[test]
fn app_handles_requests_while_reloading_across_threads() {
    let hot = HotConfig::new(
        Config::new()
            .set("left", "1")
            .set("right", "1")
            .set("app.name", "1"),
    );
    let app =
        App::new()
            .with_hot_config(hot.clone())
            .get("/pair", |ctx: RequestContext| async move {
                let snapshot = ctx
                    .config()
                    .ok_or_else(|| AppError::internal("no config"))?;
                let left: String = snapshot
                    .require("left")
                    .map_err(|error| AppError::internal(error.to_string()))?;
                let right: String = snapshot
                    .require("right")
                    .map_err(|error| AppError::internal(error.to_string()))?;
                Ok::<_, AppError>(format!("{left}-{right}"))
            });

    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for _ in 0..4 {
        let app = app.clone();
        let stop = Arc::clone(&stop);
        workers.push(thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let response = block_on(app.call(request(Method::Get, "/pair")));
                assert_eq!(response.status, StatusCode::OK);
                let body = body_text(&response);
                assert!(body == "1-1" || body == "2-2", "unexpected body: {body}");
            }
        }));
    }

    for index in 0..300u32 {
        let value = if index % 2 == 0 { "2" } else { "1" };
        hot.reload(
            Config::new()
                .set("left", value)
                .set("right", value)
                .set("app.name", value),
        );
    }
    stop.store(true, Ordering::Relaxed);
    for worker in workers {
        worker.join().expect("worker thread");
    }
    let version = hot.version();
    assert_eq!(version, 301);
}
