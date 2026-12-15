# Silent Framework — архитектура backend-фреймворка (ADR)

Статус: принято, реализуется. Дата: 2026-12-12. Область: крейты `silent-app`, `silent-app-macros`, `silent-app-orm`, `silent-app-events`, `silent-ssr`.

Документ фиксирует устройство backend-направления Silent Framework поверх готового `silent-httpd`. Транспорт, протоколы и `Service` описаны в `docs/server/architecture.md`; SSR — в `docs/backend/ssr.md`. Код в этом документе не проектируется: фиксируются контракты, границы и порядок работ.

## 1. Контекст, цели и не-цели

`silent-httpd` уже даёт HTTP/1.1, HTTP/2, HTTP/3, WebSocket, WebDAV и WebTransport на io_uring, без Tokio и hyper. Backend-фреймворк должен превратить `Service` в прикладной стек: контроллеры, DI, доменную модель, репозитории, события, валидацию и SSR, не возвращая Tokio и не дублируя протоколы.

Цели:

- один процесс и один рантайм для API, realtime, статики и SSR;
- предсказуемая latency и ограниченная память: без runtime-рефлексии, глобальных контейнеров и фоновых очередей без лимитов;
- compile-time проверки там, где они дешевле ошибок в production: маршруты, граф зависимостей, типы событий; валидация — типизированная runtime-проверка с устойчивыми кодами ошибок;
- DDD-модули с явными границами: домен не знает про HTTP, БД и сериализацию;
- возможность заменить in-memory реализацию на Postgres и внешний broker без изменения домена;
- SSR на Rust без Node.js в production (см. `docs/backend/ssr.md`).

Не-цели:

- замена `silent-httpd`, реализация HTTP-парсеров, TLS, QUIC или WebSocket внутри backend-крейтов;
- поддержка Tokio, hyper, tower и runtime-зависимых экосистемных слоёв в production-графе;
- runtime-контейнер с рефлексией, `TypeId`-поиском и `dyn Any` на каждом запросе;
- ORM для всех СУБД сразу: первый целевой диалект — Postgres, MVP — in-memory;
- автоматическая распределённая транзакция, service mesh и встроенный брокер сообщений;
- OAuth2/OIDC-клиент и WebAuthn-сервер (зафиксировано 2026-12-15 как не-цель, не входит в объём B0–B8): ядро даёт примитивы аутентификации — JWT (HS256/RS256/ES256, JWKS, ротация по `kid`, отзыв по `jti`), password API (Argon2id/bcrypt), cookie-сессии с внешним `SessionStore`, CSRF, brute force — и точки расширения: трейт `Authenticator` с `AuthMiddleware`, состояние `AuthVerifier<T>` для экстрактора `Auth<T>`, `Bearer`/`Basic`/`Authenticated<T>` (`crates/silent-app/src/auth.rs`). Протоколы внешних провайдеров подключаются адаптером на границе приложения, а не в крейте;
- обратная совместимость публичного API до стабилизации (аналог M9 серверного направления);
- SSR, требующий процесса Node.js, `worker_threads` или `node:async_hooks` как реального рантайма, в production; шимы внутри встроенного движка допускаются только в рамках варианта B (см. `docs/backend/ssr.md`).

Целевые нагрузки: JSON/REST, аутентификация, CRUD, фоновые события, realtime-каналы, серверный рендер HTML и потоковые ответы.

## 2. Слои и DDD-модули

Зависимости направлены внутрь. Транспорт и инфраструктура знают о домене, домен — ни о ком.

| Крейт | Ответственность | Зависит от |
| --- | --- | --- |
| `silent-app` | `Service`-адаптер, router, extractors, middleware, `AppError`, `AppContext`, конфигурация, observability | `silent-httpd`, `silent-http`, `silent-app-macros`; опционально `silent-app-orm`, `silent-app-events`, `silent-ssr` |
| `silent-app-macros` | `#[controller]`, `#[get]`, `#[injectable]`, `#[inject]`, `#[derive(Entity)]`, `#[derive(Validate)]`, `#[derive(Event)]` | `syn`, `quote`, `proc-macro2` |
| `silent-app-orm` | `Entity`, `Repository`, `UnitOfWork`, in-memory backend, Postgres wire protocol | `silent-io`, `silent-tls`, `serde` |
| `silent-app-events` | typed in-process bus, подписки, outbox-контракт | `serde`, `silent-app-orm` только для outbox-адаптера |
| `silent-ssr` | пул рендера, `RenderSession`, стриминг, Rust/JS renderer | `silent-io`, компиляторный IR; не зависит от `silent-app` |

Правило зависимостей: `silent-app-orm`, `silent-app-events` и `silent-ssr` не зависят от `silent-app`; интеграция живёт в `silent-app` через feature-флаги. Это исключает циклы и позволяет использовать ORM и SSR отдельно.

```text
silent-httpd::Service
  └── silent-app::App
        ├── Router (сгенерированная таблица)
        ├── Middleware (статическая цепочка)
        ├── AppContext / WorkerContext (process/worker scope)
        └── Controller
              └── Application Service
                    ├── Domain: entity, value object, policy, domain service
                    ├── Repository trait
                    └── EventBus
```

| Слой | Ответственность | Может зависеть от |
| --- | --- | --- |
| API / Controller | разбор запроса, вызов application service, формирование ответа, коды ошибок | application, DTO, `silent-app` |
| Application Service | сценарий use case, транзакция, вызовы репозиториев, публикация событий | domain, repository traits, events |
| Domain | инварианты, сущности, value objects, доменные правила | стандартная библиотека, ID-типы |
| Infrastructure | реализация репозиториев, Postgres, кэш, внешние адаптеры | domain, `silent-app-orm`, `silent-io` |
| Composition root | сборка `AppContext`, конфигурация, запуск | все слои |

Правила:

- Контроллер не содержит бизнес-логики и не работает с SQL.
- Application service не знает про `Request`, `Response`, заголовки и HTTP-статусы. Он возвращает доменные типы или прикладные ошибки.
- Домен не импортирует `serde`, `silent-httpd`, `silent-app-orm`; ID и value objects имеют собственные типы и валидацию.
- Репозиторий объявляется в домене, реализуется в infrastructure. Тесты используют in-memory реализацию.
- DTO API отделены от доменных сущностей. Маппинг — явные функции, не `From`-цепочки через весь граф.
- Один bounded context — один модуль или крейт. Межмодульные вызовы идут через application service или события, не через репозитории соседа.

Рекомендуемая раскладка модуля:

