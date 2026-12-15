mod support;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use silent_app::{
    controller, App, AppError, Clock, FromRequest, MemorySessionStore, Method, Request, Response,
    SameSite, Service, Session, SessionConfig, SessionData, SessionError, SessionMiddleware,
    SessionStore, StatusCode,
};
use support::{block_on, body_text, header, request, request_with_headers};

fn session_app() -> App {
    App::new().with_sessions(SessionConfig::new(b"test-session-secret".to_vec()).secure(true))
}

fn request_with_cookie(target: &str, cookie: &str) -> Request {
    let mut headers = silent_app::Headers::new();
    headers.append_str("cookie", cookie).expect("cookie header");
    support::request_with_headers(Method::Get, target, b"", headers)
}

fn session_cookie_value(response: &Response) -> Option<String> {
    response
        .headers
        .get_all_str("set-cookie")
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("silent_session="))
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim_start_matches("silent_session=")
                .to_owned()
        })
}

fn session_cookie_header(response: &Response) -> Option<String> {
    response
        .headers
        .get_all_str("set-cookie")
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("silent_session="))
        .map(str::to_owned)
}

#[test]
fn session_set_get_remove_clear() {
    let app = session_app().get("/", |ctx: silent_app::RequestContext| async move {
        let session = Session::from_request(&ctx)?;
        session.set("user", "ada")?;
        let user: Option<String> = session.get("user")?;
        session.set("counter", 7)?;
        session.remove("counter");
        let counter: Option<i32> = session.get("counter")?;
        session.clear();
        session.set("after_clear", true)?;
        Ok::<_, AppError>(format!("{user:?}:{counter:?}:{}", session.len()))
    });

    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "Some(\"ada\"):None:1");
    assert!(session_cookie_value(&response).is_some());
}

#[test]
fn new_session_sets_hardened_cookie() {
    let app = App::new()
        .with_sessions(
            SessionConfig::new(b"secret".to_vec())
                .cookie_name("sid")
                .ttl(Duration::from_secs(120))
                .same_site(SameSite::Strict)
                .secure(true)
                .http_only(true)
                .path("/app"),
        )
        .get("/", |_ctx: silent_app::RequestContext| async move { "ok" });

    let response = block_on(app.call(request(Method::Get, "/")));
    let cookie = response
        .headers
        .get_all_str("set-cookie")
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("sid="))
        .expect("session cookie")
        .to_owned();
    assert!(cookie.contains("; Path=/app"));
    assert!(cookie.contains("; Max-Age=120"));
    assert!(cookie.contains("; HttpOnly"));
    assert!(cookie.contains("; Secure"));
    assert!(cookie.contains("; SameSite=Strict"));
    let value = cookie
        .split(';')
        .next()
        .and_then(|pair| pair.split_once('='))
        .map(|(_, value)| value)
        .unwrap_or_default();
    assert_eq!(value.matches('.').count(), 1);
}

#[test]
fn session_persists_between_requests() {
    let app = session_app()
        .get("/login", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            session.set("user", "ada")?;
            Ok::<_, AppError>("logged in")
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{}:{user:?}", session.is_new()))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let value = session_cookie_value(&login).expect("cookie");
    let me = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&me), "false:Some(\"ada\")");
    assert!(session_cookie_header(&me).is_none());
}

#[test]
fn session_regenerate_rotates_id_and_invalidates_old() {
    let app = session_app()
        .get("/login", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.set("user", "ada")?;
            Ok::<_, AppError>("ok")
        })
        .get("/regen", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let before = session.id();
            session.regenerate()?;
            let after = session.id();
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{}:{}:{user:?}", before == after, session.is_new()))
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{}:{user:?}", session.is_new()))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let old_value = session_cookie_value(&login).expect("cookie");
    let regen = block_on(app.call(request_with_cookie(
        "/regen",
        &format!("silent_session={old_value}"),
    )));
    assert_eq!(body_text(&regen), "false:true:Some(\"ada\")");
    let new_value = session_cookie_value(&regen).expect("rotated cookie");
    assert_ne!(old_value, new_value);

    let me = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={new_value}"),
    )));
    assert_eq!(body_text(&me), "false:Some(\"ada\")");

    let stale = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={old_value}"),
    )));
    assert_eq!(body_text(&stale), "true:None");
}

