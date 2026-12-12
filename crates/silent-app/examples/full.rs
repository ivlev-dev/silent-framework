use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use silent_app::{
    controller, injectable, App, AppError, Bearer, Html, Json, Path, RequestId, StatusCode,
    Validate, Validated, BEARER_CHALLENGE,
};
use silent_app_events::{EventBus, EventError};
use silent_app_orm::{Entity, MemoryRepository, Repository};
use silent_httpd::HttpServer;
use silent_io::Runtime;
use silent_ssr::{Document, Element, For, Head, If};

#[derive(Debug, Clone, Serialize)]
struct User {
    id: u64,
    name: String,
    email: String,
}

impl Entity for User {
    type Id = u64;

    fn id(&self) -> &Self::Id {
        &self.id
    }
}

#[derive(Debug, Deserialize, Validate)]
struct CreateUser {
    #[validate(length(min = 2, max = 64))]
    name: String,
    #[validate(email)]
    email: String,
}

#[derive(Debug, Clone)]
struct UserCreated {
    id: u64,
}

impl silent_app_events::Event for UserCreated {}

#[derive(Debug, Default)]
struct Stats {
    created: AtomicU64,
}

#[derive(Debug, Serialize)]
struct StatsView {
    created: u64,
}

#[derive(Clone)]
struct UserService {
    repository: Arc<MemoryRepository<User>>,
    events: EventBus,
    next_id: Arc<AtomicU64>,
}

#[injectable]
impl UserService {
    fn new(repository: Arc<MemoryRepository<User>>, events: EventBus) -> Self {
        Self {
            repository,
            events,
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl UserService {
    async fn create(&self, input: CreateUser) -> Result<User, AppError> {
        let user = User {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            name: input.name,
            email: input.email,
        };
        let user = self
            .repository
            .insert(user)
            .await
            .map_err(|error| AppError::internal(format!("insert failed: {error}")))?;
        self.events
            .publish(UserCreated { id: user.id })
            .await
            .map_err(|error| AppError::internal(format!("event failed: {error}")))?;
        Ok(user)
    }

    async fn list(&self) -> Result<Vec<User>, AppError> {
        self.repository
            .list()
            .await
            .map_err(|error| AppError::internal(format!("list failed: {error}")))
    }

    async fn find(&self, id: u64) -> Result<User, AppError> {
        self.repository
            .find(&id)
            .await
            .map_err(|error| AppError::internal(format!("find failed: {error}")))?
            .ok_or_else(|| AppError::not_found("user not found"))
    }

    async fn delete(&self, id: u64) -> Result<bool, AppError> {
        self.repository
            .delete(&id)
            .await
            .map_err(|error| AppError::internal(format!("delete failed: {error}")))
    }
}

struct UserController {
    service: UserService,
    stats: Arc<Stats>,
}

#[controller("/api/users")]
impl UserController {
    fn new(service: UserService, stats: Arc<Stats>) -> Self {
        Self { service, stats }
    }

    #[get("/")]
    async fn list(&self) -> Result<Json<Vec<User>>, AppError> {
        Ok(Json(self.service.list().await?))
    }

    #[get("/stats")]
    async fn stats(&self) -> Json<StatsView> {
        Json(StatsView {
            created: self.stats.created.load(Ordering::Relaxed),
        })
    }

    #[get("/{id}")]
    async fn show(&self, Path(id): Path<u64>) -> Result<Json<User>, AppError> {
        Ok(Json(self.service.find(id).await?))
    }

    #[post("/")]
    async fn create(
        &self,
        Validated(input): Validated<CreateUser>,
    ) -> Result<(StatusCode, Json<User>), AppError> {
        let user = self.service.create(input).await?;
        Ok((StatusCode::CREATED, Json(user)))
    }

    #[delete("/{id}")]
    async fn delete(&self, Path(id): Path<u64>, bearer: Bearer) -> Result<StatusCode, AppError> {
        if bearer.as_str() != "secret-token" {
            return Err(AppError::unauthorized_challenge(
                "invalid token",
                BEARER_CHALLENGE,
            ));
        }
        if self.service.delete(id).await? {
            Ok(StatusCode::NO_CONTENT)
        } else {
            Err(AppError::not_found("user not found"))
        }
    }
}

struct PageController {
    service: UserService,
}

#[controller("/")]
impl PageController {
    fn new(service: UserService) -> Self {
        Self { service }
    }

    #[get("/")]
    async fn index(&self) -> Result<Html<Document>, AppError> {
        let users = self.service.list().await?;
        let body = Element::new("main")
            .attr("class", "page")
            .child(Element::new("h1").text("Silent backend"))
            .child(Element::new("p").text(format!(
                "MVC + compile-DI + in-memory ORM + events + native SSR, {} users",
                users.len()
            )))
            .child(If::new(
                users.is_empty(),
                Element::new("p")
                    .attr("class", "empty")
                    .text("No users yet"),
            ))
            .child(
                Element::new("ul")
                    .attr("class", "users")
                    .child(For::new(users, |user| {
                        Element::new("li")
                            .attr("data-id", user.id.to_string())
                            .child(Element::new("strong").text(user.name.clone()))
                            .child(Element::new("span").text(format!(" <{}>", user.email)))
                    })),
            );
        let head = Head::new()
            .meta_charset("utf-8")
            .meta("viewport", "width=device-width, initial-scale=1")
            .style(
                "body{font-family:system-ui;margin:2rem}.users{list-style:disc}span{color:#555}",
            );
        Ok(Html::new(
            Document::new("Silent backend").head(head).body(body),
        ))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = "127.0.0.1:18083".parse()?;
    let runtime = Runtime::new()?;
    let server = HttpServer::bind(address)?;

    let events = EventBus::new();
    let stats = Arc::new(Stats::default());
    let counter = Arc::clone(&stats);
    let _subscription = events.subscribe::<UserCreated, _, _>(move |event| {
        let counter = Arc::clone(&counter);
        async move {
            let _ = event.id;
            counter.created.fetch_add(1, Ordering::Relaxed);
            Ok::<(), EventError>(())
        }
    });

    let app = App::new()
        .with_metrics()
        .health("/health")
        .ws("/ws", Some)
        .with_middleware(RequestId::new())
        .provide_arc(Arc::new(MemoryRepository::<User>::new()))
        .provide(events)
        .provide(stats)
        .provide_injectable::<UserService>()?
        .inject_controller::<UserController>()?
        .inject_controller::<PageController>()?;

    println!("silent backend demo: http://{address}");
    runtime.block_on(server.serve(app))??;
    Ok(())
}