```text
modules/
  users/
    api/
      controller.rs
      dto.rs
    application/
      service.rs
      commands.rs
    domain/
      user.rs
      user_id.rs
      user_repository.rs
      errors.rs
    infrastructure/
      pg_user_repository.rs
      in_memory_user_repository.rs
    module.rs
```

Поток запроса:

1. `silent-httpd` вызывает `App::call`.
2. Router выбирает маршрут, проверяет метод и лимиты.
3. Extractors разбирают path, query, headers, body и контекст.
4. Middleware применяет сквозные политики.
5. Controller вызывает application service.
6. Service открывает Unit of Work, работает с репозиториями, публикует события.
7. Ответ сериализуется, ошибки маппятся в `AppError`.
8. UoW коммитится или откатывается при выходе из scope.

## 3. Router, extractors, middleware и ошибки

### 3.1. Router

Маршруты объявляются атрибутами на контроллере и собираются макросом в статическую таблицу. Runtime-поиска по строкам и регулярных выражений по умолчанию нет.

```rust
#[controller("/users")]
pub struct UsersController {
    service: Arc<UserService>,
}

impl UsersController {
    #[get("/{id}")]
    async fn by_id(
        &self,
        Path(id): Path<UserId>,
        ctx: RequestCtx<'_>,
    ) -> Result<Json<UserDto>, AppError> {
        let user = self.service.by_id(&ctx, id).await?;
        Ok(Json(user.into()))
    }

    #[post("/")]
    async fn create(
        &self,
        Json(command): Json<CreateUser>,
        ctx: RequestCtx<'_>,
    ) -> Result<(StatusCode, Json<UserDto>), AppError> {
        let user = self.service.create(&ctx, command).await?;
        Ok((StatusCode::CREATED, Json(user.into())))
    }
}
```

Свойства:

- Приоритет: статический сегмент → параметр `{id}` → catch-all `{*path}`. Неоднозначные маршруты — ошибка компиляции.
- `HEAD` обслуживается `GET`-обработчиком без тела; `OPTIONS` генерируется из таблицы, если не задан явно.
- 404 и 405 различаются: при совпадении пути и несовпадении метода возвращается `405` с `Allow`.
- Path-параметры декодируются один раз, хранятся в per-request arena; невалидный percent-encoding — `400`.
- Trailing slash строгий: `/users` и `/users/` — разные маршруты, пока группа не включила нормализацию.
- Группы (`#[group("/api/v1")]`) задают префикс, middleware и метаданные, но не создают runtime-вложенности.
- Метаданные маршрута: лимит тела, таймаут, требуемая аутентификация, политика кэша, rate limit. Они проверяются до вызова обработчика.
- Catch-all и wildcard имеют отдельные лимиты; regex-параметры допускаются только явным атрибутом и компилируются заранее.

### 3.2. Extractors

Extractors — типизированные аргументы обработчика. Макрос проверяет арность и порядок: extractor, потребляющий тело, может быть только последним.

| Extractor | Источник | Ошибка |
| --- | --- | --- |
| `Path<T>` | path-параметры | `400`, `404` для отсутствующего ресурса решает обработчик |
| `Query<T>` | query string | `400` |
| `Json<T>` | тело, `application/json` | `415`, `413`, `422` |
| `Form<T>` | `application/x-www-form-urlencoded` | `415`, `422` |
| `Bytes`, `Text` | тело целиком | `413` |
| `Header<T>`, `TypedHeader<T>` | заголовок | `400` |
| `Cookie<T>` | `Cookie` | `400` |
| `State<T>` | `AppContext`/`WorkerContext` | ошибка сборки |
| `RequestCtx<'_>` | request scope, trace id, UoW | — |
| `Extension<T>` | значение, добавленное middleware | `500` при отсутствии |
| `WebSocketUpgrade` | upgrade из `silent-httpd` | `400` |
| `Validated<T>` | обёртка над `Json`/`Form` | `422` |

Контракты:

```rust
pub trait FromRequestParts<'a>: Sized {
    async fn from_request_parts(parts: &'a mut Parts, ctx: &RequestCtx<'a>) -> Result<Self, Rejection>;
}

pub trait FromRequest: Sized {
    async fn from_request(req: Request, ctx: &RequestCtx<'_>) -> Result<Self, Rejection>;
}
```

- `FromRequestParts` не трогает тело; `FromRequest` получает тело один раз.
- Тело в `silent-httpd` сейчас представлено `Bytes` и буферизуется целиком. Для MVP это принято; потоковые extractors появятся вместе с потоковым `ResponseBody` (B8).
- Несколько ошибок extractors не объединяются: возвращается первая по порядку аргументов. Ошибка содержит код, поле и человекочитаемое сообщение.
- `Path<T>` поддерживает tuple и `#[derive(PathParams)]` для структур; неизвестные поля path не игнорируются.
- `Query<T>` использует строгий парсер: повторяющиеся ключи дают `400`, если тип не `Vec`.
- `Json<T>` проверяет `Content-Type`, лимит тела и `deny_unknown_fields` для команд. Для query-DTO неизвестные поля допускаются.
- Асинхронные extractors разрешены (например, аутентификация), но они не должны выполнять бизнес-запросы к БД: это задача application service.

### 3.3. Middleware

Middleware — сквозные политики. Базовая цепочка собирается статически, без boxing на каждом запросе.

```rust
#[middleware]
async fn request_id(req: Request, next: Next<'_>) -> Response {
    let id = RequestId::generate();
    let mut response = next.run(req.with_extension(id)).await;
    response.headers.insert("x-request-id", id.as_str());
    response
}
```

- Глобальные middleware выполняются снаружи внутрь; response-фаза — в обратном порядке.
- Групповые и маршрутные middleware вставляются между глобальными и обработчиком.
- `Next` владеет запросом и возвращает `Response`; middleware, которому нужно тело, обязано буферизовать его явно с лимитом.
- Динамическая middleware через `Box<dyn Middleware>` допускается только на границе приложения и документируется как платная по аллокациям. Tower в core не используется: большинство слоёв тянет Tokio-контракты.
- Паника в middleware или обработчике ловится на границе запроса, превращается в `500`, логируется со stack trace и request id. Паника — дефект, не штатный способ управления потоком.
- Таймаут отменяет future; `Drop` UoW откатывает транзакцию. Отменённый запрос не должен публиковать события до коммита.
- После ответа выполняются только безопасные хуки: метрики, логирование, освобождение ресурсов. Изменять тело после отправки нельзя.