#[test]
fn session_destroy_expires_cookie_and_store() {
    let app = session_app()
        .get("/login", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.set("user", "ada")?;
            Ok::<_, AppError>("ok")
        })
        .get("/logout", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.destroy();
            Ok::<_, AppError>("bye")
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{}:{user:?}", session.is_new()))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let value = session_cookie_value(&login).expect("cookie");
    let logout = block_on(app.call(request_with_cookie(
        "/logout",
        &format!("silent_session={value}"),
    )));
    let cookie = session_cookie_header(&logout).expect("expiry cookie");
    assert!(cookie.contains("Max-Age=0"));

    let me = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&me), "true:None");
}

#[test]
fn tampered_or_unsigned_cookie_starts_new_session() {
    let app = session_app().get("/me", |ctx: silent_app::RequestContext| async move {
        let session = Session::from_request(&ctx)?;
        Ok::<_, AppError>(format!("{}:{}", session.is_new(), session.len()))
    });

    let first = block_on(app.call(request(Method::Get, "/me")));
    let value = session_cookie_value(&first).expect("cookie");
    let (id, signature) = value.split_once('.').expect("signed cookie");
    let mut tampered_id = id.chars().collect::<Vec<_>>();
    tampered_id[0] = if tampered_id[0] == 'A' { 'B' } else { 'A' };
    let tampered = format!(
        "{}.{signature}",
        tampered_id.into_iter().collect::<String>()
    );

    let response = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={tampered}"),
    )));
    assert_eq!(body_text(&response), "true:0");
    assert!(session_cookie_value(&response).is_some());

    let unsigned = block_on(app.call(request_with_cookie("/me", "silent_session=raw-session-id")));
    assert_eq!(body_text(&unsigned), "true:0");

    let wrong_signature = block_on(app.call(request_with_cookie("/me", "silent_session=abc.def")));
    assert_eq!(body_text(&wrong_signature), "true:0");
}

struct FakeClock {
    now: Mutex<Instant>,
}

impl FakeClock {
    fn new() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
        }
    }

    fn advance(&self, duration: Duration) {
        let mut now = self.now.lock().expect("clock");
        *now += duration;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        *self.now.lock().expect("clock")
    }
}

#[test]
fn expired_session_starts_new_session() {
    let clock = Arc::new(FakeClock::new());
    let store = MemorySessionStore::with_clock(Arc::clone(&clock), 100);
    let app = App::new()
        .with_session_store(
            SessionConfig::new(b"secret".to_vec()).ttl(Duration::from_secs(60)),
            store.clone(),
        )
        .get("/login", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.set("user", "ada")?;
            Ok::<_, AppError>("ok")
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{}:{user:?}", session.is_new()))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let value = session_cookie_value(&login).expect("cookie");
    assert_eq!(store.len(), 1);

    clock.advance(Duration::from_secs(61));
    let me = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&me), "true:None");
}

#[test]
fn session_ttl_sets_max_age() {
    let app = App::new()
        .with_sessions(SessionConfig::new(b"secret".to_vec()).ttl(Duration::from_secs(900)))
        .get("/", |_ctx: silent_app::RequestContext| async move { "ok" });

    let response = block_on(app.call(request(Method::Get, "/")));
    let cookie = session_cookie_header(&response).expect("cookie");
    assert!(cookie.contains("Max-Age=900"));
}

