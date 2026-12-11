mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use silent_app::{
    controller, App, AppError, Header, HeaderValue, Json, Method, Path, Query, Service, State,
    StatusCode,
};
use support::{block_on, body_text, header, request, request_json, request_with_headers};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct User {
    id: u64,
    name: String,
}

#[derive(Debug, Deserialize)]
struct CreateUser {
    name: String,
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    limit: Option<u32>,
}

#[derive(Clone, Default)]
struct Store {
    users: Arc<Mutex<HashMap<u64, User>>>,
}

struct UsersController;

#[controller("/users")]
impl UsersController {
    #[get("/")]
    async fn list(
        &self,
        State(store): State<Store>,
        Query(query): Query<ListQuery>,
    ) -> Result<Json<Vec<User>>, AppError> {
        let users = store.users.lock().map_err(lock_error)?;
        let limit = query.limit.unwrap_or(10) as usize;
        let mut values = users.values().cloned().collect::<Vec<_>>();
        values.sort_by_key(|user| user.id);
        values.truncate(limit);
        Ok(Json(values))
    }

    #[post("/")]
    async fn create(
        &self,
        State(store): State<Store>,
        Json(input): Json<CreateUser>,
        content_type: HeaderValue,
    ) -> Result<(StatusCode, Json<User>), AppError> {
        if content_type.as_bytes() != b"application/json" {
            return Err(AppError::unprocessable("expected application/json"));
        }
        let mut users = store.users.lock().map_err(lock_error)?;
        let id = users.len() as u64 + 1;
        let user = User {
            id,
            name: input.name,
        };
        users.insert(id, user.clone());
        Ok((StatusCode::CREATED, Json(user)))
    }

    #[get("/{id}")]
    async fn show(
        &self,
        State(store): State<Store>,
        Path(id): Path<u64>,
    ) -> Result<Json<User>, AppError> {
        let users = store.users.lock().map_err(lock_error)?;
        users
            .get(&id)
            .cloned()
            .map(Json)
            .ok_or_else(|| AppError::not_found(format!("user {id}")))
    }

    #[put("/{id}")]
    async fn update(
        &self,
        State(store): State<Store>,
        Path(id): Path<u64>,
        Json(input): Json<CreateUser>,
    ) -> Result<Json<User>, AppError> {
        let mut users = store.users.lock().map_err(lock_error)?;
        let user = users
            .get_mut(&id)
            .ok_or_else(|| AppError::not_found(format!("user {id}")))?;
        user.name = input.name;
        Ok(Json(user.clone()))
    }

    #[delete("/{id}")]
    async fn remove(
        &self,
        State(store): State<Store>,
        Path(id): Path<u64>,
    ) -> Result<StatusCode, AppError> {
        let mut users = store.users.lock().map_err(lock_error)?;
        match users.remove(&id) {
            Some(_) => Ok(StatusCode::NO_CONTENT),
            None => Err(AppError::not_found(format!("user {id}"))),
        }
    }

    #[get("/headers")]
    async fn headers(
        &self,
        x_token: Header<String>,
        user_agent: HeaderValue,
    ) -> Result<String, AppError> {
        let agent = user_agent.to_str().map_err(AppError::from)?;
        Ok(format!("{}:{agent}", x_token.0))
    }

    #[get("/plain")]
    async fn plain(&self) -> &'static str {
        "plain"
    }

    #[get("/static")]
    async fn static_route() -> String {
        "static".to_owned()
    }

    #[get("/failure")]
    async fn failure(&self) -> Result<Json<User>, AppError> {
        Err(AppError::forbidden("nope"))
    }
}

fn lock_error<T>(_error: std::sync::PoisonError<T>) -> AppError {
    AppError::internal("store lock poisoned")
}

struct DefaultController;

#[controller("/defaults")]
impl DefaultController {
    #[get]
    async fn index(&self) -> &'static str {
        "index"
    }

    #[patch]
    async fn patch(&self) -> StatusCode {
        StatusCode::NO_CONTENT
    }
}

fn app() -> App {
    App::new()
        .with_state(Store::default())
        .controller(UsersController)
        .controller(DefaultController)
}

#[test]
fn controller_registers_crud_routes() {
    let app = app();

    let created = block_on(app.call(request_json(Method::Post, "/users/", r#"{"name":"Ada"}"#)));
    assert_eq!(created.status, StatusCode::CREATED);
    let user: User = serde_json::from_slice(&created.body).expect("json");
    assert_eq!(
        user,
        User {
            id: 1,
            name: "Ada".to_owned()
        }
    );

    let shown = block_on(app.call(request(Method::Get, "/users/1")));
    assert_eq!(shown.status, StatusCode::OK);
    let user: User = serde_json::from_slice(&shown.body).expect("json");
    assert_eq!(user.name, "Ada");

    let updated = block_on(app.call(request_json(
        Method::Put,
        "/users/1",
        r#"{"name":"Ada Lovelace"}"#,
    )));
    assert_eq!(updated.status, StatusCode::OK);
    let user: User = serde_json::from_slice(&updated.body).expect("json");
    assert_eq!(user.name, "Ada Lovelace");

    let list = block_on(app.call(request(Method::Get, "/users?limit=1")));
    let users: Vec<User> = serde_json::from_slice(&list.body).expect("json");
    assert_eq!(users.len(), 1);

    let deleted = block_on(app.call(request(Method::Delete, "/users/1")));
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);

    let missing = block_on(app.call(request(Method::Get, "/users/1")));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(
        header(&missing, "content-type").as_deref(),
        Some("application/json")
    );
}

#[test]
fn controller_extracts_headers_and_plain_responses() {
    let mut headers = silent_app::Headers::new();
    headers.append_static("x-token", "secret").expect("token");
    headers
        .append_static("user-agent", "silent-test")
        .expect("agent");

    let app = app();
    let response = block_on(app.call(request_with_headers(
        Method::Get,
        "/users/headers",
        &[],
        headers,
    )));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "secret:silent-test");

    let plain = block_on(app.call(request(Method::Get, "/users/plain")));
    assert_eq!(body_text(&plain), "plain");

    let static_route = block_on(app.call(request(Method::Get, "/users/static")));
    assert_eq!(body_text(&static_route), "static");
}

#[test]
fn controller_propagates_errors() {
    let app = app();
    let response = block_on(app.call(request(Method::Get, "/users/failure")));
    assert_eq!(response.status, StatusCode::FORBIDDEN);
    let value: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(value["error"]["message"], "nope");
}

#[test]
fn controller_uses_default_root_path() {
    let app = app();

    let index = block_on(app.call(request(Method::Get, "/defaults")));
    assert_eq!(index.status, StatusCode::OK);
    assert_eq!(body_text(&index), "index");

    let patch = block_on(app.call(request(Method::Patch, "/defaults")));
    assert_eq!(patch.status, StatusCode::NO_CONTENT);
}

#[test]
fn controller_respects_methods() {
    let app = app();
    let response = block_on(app.call(request(Method::Patch, "/users/1")));
    assert_eq!(response.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        header(&response, "allow").as_deref(),
        Some("DELETE, GET, HEAD, OPTIONS, PUT")
    );
}