Каталог обязательных middleware:

| Middleware | Назначение | Порядок |
| --- | --- | --- |
| `RequestId` | id запроса, trace-контекст | внешний |
| `Tracing` | span, latency, статус | после RequestId |
| `RealIp` | доверенные proxy-заголовки | после Tracing |
| `Timeout` | верхняя граница обработки | после RealIp |
| `BodyLimit` | лимит тела до чтения | до extractors |
| `Cors` | политика origin | до auth |
| `Compression` | gzip/br для ответов выше порога | после handler |
| `Auth` | аутентификация, `Extension<Principal>` | до rate limit |
| `Csrf` | защита cookie-сессий | после Auth |
| `RateLimit` | лимиты по ключу | после Auth |
| `CacheHeaders` | `ETag`, `Cache-Control` | после handler |
| `StaticFiles` | статика через `silent-httpd` | отдельный маршрут |
| `Ssr` | рендер HTML через `silent-ssr` | после Auth |

Порядок фиксирован и проверяется тестами: смена порядка — изменение поведения безопасности.

### 3.4. Модель ошибок

Одна прикладная ошибка на границе, без `anyhow` в публичном API.

```rust
pub struct AppError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: Cow<'static, str>,
    pub details: Option<serde_json::Value>,
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
    pub expose: bool,
}
```

Правила:

- Домен возвращает собственные типы ошибок; application service маппит их в `AppError` с устойчивым кодом.
- `expose = false` скрывает детали в production; наружу уходят код, сообщение и `request_id`.
- `source` логируется, но не сериализуется клиенту.
- Ответ по умолчанию:

```json
{
  "error": {
    "code": "user_not_found",
    "message": "Пользователь не найден",
    "details": null,
    "request_id": "01J..."
  }
}
```

- Для API можно включить `application/problem+json`; поля `type`, `title`, `status`, `detail`, `instance` маппятся из `AppError`.
- `401` и `403` не смешиваются. `404` не используется для сокрытия `403`, если политика безопасности требует иного.
- Ошибки валидации — `422` со списком `{field, code, message}`; синтаксическая ошибка JSON — `400`.
- Ошибки БД не пробрасываются как `500` с текстом SQL. Нарушение уникальности — `409`, сериализационная ошибка — повтор или `503`.
- Паника и `JoinError` фоновой задачи не маскируются: `500`, инцидент в логах, счётчик метрик.

## 4. Dependency Injection

### 4.1. Принцип

DI compile-time: граф зависимостей известен компилятору. Контейнера с runtime-поиском нет; на каждом запросе нет `resolve`, `TypeId` и `dyn Any`.

```rust
#[injectable(scope = worker)]
impl UserService {
    #[inject]
    fn new(users: Arc<UserRepositoryImpl>, events: Arc<EventBus>, config: Arc<AppConfig>) -> Self {
        Self { users, events, config }
    }
}
```

Макрос `#[injectable]` анализирует конструктор и генерирует:

- описание зависимости для графа;
- поле в `AppContext` или `WorkerContext` в зависимости от scope;
- инициализацию в правильном топологическом порядке;
- compile-time ошибки при цикле, отсутствующем binding и несовместимом scope.

Сгенерированные контексты:

```rust
pub struct AppContext {
    config: Arc<AppConfig>,
}

pub struct WorkerContext {
    event_bus: Arc<EventBus>,
    user_repository: Arc<UserRepositoryImpl>,
    user_service: Arc<UserService>,
    users_controller: Arc<UsersController>,
}

impl AppContext {
    pub fn build(config: AppConfig) -> Result<Self, DiError> { /* ... */ }
}

impl WorkerContext {
    pub fn build(app: &AppContext) -> Result<Self, DiError> { /* ... */ }
}
```

`AppContext` создаётся один раз на процесс и содержит только immutable/process-wide зависимости. `WorkerContext` создаётся на каждый reactor и содержит пул БД, event bus, репозитории, application services и контроллеры. `App` хранит `Arc<AppContext>` и worker-local `OnceCell<WorkerContext>`; на request path нет runtime-поиска, только доступ к уже собранному контексту.

### 4.2. Scopes и владение

| Scope | Время жизни | Примеры | Хранение |
| --- | --- | --- | --- |
| singleton | процесс | конфигурация, статические таблицы, HTTP-клиент | `Arc<T>` в `AppContext` |
| worker | поток reactor'а | пул Postgres, event bus, кэш prepared statements | `Arc<T>` в worker state |
| request | один запрос | UoW, principal, request id, identity map | `RequestCtx`, передаётся явно |
| transient | создаётся на использование | парсеры, итераторы, команды | значение на стеке |

Правила владения:

- `State<T>` — типизированный доступ к singleton/worker scope, а не поиск по `TypeId`. Extractor возвращает `State<'_, T>` с `Deref<Target = T>`; для `Arc`-сервиса доступен `State<Arc<T>>`. Состояние запроса (`principal`, UoW, request id) приходит через `RequestCtx`, а не через `State`.
- Singleton-сервисы хранятся в `AppContext` как `Arc<ConcreteType>`; контроллер держит `Arc<Service>` и вызывает `&self`.
- `Clone` сервиса не означает клонирование состояния: клонируется `Arc`.
- Request-scoped значения не попадают в `AppContext` и не живут в `static`. Они передаются через `RequestCtx` или `Extension`.
- `Arc<Mutex<_>>` не используется как глобальный контейнер. Изменяемое состояние — только внутри worker-scoped компонента с документированной синхронизацией.
- Для фоновых задач и событий `Arc` клонируется явно; задача не удерживает `RequestCtx` после завершения запроса.
- Trait objects (`Arc<dyn Trait>`) допустимы только для внешних адаптеров и тестовых подмен. По умолчанию используются generic-параметры и конкретные типы: это сохраняет статическую диспетчеризацию и проверку графа.

### 4.3. Worker scope и `silent-httpd`

`silent-httpd::serve_workers` клонирует `Service` в каждый worker, а `silent_io::Runtime` thread-local. Ресурсы io_uring (сокеты Postgres, таймеры, каналы) нельзя создать в родительском потоке и использовать в worker'е.

Контракт до изменения сервера:

- `App` — чистый диспетчер без I/O-ресурсов; он безопасно клонируется между worker'ами и реализует `Clone + Send`.
- `WorkerContext` не `Send` и не покидает поток: он создаётся на reactor'е и живёт в worker-local ячейке.
- Worker-scoped компоненты инициализируются лениво при первом запросе через `thread_local!` + `OnceCell` и привязаны к runtime текущего потока.
- При добавлении `serve_workers_with(factory)` в `silent-httpd` инициализация переезжает в фабрику; это предпочтительный путь для B2.
- `AppContext` не содержит открытых соединений. Пул, event bus и кэш живут в worker state.