#[test]
fn memory_store_enforces_capacity_and_cleanup() {
    let clock = Arc::new(FakeClock::new());
    let store = MemorySessionStore::with_clock(Arc::clone(&clock), 2);
    let mut first = silent_app::SessionData::new();
    first.insert("n", serde_json::json!(1));
    let mut second = silent_app::SessionData::new();
    second.insert("n", serde_json::json!(2));
    let mut third = silent_app::SessionData::new();
    third.insert("n", serde_json::json!(3));

    store.save("one", first, Duration::from_secs(10));
    clock.advance(Duration::from_secs(1));
    store.save("two", second, Duration::from_secs(10));
    clock.advance(Duration::from_secs(1));
    store.save("three", third, Duration::from_secs(10));

    assert!(store.len() <= 2);
    assert!(store.load("one").is_none());
    assert!(store.load("three").is_some());

    clock.advance(Duration::from_secs(20));
    store.cleanup();
    assert!(store.is_empty());
}

#[test]
fn store_regenerate_moves_data() {
    let store = MemorySessionStore::new();
    let mut data = silent_app::SessionData::new();
    data.insert("user", serde_json::json!("ada"));
    store.save("old", data, Duration::from_secs(60));

    assert!(store.regenerate("old", "new", Duration::from_secs(60)));
    assert!(store.load("old").is_none());
    let moved = store.load("new").expect("regenerated entry");
    assert_eq!(moved.get("user"), Some(&serde_json::json!("ada")));
    assert!(!store.regenerate("missing", "next", Duration::from_secs(60)));
}

#[test]
fn multiple_cookies_do_not_confuse_session() {
    let app = session_app()
        .get("/login", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.set("user", "ada")?;
            Ok::<_, AppError>("ok")
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{user:?}"))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let value = session_cookie_value(&login).expect("cookie");
    let me = block_on(app.call(request_with_cookie(
        "/me",
        &format!("theme=dark; silent_session={value}; lang=ru"),
    )));
    assert_eq!(body_text(&me), "Some(\"ada\")");
}

#[test]
fn concurrent_requests_get_distinct_sessions() {
    let app = session_app().get("/me", |ctx: silent_app::RequestContext| async move {
        let session = Session::from_request(&ctx)?;
        session.set("user", "ada")?;
        Ok::<_, AppError>(session.id())
    });

    let handles = (0..16)
        .map(|_| {
            let app = app.clone();
            std::thread::spawn(move || {
                let response = block_on(app.call(request(Method::Get, "/me")));
                assert_eq!(response.status, StatusCode::OK);
                session_cookie_value(&response).expect("cookie")
            })
        })
        .collect::<Vec<_>>();

    let values = handles
        .into_iter()
        .filter_map(|handle| handle.join().ok())
        .collect::<HashSet<_>>();
    assert_eq!(values.len(), 16);
}

#[test]
fn session_data_limit_is_enforced() {
    let app = App::new()
        .with_sessions(SessionConfig::new(b"secret".to_vec()).max_data_size(64))
        .get("/", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            session.set("big", "x".repeat(256))?;
            Ok::<_, AppError>("ok")
        });

    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::CONTENT_TOO_LARGE);
}

struct SessionController;

#[controller("/account")]
impl SessionController {
    #[get("/me")]
    async fn me(&self, session: Session) -> Result<String, AppError> {
        let user: Option<String> = session.get("user")?;
        Ok(format!("{user:?}"))
    }

    #[post("/login")]
    async fn login(&self, session: Session) -> Result<String, AppError> {
        session.set("user", "ada")?;
        Ok("logged in".to_owned())
    }
}

