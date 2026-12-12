use serde::{Deserialize, Serialize};
use serde_json::Value;
use silent_app::{injectable, App, Config, ConfigError, Injectable};
use tempfile::tempdir;

#[derive(Default)]
struct EnvGuard {
    keys: Vec<String>,
}

impl EnvGuard {
    fn set(&mut self, key: &str, value: &str) {
        std::env::set_var(key, value);
        self.keys.push(key.to_owned());
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for key in &self.keys {
            std::env::remove_var(key);
        }
    }
}

fn assert_send_sync_clone<T: Clone + Send + Sync + 'static>() {}

#[test]
fn config_is_clone_send_sync() {
    assert_send_sync_clone::<Config>();
}

#[test]
fn parses_env_prefix_nested_keys_and_scalars() {
    let mut env = EnvGuard::default();
    env.set("SILENT_CFG_TYPES_FOO_BAR", "hello");
    env.set("SILENT_CFG_TYPES_DB__HOST", "db.internal");
    env.set("SILENT_CFG_TYPES_DB__PORT", "5432");
    env.set("SILENT_CFG_TYPES_PORT", "8080");
    env.set("SILENT_CFG_TYPES_DEBUG", "true");
    env.set("SILENT_CFG_TYPES_RATIO", "0.75");
    env.set("SILENT_CFG_TYPESX_APPLE", "not-prefixed");
    env.set("SILENT_CFG_OTHER_VALUE", "ignored");

    let config = Config::from_env("SILENT_CFG_TYPES");

    assert_eq!(
        config.require::<String>("foo.bar").expect("foo.bar"),
        "hello"
    );
    assert_eq!(
        config.require::<String>("db.host").expect("db.host"),
        "db.internal"
    );
    assert_eq!(config.require::<u16>("db.port").expect("db.port"), 5432);
    assert_eq!(config.require::<u16>("port").expect("port"), 8080);
    assert!(config.require::<bool>("debug").expect("debug"));
    assert_eq!(config.require::<f64>("ratio").expect("ratio"), 0.75);
    assert!(!config.contains("apple"));
    assert!(!config.contains("x.apple"));
    assert!(!config.contains("other.value"));
    assert!(!config.contains("other"));
}

#[test]
fn env_prefix_collapses_underscore_runs_into_dots() {
    let mut env = EnvGuard::default();
    env.set("SILENT_CFG_RUNS_SERVICE__NAME", "api");
    env.set("SILENT_CFG_RUNS_A___B", "deep");

    let config = Config::from_env("SILENT_CFG_RUNS_");

    assert_eq!(
        config.require::<String>("service.name").expect("name"),
        "api"
    );
    assert_eq!(config.require::<String>("a.b").expect("deep"), "deep");
}

#[test]
fn missing_and_invalid_values_are_reported() {
    let config = Config::new()
        .set("port", "not-a-number")
        .set("enabled", false);

    assert!(matches!(config.get::<u16>("absent"), Ok(None)));
    assert!(matches!(
        config.require::<u16>("absent"),
        Err(ConfigError::Missing(key)) if key == "absent"
    ));
    assert!(matches!(
        config.require::<u16>("port"),
        Err(ConfigError::Invalid { key, .. }) if key == "port"
    ));
    assert!(!config.require::<bool>("enabled").expect("enabled"));
}

#[test]
fn defaults_do_not_override_existing_values() {
    let config = Config::new()
        .set("port", 9000)
        .with_default("port", 8080)
        .with_default("host", "127.0.0.1");

    assert_eq!(config.require::<u16>("port").expect("port"), 9000);
    assert_eq!(config.require::<String>("host").expect("host"), "127.0.0.1");
}

#[test]
fn merge_gives_priority_to_the_argument() {
    let base = Config::new().set("host", "localhost").set("port", 80);
    let overrides = Config::new().set("port", 443).set("tls", true);

    let merged = base.merge(overrides);

    assert_eq!(merged.require::<String>("host").expect("host"), "localhost");
    assert_eq!(merged.require::<u16>("port").expect("port"), 443);
    assert!(merged.require::<bool>("tls").expect("tls"));
}

#[test]
fn redacts_secrets_and_hides_them_in_debug() {
    let config = Config::new()
        .set("server.host", "127.0.0.1")
        .set("db.password", "hunter2")
        .set("auth.token", "tok_live")
        .set("client_secret", "shh")
        .set("api_key", "k-123");

    let redacted = config.redacted();

    assert_eq!(
        redacted.require::<String>("server.host").expect("host"),
        "127.0.0.1"
    );
    assert_eq!(
        redacted.require::<String>("db.password").expect("password"),
        "***"
    );
    assert_eq!(
        redacted.require::<String>("auth.token").expect("token"),
        "***"
    );
    assert_eq!(
        redacted.require::<String>("client_secret").expect("secret"),
        "***"
    );
    assert_eq!(redacted.require::<String>("api_key").expect("key"), "***");
    assert_eq!(redacted.len(), config.len());

    let debug = format!("{config:?}");
    assert!(!debug.contains("hunter2"));
    assert!(!debug.contains("tok_live"));
    assert!(!debug.contains("shh"));
    assert!(!debug.contains("k-123"));
    assert!(debug.contains("127.0.0.1"));
}