### 4.4. Почему без runtime reflection

- Ошибка missing dependency ловится компилятором, а не первым запросом в production.
- Нет `TypeId`-хеширования, блокировок и `dyn Any` на request path.
- Конструкторы остаются обычными Rust-функциями: их видно в stack trace, они тестируются без контейнера.
- Граф можно статически проверить на циклы и на несовместимые scope.
- Цена — макросы и менее гибкая динамическая регистрация. Для backend это приемлемо: состав приложения известен на старте.

### 4.5. Тесты и переопределения

Сгенерированный builder допускает замену реализации до сборки:

```rust
let root = AppContext::build(test_config())?;
let worker = WorkerContext::builder(&root)
    .with::<UserRepositoryImpl>(Arc::new(InMemoryUserRepository::new()))
    .build()?;
```

Переопределение не меняет граф: тип-зависимость остаётся тем же. Для подмены trait-реализаций используется явный generic-параметр или `Arc<dyn Trait>` в тестовой сборке.

## 5. ORM

### 5.1. Контракты

ORM строится вокруг агрегатов, а не таблиц. Репозиторий — доменный интерфейс с методами бизнес-сценария, а не универсальный CRUD.

```rust
#[derive(Entity)]
#[entity(table = "users")]
pub struct User {
    #[id]
    id: UserId,
    email: Email,
    name: UserName,
    created_at: Timestamp,
}

#[repository]
pub trait UserRepository: Send + Sync {
    async fn by_id(&self, id: UserId) -> Result<Option<User>, OrmError>;
    async fn by_email(&self, email: &Email) -> Result<Option<User>, OrmError>;
    async fn insert(&self, user: &User) -> Result<(), OrmError>;
    async fn update(&self, user: &User) -> Result<(), OrmError>;
}
```

Unit of Work:

```rust
let mut uow = ctx.unit_of_work().await?;
let user = uow.users().by_id(id).await?;
uow.users().update(&user).await?;
uow.commit().await?;
```

- UoW создаётся на запрос, владеет транзакцией и репозиториями.
- `commit` фиксирует изменения и публикует outbox-события в той же транзакции.
- `Drop` без commit откатывает транзакцию; ошибка отката логируется.
- Вложенные транзакции — savepoints, не независимые соединения.
- Read-only сценарии могут не открывать транзакцию; если нужен консистентный snapshot, открывается read-only транзакция с явным уровнем изоляции.
- Identity map опционален и ограничен размером; по умолчанию сущности не кэшируются между запросами.

### 5.2. In-memory MVP

- `InMemoryDatabase` хранит таблицы в `BTreeMap`/`HashMap` внутри worker'а или теста; глобального `static mut` нет.
- Транзакция буферизует вставки, обновления и удаления, применяет их атомарно при commit.
- Snapshot isolation: читатель видит версию на момент начала транзакции; конфликт версий — `OrmError::Conflict`.
- Реализация используется в unit-тестах, examples и для проверки контрактов репозиториев.
- Ограничения: нет SQL, планировщика, блокировок строк и реальной конкурентности; поведение документируется, чтобы тесты не создавали ложных гарантий.

### 5.3. Postgres wire protocol на io_uring

Целевая реализация — собственный клиент протокола Postgres v3 поверх `silent-io`, без Tokio и без блокирующих сокетов.

Объём:

- startup, параметры сессии, `SSLRequest`, TLS через `silent-tls`/rustls;
- аутентификация `SCRAM-SHA-256`, отказ от `md5` по умолчанию;
- simple query и extended query: `Parse`, `Bind`, `Describe`, `Execute`, `Sync`, `Close`;
- text и binary formats, параметры с типами, `NULL`, массивы, `numeric`, `timestamp`, `uuid`, `jsonb`;
- потоковое чтение строк без буферизации всего результата; лимит на строку и на ответ;
- `COPY IN/OUT`, `LISTEN/NOTIFY`, `CancelRequest`, `Terminate`;
- обработка `ErrorResponse`, `NoticeResponse`, `ParameterStatus`, `BackendKeyData`, `ReadyForQuery`;
- pipeline: несколько запросов в полёте в пределах окна, ответы коррелируются по `Sync`;
- отмена запроса по таймауту через отдельное соединение `CancelRequest`; исходное соединение дожидается `ErrorResponse`/`ReadyForQuery`.

Состояние соединения — sans-io автомат; `silent-io` предоставляет чтение, запись, таймеры и отмену. Это позволяет тестировать протокол на записанных байтах и переиспользовать его в бенчмарках.

DNS-резолв не выполняется на reactor-потоке: `resolve_async` уводит `getaddrinfo` в `silent-io::spawn_blocking` (ограниченный пул потоков), а `PgPool::with_config` резолвит адрес один раз при создании и передаёт готовый `SocketAddr` новым соединениям (`PgConfig::address`).

### 5.4. Пул, подготовленные запросы и кэш

- Пул — per-worker, ограниченный `max_connections`, `min_idle`, `acquire_timeout`, `max_lifetime`. Соединения не мигрируют между reactor'ами.
- Каждое соединение принадлежит задаче worker'а; `PgConnection` не `Sync` и не шарится через `Arc<Mutex>`.
- Prepared statement cache: LRU по хэшу SQL и сигнатуре параметров; имя statement — детерминированный хэш. При вытеснении — `Close`/`DEALLOCATE`.
- Кэш метаданных (типы, OID, имена колонок) общий на worker, с ограничением размера.
- Кэш результатов — только явный, с ключом `(sql, params, auth_scope)`, TTL и инвалидацией через события. По умолчанию выключен.
- Health check: `SELECT 1` при выдаче из пула после простоя; повторное подключение с backoff и лимитом.
- Очередь ожидания соединения ограничена; при переполнении — `503`, а не рост памяти.
- TLS-конфигурация собирается один раз на пул; сертификаты читаются асинхронно через `silent-io::File`, без `std::fs` на reactor-потоке.
- Таймауты: `connect_timeout` на TCP-подключение, `startup_timeout` на handshake и аутентификацию, `statement_timeout` уходит серверу как `options=-c statement_timeout=...`.
- Метрики: время ожидания, занятость пула, ошибки, отмены, размер statement cache.