#[test]
fn controller_supports_session_extractor() {
    let app = session_app().controller(SessionController);
    let login = block_on(app.call(support::request(Method::Post, "/account/login")));
    let value = session_cookie_value(&login).expect("cookie");
    let me = block_on(app.call(request_with_cookie(
        "/account/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&me), "Some(\"ada\")");
}

#[test]
fn session_store_replaces_previous_session_middleware() {
    let app = App::new()
        .with_sessions(SessionConfig::new(b"secret".to_vec()))
        .session_store(MemorySessionStore::new())
        .get("/", |_ctx: silent_app::RequestContext| async move { "ok" });

    let response = block_on(app.call(request(Method::Get, "/")));
    let cookies = response
        .headers
        .get_all_str("set-cookie")
        .filter(|value| {
            value
                .to_str()
                .is_ok_and(|value| value.starts_with("silent_session="))
        })
        .count();
    assert_eq!(cookies, 1);
}

#[test]
fn read_only_new_session_issues_cookie() {
    let app = session_app().get("/", |_ctx: silent_app::RequestContext| async move { "ok" });
    let response = block_on(app.call(request_with_headers(
        Method::Get,
        "/",
        b"",
        silent_app::Headers::new(),
    )));
    assert!(session_cookie_header(&response).is_some());
    assert!(header(&response, "content-type").is_some());
}

#[test]
fn missing_secret_is_rejected_by_validation_and_try_constructors() {
    let config = SessionConfig::default();
    assert_eq!(config.validate(), Err(SessionError::MissingSecret));
    assert!(matches!(
        SessionMiddleware::try_new(config.clone(), MemorySessionStore::new()),
        Err(SessionError::MissingSecret)
    ));
    let store: Arc<dyn SessionStore> = Arc::new(MemorySessionStore::new());
    assert!(matches!(
        SessionMiddleware::try_with_shared_store(config, store),
        Err(SessionError::MissingSecret)
    ));

    let weak = SessionConfig::new(b"short".to_vec()).min_secret_len(16);
    assert_eq!(weak.validate(), Err(SessionError::WeakSecret { min: 16 }));
    assert!(SessionConfig::new(b"0123456789abcdef".to_vec())
        .min_secret_len(16)
        .validate()
        .is_ok());
    assert_eq!(
        SessionError::MissingSecret.message(),
        "session secret must not be empty; use try_new"
    );
    assert!(matches!(
        AppError::from(SessionError::MissingSecret),
        AppError::Internal(message) if message.contains("secret")
    ));
}

#[test]
#[should_panic(expected = "session secret must not be empty; use try_new")]
fn legacy_constructor_panics_on_empty_secret() {
    App::new().with_sessions(SessionConfig::default());
}

#[test]
fn idle_timeout_expires_after_inactivity() {
    let clock = Arc::new(FakeClock::new());
    let store = MemorySessionStore::with_clock(Arc::clone(&clock), 100);
    let app = App::new()
        .with_session_store(
            SessionConfig::new(b"secret".to_vec())
                .ttl(Duration::from_secs(600))
                .idle_timeout(Duration::from_secs(10)),
            store,
        )
        .get("/login", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.set("user", "ada")?;
            Ok::<_, AppError>("ok")
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{}:{user:?}", session.is_new()))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let value = session_cookie_value(&login).expect("cookie");
    clock.advance(Duration::from_secs(11));
    let expired = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&expired), "true:None");
}

#[test]
fn idle_timeout_is_extended_by_activity_but_absolute_ttl_is_not() {
    let clock = Arc::new(FakeClock::new());
    let store = MemorySessionStore::with_clock(Arc::clone(&clock), 100);
    let app = App::new()
        .with_session_store(
            SessionConfig::new(b"secret".to_vec())
                .ttl(Duration::from_secs(60))
                .idle_timeout(Duration::from_secs(10)),
            store,
        )
        .get("/login", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.set("user", "ada")?;
            Ok::<_, AppError>("ok")
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            session.set("touched", true)?;
            Ok::<_, AppError>(format!("{}:{user:?}", session.is_new()))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let value = session_cookie_value(&login).expect("cookie");
    let cookie = format!("silent_session={value}");
    for _ in 0..6 {
        clock.advance(Duration::from_secs(9));
        let response = block_on(app.call(request_with_cookie("/me", &cookie)));
        assert_eq!(body_text(&response), "false:Some(\"ada\")");
    }
    clock.advance(Duration::from_secs(9));
    let expired = block_on(app.call(request_with_cookie("/me", &cookie)));
    assert_eq!(body_text(&expired), "true:None");
}

#[test]
fn zero_idle_timeout_disables_idle_expiry() {
    let clock = Arc::new(FakeClock::new());
    let store = MemorySessionStore::with_clock(Arc::clone(&clock), 100);
    let app = App::new()
        .with_session_store(
            SessionConfig::new(b"secret".to_vec())
                .ttl(Duration::from_secs(60))
                .idle_timeout(Duration::ZERO),
            store,
        )
        .get("/login", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.set("user", "ada")?;
            Ok::<_, AppError>("ok")
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{}:{user:?}", session.is_new()))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let value = session_cookie_value(&login).expect("cookie");
    clock.advance(Duration::from_secs(55));
    let alive = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&alive), "false:Some(\"ada\")");
    clock.advance(Duration::from_secs(6));
    let expired = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&expired), "true:None");
}