#[test]
fn entries_are_sorted_and_typed() {
    let config = Config::new().set("z", 1).set("a", 2).set("m.nested", true);
    let keys: Vec<&str> = config.entries().map(|(key, _)| key).collect();

    assert_eq!(keys, ["a", "m.nested", "z"]);
    assert_eq!(config.raw("a"), Some(&Value::from(2)));
    assert!(config.keys().any(|key| key == "m.nested"));
}

#[test]
fn reads_json_file_and_flattens_nested_objects() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"server":{"host":"0.0.0.0","port":9000},"features":{"auth":true},"ratio":0.5,"tags":["a","b"]}"#,
    )
    .expect("write");

    let config = Config::from_file(&path).expect("config");

    assert_eq!(
        config.require::<String>("server.host").expect("host"),
        "0.0.0.0"
    );
    assert_eq!(config.require::<u16>("server.port").expect("port"), 9000);
    assert!(config.require::<bool>("features.auth").expect("auth"));
    assert_eq!(config.require::<f64>("ratio").expect("ratio"), 0.5);
    assert_eq!(
        config.require::<Vec<String>>("tags").expect("tags"),
        vec!["a".to_owned(), "b".to_owned()]
    );
}

#[test]
fn json_file_overrides_programmatic_values() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"server":{"port":443}}"#).expect("write");

    let config = Config::new()
        .set("server.host", "localhost")
        .set("server.port", 80)
        .with_file(&path)
        .expect("with_file");

    assert_eq!(
        config.require::<String>("server.host").expect("host"),
        "localhost"
    );
    assert_eq!(config.require::<u16>("server.port").expect("port"), 443);
}

#[test]
fn reports_io_json_and_shape_errors() {
    let dir = tempdir().expect("tempdir");
    let missing_path = dir.path().join("missing.json");
    let invalid_path = dir.path().join("invalid.json");
    std::fs::write(&invalid_path, "{not json").expect("write");

    assert!(matches!(
        Config::from_file(&missing_path),
        Err(ConfigError::Io { .. })
    ));
    assert!(matches!(
        Config::from_file(&invalid_path),
        Err(ConfigError::Json { path: Some(path), .. }) if path == invalid_path
    ));
    assert!(matches!(
        Config::from_json(Value::Array(Vec::new())),
        Err(ConfigError::Json { path: None, .. })
    ));
    assert!(matches!(
        Config::from_json(Value::Object(Default::default())),
        Ok(config) if config.is_empty()
    ));
}

#[test]
fn app_exposes_optional_and_required_config_access() {
    let app = App::new().config(Config::new().set("port", 8080).set("name", "api"));

    assert_eq!(app.config_opt::<u16>("port"), Some(8080));
    assert_eq!(app.config_opt::<u16>("absent"), None);
    assert_eq!(app.config_require::<String>("name").expect("name"), "api");
    assert!(matches!(
        app.config_require::<u8>("absent"),
        Err(ConfigError::Missing(_))
    ));

    let bare = App::new();
    assert_eq!(bare.config_opt::<u16>("port"), None);
    assert!(matches!(
        bare.config_require::<u8>("port"),
        Err(ConfigError::Invalid { .. })
    ));
}

#[derive(Clone)]
struct Configured {
    port: u16,
    label: String,
}

#[injectable]
impl Configured {
    fn new(config: Config) -> Self {
        Self {
            port: config.get::<u16>("port").ok().flatten().unwrap_or(0),
            label: config
                .get::<String>("label")
                .ok()
                .flatten()
                .unwrap_or_default(),
        }
    }
}

#[test]
fn config_is_resolved_by_compile_di() {
    use silent_app::AppContext;

    let config = Config::new().set("port", 7000).set("label", "configured");
    let app = App::new()
        .config(config.clone())
        .provide_injectable::<Configured>()
        .expect("injectable");

    let service = app.state::<Configured>().expect("service");
    assert_eq!(service.port, 7000);
    assert_eq!(service.label, "configured");

    let context = AppContext::from_app(app);
    let injected = Config::inject(&context).expect("config");
    assert_eq!(injected, config);
}

#[test]
fn config_serializes_into_json_values() {
    #[derive(Serialize)]
    struct Payload {
        name: String,
    }

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct Input {
        name: String,
    }

    let config = Config::new().set(
        "payload",
        serde_json::to_value(Payload {
            name: "value".to_owned(),
        })
        .expect("value"),
    );

    assert_eq!(
        config.require::<Input>("payload").expect("payload"),
        Input {
            name: "value".to_owned()
        }
    );
}