### 5.5. Транзакции, повторы и outbox

- Уровень изоляции по умолчанию — `READ COMMITTED`; для критичных сценариев — `REPEATABLE READ`/`SERIALIZABLE` явно.
- Сериализационные ошибки (`40001`) и deadlock (`40P01`) повторяются ограниченное число раз с jitter; повторяется весь use case, не отдельный запрос.
- Побочные эффекты (HTTP-вызовы, отправка писем) не выполняются внутри транзакции. Вместо них — outbox-запись в той же транзакции.
- Outbox relay читает неотправленные записи, публикует их и помечает отправленными; доставка at-least-once, потребитель обязан быть идемпотентным.
- Нет распределённых транзакций и двухфазного коммита. Граница консистентности — одна БД.

### 5.6. Миграции и запросы

- Миграции — SQL-файлы с версией и checksum, forward-only. Применяются отдельной командой, не автоматически в production.
- Таблица миграций защищена advisory lock; параллельный запуск двух мигрантов не допускается.
- Runtime SQL допускается как escape hatch, но параметры передаются только bind-параметрами. Идентификаторы — из whitelist, не из пользовательского ввода.
- Compile-time проверка запросов (`query!`-макрос по схеме или offline-кэшу) — после B7. До этого — типизированный query builder и тесты на реальной схеме.
- Доменные типы не сериализуются в строки вручную в каждом репозитории: конверсии сосредоточены в `silent-app-orm`.

### 5.7. Ограничения MVP

- Только Postgres; MySQL, SQLite и MongoDB не входят в первый релиз.
- Нет автоматического lazy loading и прокси-сущностей: загрузка связей явная.
- Нет кэша второго уровня и распределённой инвалидации.
- Нет автоматического шардирования и репликации чтения; read/write splitting — позже, через отдельный пул.

## 6. Event bus

### 6.1. Контракт

События типизированы на этапе компиляции, подписка — по типу, без строковых имён.

```rust
#[derive(Clone, Event)]
pub struct UserCreated {
    pub id: UserId,
    pub at: Timestamp,
}

bus.subscribe::<UserCreated, _>(|event, ctx| async move {
    ctx.audit().record_user_created(event.id).await?;
    Ok(())
});

bus.publish(UserCreated { id, at }).await?;
```

Свойства:

- `Event: Clone + Send + Sync + 'static`; payload иммутабелен после публикации.
- Реестр — `TypeId` → подписчики, строится на старте; runtime-регистрация после запуска запрещена.
- `publish` по умолчанию ждёт завершения синхронных подписчиков в текущем worker'е. `emit` кладёт событие в ограниченную очередь и возвращает управление.
- Ошибка подписчика не откатывает уже совершённый сценарий и не скрывается: она логируется, попадает в метрику и может быть передана в `on_error`.
- Порядок гарантирован только в пределах одного publisher'а и одной очереди. Между подписчиками порядка нет.
- Публикация внутри транзакции запрещена до commit. Используется outbox или публикация после успешного commit.

### 6.2. Multi-worker ограничения

`silent-httpd` распределяет соединения через `SO_REUSEPORT`; каждый worker имеет свой reactor, event bus и пул БД. Следствия:

- Событие, опубликованное в worker 0, видят только подписчики worker 0.
- HTTP/2/HTTP/3-соединение и WebSocket закреплены за worker'ом; событие для этого соединения нужно публиковать в том же worker'е.
- Нельзя использовать общий `EventBus` через `Arc` между worker'ами: подписчики захватывают worker-local ресурсы, а конкурентный вызов ломает модель владения.
- Для broadcast между worker'ами нужен внешний broker или shared-nothing маршрутизация. До этого события, требующие глобальной доставки, не используются.
- Гарантия доставки в памяти — at-most-once на worker. Падение процесса теряет очередь.

### 6.3. Outbox и внешний broker

- Outbox — таблица `(id, event_type, payload, occurred_at, published_at, attempts)`, записывается в транзакции с бизнес-изменением.
- Relay публикует записи во внешний broker и помечает опубликованными; повторная публикация допустима.
- Внешний broker (NATS JetStream, Redis Streams или Kafka) подключается отдельным адаптером после B5. Ядро не зависит от конкретного брокера.
- Семантика внешней доставки — at-least-once; ключ идемпотентности входит в конверт события.
- Схемы событий версионируются; несовместимое изменение — новое событие или явная миграция потребителей.
- Очереди и ретраи имеют лимиты; DLQ обязателен для событий, исчерпавших попытки.

## 7. Валидация и сериализация

- DTO — отдельные типы с `serde` и `Validate`; доменные сущности не получают `Serialize`/`Deserialize` автоматически.
- Команды (`CreateUser`, `UpdateOrder`) используют `deny_unknown_fields`; query-DTO допускают неизвестные параметры для совместимости.
- `#[derive(Validate)]` проверяет длину, диапазоны, формат, вложенные объекты и коллекции. Ошибки содержат стабильные коды и путь к полю.
- Асинхронные проверки (уникальность email, существование ссылки) выполняются в application service и возвращают `409`/`422`, не в extractor.
- Валидация не заменяет инварианты домена: домен проверяет их повторно при создании value object.
- JSON — формат по умолчанию. Дополнительные форматы (CBOR, MessagePack) — feature-флаги, не влияют на домен.
- Content negotiation: `Accept` учитывается для API; при отсутствии поддержки — `406`. `Content-Type` обязателен для тела; иначе `415`.
- Лимиты: размер тела, глубина JSON, количество полей, размер строки. Превышение — `413`/`422`, без частично разобранного состояния.
- HTML-ответы формируются только через `silent-ssr` и экранируются по умолчанию; `TrustedHtml` — явный тип для проверенного фрагмента.
- Сериализация ошибок, ID, времени и денег централизована: новые типы не должны изобретать собственный формат в каждом контроллере.

## 8. Observability