#[test]
fn rotate_for_privilege_change_invalidates_old_id() {
    let app = session_app()
        .get("/login", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            session.set("user", "ada")?;
            session.set("role", "guest")?;
            Ok::<_, AppError>("ok")
        })
        .get("/admin", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let before = session.id();
            session.rotate_for_privilege_change()?;
            session.set("role", "admin")?;
            let after = session.id();
            Ok::<_, AppError>(format!("{}:{}", before == after, session.is_new()))
        })
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            let role: Option<String> = session.get("role")?;
            Ok::<_, AppError>(format!("{}:{user:?}:{role:?}", session.is_new()))
        });

    let login = block_on(app.call(request(Method::Get, "/login")));
    let old_value = session_cookie_value(&login).expect("cookie");
    let rotated = block_on(app.call(request_with_cookie(
        "/admin",
        &format!("silent_session={old_value}"),
    )));
    assert_eq!(body_text(&rotated), "false:true");
    let new_value = session_cookie_value(&rotated).expect("rotated cookie");
    assert_ne!(old_value, new_value);

    let stale = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={old_value}"),
    )));
    assert_eq!(body_text(&stale), "true:None:None");

    let fresh = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={new_value}"),
    )));
    assert_eq!(body_text(&fresh), "false:Some(\"ada\"):Some(\"admin\")");

    let second = block_on(app.call(request_with_cookie(
        "/admin",
        &format!("silent_session={new_value}"),
    )));
    let second_value = session_cookie_value(&second).expect("second rotated cookie");
    assert_ne!(new_value, second_value);
    let fresh_again = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={second_value}"),
    )));
    assert_eq!(
        body_text(&fresh_again),
        "false:Some(\"ada\"):Some(\"admin\")"
    );
    let stale_again = block_on(app.call(request_with_cookie(
        "/me",
        &format!("silent_session={new_value}"),
    )));
    assert_eq!(body_text(&stale_again), "true:None:None");

    let brand_new = block_on(app.call(request(Method::Get, "/admin")));
    assert_eq!(body_text(&brand_new), "false:true");
    assert!(session_cookie_value(&brand_new).is_some());
}

#[derive(Clone)]
struct SharedStore {
    entries: Arc<Mutex<HashMap<String, (SessionData, Instant)>>>,
}

impl SharedStore {
    fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn len(&self) -> usize {
        self.entries.lock().expect("entries").len()
    }
}

impl SessionStore for SharedStore {
    fn load(&self, id: &str) -> Option<SessionData> {
        let now = Instant::now();
        let mut entries = self.entries.lock().expect("entries");
        match entries.get(id) {
            Some((data, expires_at)) if *expires_at > now => Some(data.clone()),
            Some(_) => {
                entries.remove(id);
                None
            }
            None => None,
        }
    }

