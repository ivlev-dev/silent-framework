use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use silent_app::{controller, App, AppError, Json, Path, Query, RequestContext, State, StatusCode};
use silent_httpd::HttpServer;
use silent_io::Runtime;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct User {
    id: u64,
    name: String,
    email: String,
}

#[derive(Debug, Deserialize)]
struct CreateUser {
    name: String,
    email: String,
}

#[derive(Debug, Default, Deserialize)]
struct Page {
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Clone, Default)]
struct Store {
    users: Arc<Mutex<HashMap<u64, User>>>,
    next_id: Arc<Mutex<u64>>,
}

impl Store {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<u64, User>>, AppError> {
        self.users
            .lock()
            .map_err(|_| AppError::internal("user store lock poisoned"))
    }

    fn next_id(&self) -> Result<u64, AppError> {
        let mut next = self
            .next_id
            .lock()
            .map_err(|_| AppError::internal("id lock poisoned"))?;
        *next += 1;
        Ok(*next)
    }
}

struct UsersController;

#[controller("/users")]
impl UsersController {
    #[get("/")]
    async fn list(
        &self,
        State(store): State<Store>,
        Query(page): Query<Page>,
    ) -> Result<Json<Vec<User>>, AppError> {
        let users = store.lock()?;
        let mut values = users.values().cloned().collect::<Vec<_>>();
        values.sort_by_key(|user| user.id);
        let offset = page.offset.unwrap_or(0);
        let limit = page.limit.unwrap_or(20);
        Ok(Json(values.into_iter().skip(offset).take(limit).collect()))
    }

    #[post("/")]
    async fn create(
        &self,
        State(store): State<Store>,
        Json(input): Json<CreateUser>,
    ) -> Result<(StatusCode, Json<User>), AppError> {
        if input.name.trim().is_empty() {
            return Err(AppError::unprocessable("name must not be empty"));
        }
        let id = store.next_id()?;
        let user = User {
            id,
            name: input.name,
            email: input.email,
        };
        store.lock()?.insert(id, user.clone());
        Ok((StatusCode::CREATED, Json(user)))
    }

    #[get("/{id}")]
    async fn show(
        &self,
        State(store): State<Store>,
        Path(id): Path<u64>,
    ) -> Result<Json<User>, AppError> {
        store
            .lock()?
            .get(&id)
            .cloned()
            .map(Json)
            .ok_or_else(|| AppError::not_found(format!("user {id} not found")))
    }

    #[put("/{id}")]
    async fn update(
        &self,
        State(store): State<Store>,
        Path(id): Path<u64>,
        Json(input): Json<CreateUser>,
    ) -> Result<Json<User>, AppError> {
        let mut users = store.lock()?;
        let user = users
            .get_mut(&id)
            .ok_or_else(|| AppError::not_found(format!("user {id} not found")))?;
        user.name = input.name;
        user.email = input.email;
        Ok(Json(user.clone()))
    }

    #[delete("/{id}")]
    async fn delete(
        &self,
        State(store): State<Store>,
        Path(id): Path<u64>,
    ) -> Result<StatusCode, AppError> {
        match store.lock()?.remove(&id) {
            Some(_) => Ok(StatusCode::NO_CONTENT),
            None => Err(AppError::not_found(format!("user {id} not found"))),
        }
    }
}

fn build_app() -> App {
    App::new()
        .with_state(Store::default())
        .controller(UsersController)
        .get("/files/*", |ctx: RequestContext| async move {
            let path = ctx.param("*").unwrap_or_default().to_owned();
            Ok::<_, AppError>(format!("file path: {path}"))
        })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = "127.0.0.1:8080".parse()?;
    let server = HttpServer::bind(address)?;
    let runtime = Runtime::new()?;
    println!("silent-app demo listening on http://{address}");
    runtime.block_on(server.serve(build_app()))??;
    Ok(())
}