- `tracing` используется как фасад; Tokio не требуется. Span на запрос: method, route template, status, latency, request id, worker id.
- Сырые path, query, заголовки и тело по умолчанию не логируются. Секреты (`authorization`, `cookie`, `set-cookie`, поля паролей) редактируются.
- `traceparent`/`tracestate` принимаются и передаются в исходящие вызовы; при отсутствии создаётся новый trace id.
- Метрики: RPS, latency histogram, коды ответов, размер тела, ошибки по коду, время в extractors/middleware/handler, пул БД, event queue depth, SSR время и размер HTML.
- Route в метриках — шаблон (`/users/{id}`), не фактический путь: иначе кардинальность взрывается.
- Логи в production — JSON, с уровнем и request id; в development — человекочитаемые.
- Slow query log: SQL без параметров, длительность, план по запросу (opt-in); параметры не логируются.
- Health: `/health/live` (процесс жив) и `/health/ready` (пул БД, обязательные зависимости). Health не ходит в тяжёлые внешние сервисы.
- Graceful shutdown: перестать принимать соединения, дождаться активных запросов с таймаутом, закрыть пул, дренировать event bus.
- OTLP-экспорт и distributed tracing backend подключаются адаптером после B6; ядро не зависит от конкретного коллектора.
- Стоимость observability ограничена: сэмплирование, лимит атрибутов, отсутствие аллокаций на каждый span в горячем пути по возможности.

## 9. Этапы B0–B8 и зависимости

| Этап | Содержание | Зависит от | Выход |
| --- | --- | --- | --- |
| B0 | ADR, скелеты крейтов, CI, пример приложения, фиксация `AppError`/`Response` | M8 сервера | workspace собирается, документы приняты |
| B1 | `Service`-адаптер, router, path/query/JSON extractors, error model, лимиты тела | B0 | CRUD API на in-memory данных, 404/405/413/415/422 |
| B2 | compile-DI, `AppContext`, конфигурация, lifecycle, worker state | B1 | приложение собирается без runtime-контейнера; тесты с подменой зависимостей |
| B3 | валидация, DTO-конвенции, content negotiation, сериализация ошибок | B1, B2 | типизированные команды и запросы, единый формат ошибок |
| B4 | DDD-модули, application services, middleware-каталог, UoW, in-memory ORM | B2, B3 | вертикальный сценарий: controller → service → repository |
| B5 | typed event bus, outbox-контракт, multi-worker семантика | B4 | события в памяти, outbox-запись в транзакции |
| B6 | observability, security-middleware, rate limit, graceful shutdown | B1–B5 | метрики, трассировка, health, защита API |
| B7 | Postgres wire protocol, пул, prepared statements, миграции, streaming rows | B4, M1 | реальный Postgres без Tokio, интеграционные тесты |
| B8 | SSR-интеграция, streaming responses, production-бенчмарки, документация | B6, B7, SSR S2 | HTML/API в одном процессе, приёмочные показатели |

Граф:

```text
B0 → B1 → B2 → B3 → B4 → B5 → B6 → B8
                    └→ B7 ────────┘
```

Правила:

- B1 не начинается до стабильного `Service` и `Request`/`Response` в `silent-httpd`; иначе адаптер придётся переписывать.
- B2 и B3 могут идти параллельно после B1, но B4 требует обе.
- B5 не блокирует B6; B7 можно вести параллельно с B5–B6 после B4.
- B8 требует работающего SSR-этапа S2 из `docs/backend/ssr.md`; до этого HTML-ответы могут быть статическими.
- Каждый этап закрывается тестами и example-приложением; «почти готово» не считается выходом.

### 9.1. Текущий статус (2026-12-15)