    fn save(&self, id: &str, data: SessionData, ttl: Duration) {
        let now = Instant::now();
        let expires_at = now.checked_add(ttl).unwrap_or(now);
        self.entries
            .lock()
            .expect("entries")
            .insert(id.to_owned(), (data, expires_at));
    }

    fn destroy(&self, id: &str) {
        self.entries.lock().expect("entries").remove(id);
    }
}

#[test]
fn shared_external_store_works_across_middleware_instances() {
    let store = SharedStore::new();
    let config = SessionConfig::new(b"shared-store-secret".to_vec());
    let shared: Arc<dyn SessionStore> = Arc::new(store.clone());
    assert!(SessionMiddleware::try_with_shared_store(config.clone(), Arc::clone(&shared)).is_ok());

    let app_one = App::new()
        .with_session_store(config.clone(), store.clone())
        .get("/login", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            session.set("user", "ada")?;
            Ok::<_, AppError>("ok")
        })
        .get("/regen", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            session.regenerate()?;
            Ok::<_, AppError>("regenerated")
        });
    let app_two = App::new()
        .with_session_store(config, store.clone())
        .get("/me", |ctx: silent_app::RequestContext| async move {
            let session = Session::from_request(&ctx)?;
            let user: Option<String> = session.get("user")?;
            Ok::<_, AppError>(format!("{}:{user:?}", session.is_new()))
        })
        .get("/logout", |ctx: silent_app::RequestContext| async move {
            Session::from_request(&ctx)?.destroy();
            Ok::<_, AppError>("bye")
        });

    let login = block_on(app_one.call(request(Method::Get, "/login")));
    let value = session_cookie_value(&login).expect("cookie");
    assert_eq!(store.len(), 1);

    let me = block_on(app_two.call(request_with_cookie(
        "/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&me), "false:Some(\"ada\")");

    let regen = block_on(app_one.call(request_with_cookie(
        "/regen",
        &format!("silent_session={value}"),
    )));
    let new_value = session_cookie_value(&regen).expect("rotated cookie");
    assert_ne!(value, new_value);
    assert_eq!(store.len(), 1);

    let stale = block_on(app_two.call(request_with_cookie(
        "/me",
        &format!("silent_session={value}"),
    )));
    assert_eq!(body_text(&stale), "true:None");
    let fresh = block_on(app_two.call(request_with_cookie(
        "/me",
        &format!("silent_session={new_value}"),
    )));
    assert_eq!(body_text(&fresh), "false:Some(\"ada\")");

    let before_logout = store.len();
    let logout = block_on(app_two.call(request_with_cookie(
        "/logout",
        &format!("silent_session={new_value}"),
    )));
    assert!(session_cookie_header(&logout)
        .expect("expiry cookie")
        .contains("Max-Age=0"));
    assert_eq!(store.len(), before_logout - 1);
    let after_logout = block_on(app_two.call(request_with_cookie(
        "/me",
        &format!("silent_session={new_value}"),
    )));
    assert_eq!(body_text(&after_logout), "true:None");
}

#[test]
fn memory_store_idle_policy_preserves_absolute_ttl() {
    let clock = Arc::new(FakeClock::new());
    let store = MemorySessionStore::with_clock(Arc::clone(&clock), 10);
    let policy = silent_app::SessionPolicy {
        ttl: Duration::from_secs(100),
        idle_timeout: Duration::from_secs(10),
    };
    let mut data = SessionData::new();
    data.insert("user", serde_json::json!("ada"));
    store.save_with_policy("sid", data, policy);

    clock.advance(Duration::from_secs(8));
    assert!(store.touch("sid", policy));
    clock.advance(Duration::from_secs(8));
    assert!(store.load_with_policy("sid", policy).is_some());
    assert!(store.touch("sid", policy));

    for _ in 0..10 {
        clock.advance(Duration::from_secs(8));
        assert!(store.touch("sid", policy));
    }
    clock.advance(Duration::from_secs(20));
    assert!(store.load_with_policy("sid", policy).is_none());
    assert!(store.load("sid").is_none());
}