| Этап | Статус | Реализовано | Осталось |
| --- | --- | --- | --- |
| B0 | готово | ADR, крейты `silent-app`, `silent-app-macros`, `silent-app-orm`, `silent-app-events`, `silent-ssr`, примеры, скрипты `test/check/fmt:backend` | — |
| B1 | готово | `App`/`Service`, router, `Path`/`Query`/`Json`/`Header`/`Form`/`Cookies`, middleware, 404/405/OPTIONS/HEAD, лимиты тела, `RequestId` | — |
| B2 | готово | compile-DI, `AppContext`, worker-shared `State`, `Config` (env/JSON/redaction), lifecycle `on_startup`/`on_shutdown`; фабрика worker-состояния 2026-12-15 — `HttpServer::serve_workers_with_factory`/`serve_workers_with_factory_and_shutdown`/`serve_workers_with_factory_signals` создают сервис per-worker (`silent-httpd`, `tests/workers_factory.rs`); hot reload конфигурации 2026-12-15 — `silent_app::hot_reload::HotConfig` (`new`/`from_file`/`current`/`reload`/`swap`/`reload_from_file`/`reload_if_changed`/`reload_from_file_if_changed`/`tracked_path`/`version`/`generation`, состояние в `Arc<RwLock<..>>`, `Config` как дешёвый снимок `Arc<BTreeMap>`), интеграция `App::with_hot_config`/`App::hot_config` и `App::config_opt`/`config_require` (читают актуальный снимок, fallback на обычный `Config`), `RequestContext::hot_config`/`config`/`config_opt`/`config_require`, DI `Injectable for Config` резолвит `Arc<HotConfig>` через `resolve_optional_arc` (`crates/silent-app/src/hot_reload.rs`, `tests/hot_reload.rs` — 15) | hot reload worker-состояния (пересоздание сервисов/пулов) не входит: перезагружается только конфигурация; изменение файла — опросом при явном вызове `reload_if_changed` (без notify-крейта, file watcher и встроенного таймера, периодичность выбирает приложение), в DI `Config` — снимок на момент инъекции |
| B3 | готово | `#[derive(Validate)]`, `Validated`/`ValidatedQuery`, 422 JSON, `Bearer`/`Basic`/`Auth<T>`; content negotiation 2026-12-15 — `silent_app::negotiation::{Accept, AcceptHeader, AcceptLanguage, AcceptEncoding, Negotiated, select_media_type, negotiate_response, respond_negotiated, respond_negotiated_with}`: q-веса/wildcards/параметры, `406` с `Vary: Accept`, `Vary` без дублирования, `Content-Type` только при отсутствии, stream/WebSocket без изменений (`crates/silent-app/tests/negotiation.rs`, 19) | — |
| B4 | готово | MVC-контроллеры, application service в примере `examples/full.rs`, `MemoryRepository`/`UnitOfWork`; кэш-декоратор и `RepositorySpec` 2026-12-15 — `CachedRepository` в `silent-app-orm::cache` (кэш успешных чтений, инвалидация на записях, bounded по `capacity`/`ttl`; `tests/cache.rs`); формальный каталог DDD-модулей 2026-12-15 — `silent_app::modules::{Module, ModuleCatalog, ModuleSpec, RepositoryBoundary, ModuleError}` (топологический порядок зависимостей, проверка дублей/циклов/неизвестных зависимостей/DI, применение к `App`; `tests/modules.rs`, 14) | — |
| B5 | готово | typed `EventBus`, envelope/meta, изоляция паник, `MemoryOutbox` + `PersistentBus` (at-least-once, backoff); закрыто 2026-12-15 — `EventScheduler` (отложенные события, `due_at`/`next_attempt_at`, `Backoff`, `max_attempts`, bounded queue, отмена) и `EventBroker`/`MemoryBroker`/`BrokerBridge` (контракт внешнего брокера, межпроцессная at-least-once доставка, ack/nack/requeue, дедупликация по `silent-origin`, `publish_persistent` через outbox) в `silent-app-events` (`scheduler.rs`, `broker.rs`, `tests/scheduler_broker.rs`) | реальные NATS/Redis/Kafka адаптеры по трейту `EventBroker` — вне ядра (§6.3) |
| B6 | готово | metrics, rate limit, health, access log по шаблону маршрута, timeout-middleware, CSRF, security headers, CORS, graceful shutdown (SIGINT/SIGTERM, drain, `ServerStats`); дополнено 2026-12-15: JWT — RS256/ES256 наряду с HS256 (`JwtAlgorithm`, `JwtKey`/`JwtSigningKey` из PKCS#8/PEM), JWKS (`JwtKeySet::from_jwks_json`, `JwtConfig::jwks`/`jwks_json`), ротация по `kid` (`keys` + `active_kid`), отзыв по `jti` (`RevocationStore`/`MemoryRevocationStore`, `Jwt::revoke`/`revoke_jti`) и fail-fast (`strict`/`require_key`, `Jwt::try_new` против эфемерного secret); публичный password API (`silent_app::password`: Argon2id и bcrypt, `hash`/`verify`/`needs_rehash`, `PasswordAlgorithm::identify`); cookie-сессии с HMAC-подписью — обязательный явный secret (`SessionConfig::validate`, `min_secret_len`), `idle_timeout` отдельно от TTL, внешний store через трейт `SessionStore` (`SessionMiddleware::with_shared_store`), `Session::rotate_for_privilege_change`; rate limit — подключаемое общее хранилище `RateLimitStore`/`MemoryRateLimitStore` (`with_store`/`with_shared_store`/`store_arc`), общий `Arc<dyn RateLimitStore>` делит лимиты между middleware и приложениями; JSON-лимиты глубины и числа полей (`JsonLimits`, `413` при превышении) вместо только лимита размера тела; закрыто 2026-12-15 — observability-экспорт: Prometheus text 0.0.4 (`render_prometheus`, `PROMETHEUS_CONTENT_TYPE`) и OTLP JSON метрик (`otlp_metrics_value`/`render_otlp_metrics_json`, `OtlpResource`) в `crates/silent-app/src/observability.rs`, тесты `tests/observability_export.rs`; внешние коллекторы/tracing-бэкенды подключаются на стороне приложения, ядро от них не зависит | — |
| B7 | готово | wire v3, TLS, пул с `min_idle`/`acquire_timeout`/`idle_timeout`/`max_lifetime`/`health_check`, `PgRepository`, COPY IN/OUT (text и binary), LISTEN/NOTIFY + `PgListener` с reconnect, binary-результаты/параметры (arrays/json), portal suspend, advisory locks, streaming rows, транзакции с isolation/savepoints, checksums миграций, неблокирующий DNS и кэш TLS, запрет md5/cleartext по умолчанию, TLS `Require` для не-loopback хостов; проверено на `postgres:16`. TLS session ticket store API закрыт 2026-12-15 (resumption stateful): `TlsAcceptor::session_storage` подключает внешнее хранилище через `Arc<dyn StoresServerSessions>`, по умолчанию `ServerSessionMemoryCache` с `session_cache_capacity`, тикеты — `tls13_tickets`/`disable_tickets`, клиент — `TlsConnector::with_session_store`/`session_store_capacity`/`disable_resumption`, факт resumption — `handshake_kind` (`crates/silent-tls/tests/resumption.rs`); закрыто 2026-12-15 — `PgNotifyHub` (bounded fan-out-шина: `NotifyHubConfig`/`OverflowPolicy`/`NotifyHubStats`) + `PgListener::poll_to_hub` доставляют LISTEN/NOTIFY нескольким воркерам с одного соединения (`crates/silent-app-orm/src/postgres/{notify_hub,listener}.rs`, `tests/notify.rs`) | — |
| B8 | частично | native Rust SSR, `SsrEngine` (worker-affine), TSX→QuickJS→HTTP, streaming HTML, `HydrationManifest` с nonce/modulepreload, адаптер Vite (`from_vite`/`from_vite_file`), пример полного приложения; 2026-12-15 — progressive рендер Rust `View`/`Document` (`render_with_limits_to_chunks`/writer — чанки по мере обхода без накопления HTML, UTF-8-границы, лимиты, ошибки callback), pull-based `BodyStream` в `App::ssr_stream` по `chunk_size` (8 KiB) с backpressure, сохранением `head`/manifest/state/nonce/`HEAD`/ошибок до старта (`tests/progressive.rs` 14, `tests/ssr.rs` 22), production-бенчмарк `scripts/bench-ssr-rust.mjs` + `examples/bench_ssr.rs` (TSX ~280 RPS/p50 ~3.5 ms, View-chunks ~8.7k RPS/p50 0.11 ms, RSS ~17 MiB) | TSX/QuickJS остаётся синхронным (`renderToString`, чанки режутся после рендера) — настоящий TTFB-прогрессив для TSX требует асинхронного/потокового движка или IR-рендерера; TTFB/HTTP soak-бенчмарк ещё не добавлены |

Проверки: `cargo test` по backend-крейтам, `clippy -D warnings`, `fmt --check`; серверные conformance-наборы не затронуты.

## 10. Риски и открытые вопросы

| Риск | Влияние | Смягчение |
| --- | --- | --- |
| `silent-httpd::Service` буферизует тело и не даёт streaming | нельзя сделать upload/download и потоковый SSR | B1 — MVP на `Bytes`; B8 — расширить `ResponseBody` и `Request` streaming |
| `serve_workers` клонирует сервис, runtime thread-local | I/O-ресурсы нельзя создать до worker'а | worker state через `thread_local` + `OnceCell`; затем фабрика в `silent-httpd` |
| Экосистемные крейты требуют Tokio/`Send` | нельзя переиспользовать готовые слои | собственные контракты, адаптеры только на границе, аудит зависимостей |
| Compile-DI усложняет макросы и сообщения об ошибках | медленная разработка, плохой DX | начать с простого графа, snapshot-тесты ошибок, ограниченный набор scope |
| Postgres wire protocol велик | срыв B7 | поэтапно: startup/auth/simple query → extended → COPY/NOTIFY; тесты на записанных байтах |
| Multi-worker event bus не даёт broadcast | потеря событий в сценариях реального времени | явная семантика per-worker, outbox + broker позже, не обещать глобальную доставку |
| In-memory ORM ведёт себя иначе, чем Postgres | ложные тесты | контрактные тесты на обеих реализациях, ограничения документированы |
| Паника или отмена запроса оставляет транзакцию | блокировки и утечки | `Drop` UoW, таймауты, отмена через `CancelRequest`, soak-тесты |
| Валидация в DTO расходится с инвариантами домена | противоречивые ошибки | домен — источник истины, DTO-валидация — ранний фильтр |
| Observability стоит дорого | latency и RSS | сэмплирование, лимиты атрибутов, отключаемые экспортёры |
| Публичный API меняется до стабилизации | ломающие изменения | версионирование после B8, `semver` только для стабильных крейтов |
| SSR-семантика расходится с клиентом | hydration mismatch | единый компилятор и golden-тесты, см. `docs/backend/ssr.md` |

Открытые вопросы:

1. Нужен ли `worker` scope в публичном DI или достаточно `singleton` + явной инициализации в worker'е?
2. Делать ли `AppContext` generic по инфраструктуре или фиксированным struct'ом с `Arc<dyn Trait>` на границе?
3. Включать ли `deny_unknown_fields` по умолчанию для всех команд или только для критичных?
4. Какой формат outbox: таблица в БД приложения или отдельная схема?
5. Нужен ли встроенный rate limit на общем хранилище или только per-worker до появления Redis?
6. Нужен ли 103 Early Hints для preload SSR-ресурсов, и кто его реализует: `silent-httpd` или приложение?
7. Где граница между application service и domain service при нескольких агрегатах?
8. Когда вводить compile-time проверку SQL: до B7 или после стабилизации схемы?
9. Нужен ли встроенный OpenAPI-генератор из router-метаданных или отдельный крейт?
10. Какой минимум observability обязателен для B6, а что уходит в адаптеры?

## 11. Текущий статус

- Этапы B0–B8 закрыты в объёме, зафиксированном в §9.1; с 2026-12-15 B2–B7 закрыты полностью, частичным остаётся B8 (настоящий progressive TSX/асинхронный движок и TTFB/HTTP-бенчмарк SSR; Rust `View` progressive, pull-based chunked `ssr_stream` и production-бенчмарк готовы). Content negotiation интегрирована в `silent-app` (`silent_app::negotiation`), каталог DDD-модулей и кэш/спецификация репозиториев закрыты (`silent_app::modules`, `CachedRepository`/`RepositorySpec`).
- `silent-app` даёт `App`/`Service`, router, extractors, validation, middleware, JWT (HS256/RS256/ES256, JWKS, ротация по `kid`, отзыв, strict fail-fast), password API (Argon2id/bcrypt), cookie-сессии с внешним `SessionStore` и idle-timeout, rate limit с подключаемым `RateLimitStore`, JSON-лимиты глубины/полей, metrics, health и graceful shutdown; защита от brute force (`brute_force::BruteForceProtector` — lockout с экспоненциальным backoff, bounded `max_keys`/`attempt_ttl`, injectable `Clock`, `Send + Sync + Clone`); экспорт observability — Prometheus text 0.0.4 (`render_prometheus`) и OTLP JSON метрик (`render_otlp_metrics_json`, `OtlpResource`); hot reload конфигурации — `silent_app::hot_reload::HotConfig` с версионированным снимком (`current`/`reload`/`reload_from_file`/`reload_if_changed`), интеграцией `App::with_hot_config`/`config_opt`/`config_require`, `RequestContext::config*` и `Injectable for Config` в DI (2026-12-15, `tests/hot_reload.rs` — 15).
- Аутентификация остаётся примитивной, а не протокольной (решение 2026-12-15, §1): OAuth2/OIDC-клиент и WebAuthn-сервер в ядро не входят и в объём B0–B8 не включены; интеграция внешнего провайдера — адаптер приложения поверх `Authenticator`/`AuthMiddleware` или `AuthVerifier<T>` + `Auth<T>`. Готовый OAuth2-адаптер отдельным крейтом не запланирован.
- `silent-app-orm` работает с Postgres по wire protocol на io_uring без Tokio: пул, транзакции/savepoints, миграции с checksums, COPY, LISTEN/NOTIFY, streaming rows; кэш-декоратор `CachedRepository`/`RepositorySpec` и `PgNotifyHub` (fan-out одним слушателем нескольким подписчикам/воркерам через `PgListener::poll_to_hub`) закрыты 2026-12-15.
- `silent-app-events` даёт typed in-process bus и outbox (`MemoryOutbox`/`PersistentBus`); с 2026-12-15 — `EventScheduler` (отложенные события, `Backoff`, `max_attempts`, bounded queue, отмена) и контракт внешнего брокера `EventBroker`/`MemoryBroker`/`BrokerBridge` (межпроцессная at-least-once доставка, ack/nack/requeue, дедупликация по origin, `publish_persistent` через outbox); конкретные NATS/Redis/Kafka адаптеры реализуются поверх трейта вне ядра. Фабрика worker-состояния (B2) опирается на `silent-httpd::serve_workers_with_factory`, создающий сервис на worker'е (см. `docs/server/architecture.md` §11).
- `silent-ssr` исполняет Rust/TSX и JS-бандлы в процессе, поддерживает streaming HTML и Vite-манифест для гидрации; прогрессивный рендер Rust `View`/`Document` отдаёт чанки во время обхода, `App::ssr_stream` использует pull-based `BodyStream` с `chunk_size` и backpressure, production-бенчмарк — `scripts/bench-ssr-rust.mjs` (`crates/silent-ssr/examples/bench_ssr.rs`); TSX/QuickJS остаётся синхронным.
- `silent-io` дополнительно предоставляет `spawn_blocking` — ограниченный пул потоков для DNS и других блокирующих вызовов.
- Серверное направление прошло M0–M9; M10 не закрыт: последняя серия 2026-12-15 даёт 1.29× RPS (626 586 против 486 273) при p50 66 µs против 124 µs, p99 на шумной машине нестабилен (медиана 1710 µs против 236 µs у hyper/tokio), RSS 4.58 MB против 4.62 MB, то есть цель ≤ 0.5× не выполнена. Подробности и методика — `docs/server/architecture.md` §8/§11.
