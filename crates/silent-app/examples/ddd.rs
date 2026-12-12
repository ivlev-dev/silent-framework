#![forbid(unsafe_code)]

pub mod domain {
    use std::fmt;

    use silent_app_events::Event;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Email(String);

    impl Email {
        pub fn parse(value: impl Into<String>) -> Result<Self, DomainError> {
            let value = value.into();
            if is_email(&value) {
                Ok(Self(value))
            } else {
                Err(DomainError::InvalidEmail(value))
            }
        }

        pub fn as_str(&self) -> &str {
            &self.0
        }
    }

    fn is_email(value: &str) -> bool {
        if value.chars().any(char::is_whitespace) {
            return false;
        }
        let Some((local, host)) = value.split_once('@') else {
            return false;
        };
        !local.is_empty()
            && !host.is_empty()
            && !host.contains('@')
            && host.contains('.')
            && !host.starts_with('.')
            && !host.ends_with('.')
    }

    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct UserId(String);

    impl UserId {
        pub fn new(value: impl Into<String>) -> Self {
            Self(value.into())
        }

        pub fn as_str(&self) -> &str {
            &self.0
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct OrderId(u64);

    impl OrderId {
        pub const fn new(value: u64) -> Self {
            Self(value)
        }

        pub const fn value(self) -> u64 {
            self.0
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OrderItem {
        sku: String,
        quantity: u32,
        unit_price_cents: u64,
    }

    impl OrderItem {
        pub fn new(
            sku: impl Into<String>,
            quantity: u32,
            unit_price_cents: u64,
        ) -> Result<Self, DomainError> {
            let sku = sku.into();
            if sku.trim().is_empty() {
                return Err(DomainError::EmptySku);
            }
            if quantity == 0 {
                return Err(DomainError::ZeroQuantity);
            }
            Ok(Self {
                sku,
                quantity,
                unit_price_cents,
            })
        }

        pub fn sku(&self) -> &str {
            &self.sku
        }

        pub fn quantity(&self) -> u32 {
            self.quantity
        }

        pub fn unit_price_cents(&self) -> u64 {
            self.unit_price_cents
        }

        pub fn total_cents(&self) -> u64 {
            u64::from(self.quantity).saturating_mul(self.unit_price_cents)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum OrderStatus {
        Placed,
        Cancelled,
    }

    impl OrderStatus {
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::Placed => "placed",
                Self::Cancelled => "cancelled",
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Order {
        id: OrderId,
        customer: Email,
        items: Vec<OrderItem>,
        status: OrderStatus,
    }

    impl Order {
        pub fn place(
            id: OrderId,
            customer: Email,
            items: Vec<OrderItem>,
        ) -> Result<Self, DomainError> {
            if items.is_empty() {
                return Err(DomainError::EmptyOrder);
            }
            Ok(Self {
                id,
                customer,
                items,
                status: OrderStatus::Placed,
            })
        }

        pub fn transition(self, next: OrderStatus) -> Result<Self, DomainError> {
            if matches!(
                (self.status, next),
                (OrderStatus::Placed, OrderStatus::Cancelled)
            ) {
                Ok(Self {
                    status: next,
                    ..self
                })
            } else {
                Err(DomainError::InvalidTransition {
                    from: self.status,
                    to: next,
                })
            }
        }

        pub fn cancel(self) -> Result<Self, DomainError> {
            self.transition(OrderStatus::Cancelled)
        }

        pub fn id(&self) -> &OrderId {
            &self.id
        }

        pub fn customer(&self) -> &Email {
            &self.customer
        }

        pub fn items(&self) -> &[OrderItem] {
            &self.items
        }

        pub fn status(&self) -> OrderStatus {
            self.status
        }

        pub fn total_cents(&self) -> u64 {
            self.items
                .iter()
                .map(OrderItem::total_cents)
                .fold(0, u64::saturating_add)
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum DomainError {
        InvalidEmail(String),
        EmptySku,
        ZeroQuantity,
        EmptyOrder,
        InvalidTransition { from: OrderStatus, to: OrderStatus },
    }

    impl DomainError {
        pub fn is_conflict(&self) -> bool {
            matches!(self, Self::InvalidTransition { .. })
        }
    }

    impl fmt::Display for DomainError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::InvalidEmail(value) => {
                    write!(formatter, "`{value}` is not a valid email address")
                }
                Self::EmptySku => formatter.write_str("order item sku must not be empty"),
                Self::ZeroQuantity => formatter.write_str("order item quantity must be positive"),
                Self::EmptyOrder => formatter.write_str("an order must contain at least one item"),
                Self::InvalidTransition { from, to } => write!(
                    formatter,
                    "order status cannot move from {} to {}",
                    from.as_str(),
                    to.as_str()
                ),
            }
        }
    }

    impl std::error::Error for DomainError {}

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OrderPlaced {
        pub order_id: OrderId,
        pub customer: Email,
        pub total_cents: u64,
    }

    impl Event for OrderPlaced {}

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OrderCancelled {
        pub order_id: OrderId,
        pub actor: UserId,
    }

    impl Event for OrderCancelled {}
}

pub mod application {
    use std::sync::Arc;

    use silent_app::{injectable, Config};
    use silent_app_events::{EventBus, EventError};
    use silent_app_orm::{MemoryRepository, OrmError, Query as OrmQuery, Repository};

    use super::domain::{
        DomainError, Email, Order, OrderCancelled, OrderId, OrderItem, OrderPlaced, UserId,
    };

    #[derive(Debug, Clone)]
    pub struct PlaceOrder {
        pub customer: Email,
        pub items: Vec<OrderItem>,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct GetOrder {
        pub id: OrderId,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct ListOrders {
        pub offset: usize,
        pub limit: Option<usize>,
    }

    #[derive(Debug, Clone)]
    pub struct CancelOrder {
        pub id: OrderId,
        pub actor: UserId,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum ApplicationError {
        Domain(DomainError),
        NotFound,
        Forbidden,
        Repository(String),
        EventDelivery(String),
        Compensation(String),
        Configuration(String),
    }

    impl ApplicationError {
        fn repository(error: OrmError) -> Self {
            Self::Repository(error.to_string())
        }
    }

    impl From<DomainError> for ApplicationError {
        fn from(error: DomainError) -> Self {
            Self::Domain(error)
        }
    }

    impl std::fmt::Display for ApplicationError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Domain(error) => error.fmt(formatter),
                Self::NotFound => formatter.write_str("order not found"),
                Self::Forbidden => formatter.write_str("the principal may not cancel this order"),
                Self::Repository(message) => write!(formatter, "repository failed: {message}"),
                Self::EventDelivery(message) => {
                    write!(formatter, "event delivery failed: {message}")
                }
                Self::Compensation(message) => {
                    write!(formatter, "compensation failed: {message}")
                }
                Self::Configuration(message) => {
                    write!(formatter, "configuration failed: {message}")
                }
            }
        }
    }

    impl std::error::Error for ApplicationError {}

    #[derive(Clone)]
    pub struct OrderService {
        repository: Arc<MemoryRepository<Order>>,
        events: EventBus,
        config: Config,
    }

    #[injectable]
    impl OrderService {
        fn new(repository: Arc<MemoryRepository<Order>>, events: EventBus, config: Config) -> Self {
            Self {
                repository,
                events,
                config,
            }
        }
    }

    impl OrderService {
        pub async fn place(&self, command: PlaceOrder) -> Result<Order, ApplicationError> {
            let count = self
                .repository
                .count()
                .await
                .map_err(ApplicationError::repository)?;
            let sequence = u64::try_from(count).map_err(|_| {
                ApplicationError::Repository("order sequence exceeds u64".to_owned())
            })?;
            let next = sequence.checked_add(1).ok_or_else(|| {
                ApplicationError::Repository("order sequence is exhausted".to_owned())
            })?;
            let order = Order::place(OrderId::new(next), command.customer, command.items)?;

            let mut unit = self.repository.begin();
            if let Err(error) = unit.insert(order.clone()).await {
                unit.rollback().await;
                return Err(ApplicationError::repository(error));
            }
            unit.commit().await.map_err(ApplicationError::repository)?;

            let event = OrderPlaced {
                order_id: *order.id(),
                customer: order.customer().clone(),
                total_cents: order.total_cents(),
            };
            if let Err(error) = self.events.publish(event).await {
                return self.compensate_place(&order, error).await;
            }
            Ok(order)
        }

        async fn compensate_place(
            &self,
            order: &Order,
            error: EventError,
        ) -> Result<Order, ApplicationError> {
            match self.repository.delete(order.id()).await {
                Ok(_) => Err(ApplicationError::EventDelivery(error.to_string())),
                Err(rollback) => Err(ApplicationError::Compensation(format!(
                    "{error}; compensation failed: {rollback}"
                ))),
            }
        }

        pub async fn cancel(&self, command: CancelOrder) -> Result<Order, ApplicationError> {
            let current = self.load(command.id).await?;
            self.authorize_cancel(&current, &command.actor)?;
            let cancelled = current.clone().cancel()?;
            let updated = self
                .repository
                .update(cancelled)
                .await
                .map_err(ApplicationError::repository)?;
            let event = OrderCancelled {
                order_id: *updated.id(),
                actor: command.actor,
            };
            if let Err(error) = self.events.publish(event).await {
                return match self.repository.update(current).await {
                    Ok(_) => Err(ApplicationError::EventDelivery(error.to_string())),
                    Err(rollback) => Err(ApplicationError::Compensation(format!(
                        "{error}; compensation failed: {rollback}"
                    ))),
                };
            }
            Ok(updated)
        }

        fn authorize_cancel(&self, order: &Order, actor: &UserId) -> Result<(), ApplicationError> {
            let operator = self
                .config
                .get::<String>("orders.operator")
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?
                .unwrap_or_else(|| "operator".to_owned());
            if actor.as_str() == operator.as_str() || actor.as_str() == order.customer().as_str() {
                Ok(())
            } else {
                Err(ApplicationError::Forbidden)
            }
        }

        pub async fn get(&self, query: GetOrder) -> Result<Order, ApplicationError> {
            self.load(query.id).await
        }

        async fn load(&self, id: OrderId) -> Result<Order, ApplicationError> {
            self.repository
                .find(&id)
                .await
                .map_err(ApplicationError::repository)?
                .ok_or(ApplicationError::NotFound)
        }

        pub async fn list(&self, command: ListOrders) -> Result<Vec<Order>, ApplicationError> {
            let default_limit = self
                .config
                .get::<usize>("orders.page_size")
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?
                .unwrap_or(20)
                .max(1);
            let max_limit = self
                .config
                .get::<usize>("orders.max_page_size")
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?
                .unwrap_or(100)
                .max(default_limit);
            let limit = command.limit.unwrap_or(default_limit).clamp(1, max_limit);
            let query = OrmQuery::page(command.offset, limit);
            self.repository
                .list_page(query)
                .await
                .map_err(ApplicationError::repository)
        }
    }
}

pub mod infrastructure {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use silent_app::{
        App, AppError, AuthVerifier, Bearer, Config, DiError, FromRequest, Metrics, RequestId,
        BEARER_CHALLENGE,
    };
    use silent_app_events::{EventBus, EventError, Subscription};
    use silent_app_orm::{Entity, MemoryRepository};
    use silent_ssr::{Document, Element, For, Head, If};

    use super::application::OrderService;
    use super::domain::{Order, OrderCancelled, OrderId, OrderPlaced, UserId};
    use super::interface::{OrderController, PageController};

    impl Entity for Order {
        type Id = OrderId;

        fn id(&self) -> &Self::Id {
            Order::id(self)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuditKind {
        Placed,
        Cancelled,
    }

    impl AuditKind {
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::Placed => "placed",
                Self::Cancelled => "cancelled",
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AuditEntry {
        pub kind: AuditKind,
        pub order_id: u64,
        pub subject: String,
        pub amount_cents: u64,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct AuditSummary {
        pub placed: u64,
        pub cancelled: u64,
    }

    #[derive(Debug, Default)]
    pub struct AuditLog {
        placed: AtomicU64,
        cancelled: AtomicU64,
        entries: Mutex<Vec<AuditEntry>>,
    }

    impl AuditLog {
        pub fn placed(&self) -> u64 {
            self.placed.load(Ordering::Relaxed)
        }

        pub fn cancelled(&self) -> u64 {
            self.cancelled.load(Ordering::Relaxed)
        }

        pub fn entries(&self) -> Vec<AuditEntry> {
            match self.entries.lock() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            }
        }

        pub fn summary(&self) -> AuditSummary {
            AuditSummary {
                placed: self.placed(),
                cancelled: self.cancelled(),
            }
        }

        fn record_placed(&self, order_id: u64, subject: String, amount_cents: u64) {
            self.placed.fetch_add(1, Ordering::Relaxed);
            self.push(AuditEntry {
                kind: AuditKind::Placed,
                order_id,
                subject,
                amount_cents,
            });
        }

        fn record_cancelled(&self, order_id: u64, subject: String) {
            self.cancelled.fetch_add(1, Ordering::Relaxed);
            self.push(AuditEntry {
                kind: AuditKind::Cancelled,
                order_id,
                subject,
                amount_cents: 0,
            });
        }

        fn push(&self, entry: AuditEntry) {
            match self.entries.lock() {
                Ok(mut guard) => guard.push(entry),
                Err(poisoned) => poisoned.into_inner().push(entry),
            }
        }
    }

    struct AuditSubscriptions {
        _placed: Subscription,
        _cancelled: Subscription,
    }

    fn subscribe_audit(events: &EventBus, audit: Arc<AuditLog>) -> AuditSubscriptions {
        let placed_audit = Arc::clone(&audit);
        let placed = events.subscribe::<OrderPlaced, _, _>(move |event| {
            let audit = Arc::clone(&placed_audit);
            async move {
                audit.record_placed(
                    event.order_id.value(),
                    event.customer.as_str().to_owned(),
                    event.total_cents,
                );
                Ok::<(), EventError>(())
            }
        });
        let cancelled_audit = Arc::clone(&audit);
        let cancelled = events.subscribe::<OrderCancelled, _, _>(move |event| {
            let audit = Arc::clone(&cancelled_audit);
            async move {
                audit.record_cancelled(event.order_id.value(), event.actor.as_str().to_owned());
                Ok::<(), EventError>(())
            }
        });
        AuditSubscriptions {
            _placed: placed,
            _cancelled: cancelled,
        }
    }

    pub struct DddApp {
        pub app: App,
        pub repository: Arc<MemoryRepository<Order>>,
        pub events: EventBus,
        pub audit: Arc<AuditLog>,
        pub metrics: Metrics,
    }

    pub fn assemble(config: Config) -> Result<DddApp, DiError> {
        let config = config
            .with_default("auth.token", "secret-token")
            .with_default("orders.operator", "operator")
            .with_default("orders.page_size", 20usize)
            .with_default("orders.max_page_size", 100usize);
        let repository = Arc::new(MemoryRepository::<Order>::new());
        let events = EventBus::new();
        let audit = Arc::new(AuditLog::default());
        let subscriptions = subscribe_audit(&events, Arc::clone(&audit));
        let metrics = Metrics::new();
        let token = config.get::<String>("auth.token").ok().flatten();
        let verifier = AuthVerifier::<UserId>::new(move |ctx| {
            let bearer = Bearer::from_request(ctx)?;
            match token.as_deref() {
                Some(expected) if bearer.as_str() == expected => Ok(UserId::new("operator")),
                _ => Err(AppError::unauthorized_challenge(
                    "invalid token",
                    BEARER_CHALLENGE,
                )),
            }
        });

        let app = App::new()
            .config(config)
            .with_metrics_instance(metrics.clone())
            .health("/health")
            .with_middleware(RequestId::new())
            .provide_arc(Arc::clone(&repository))
            .provide(events.clone())
            .provide(Arc::clone(&audit))
            .provide(subscriptions)
            .provide(verifier)
            .provide_injectable::<OrderService>()?
            .inject_controller::<OrderController>()?
            .inject_controller::<PageController>()?
            .on_startup(|| async {
                println!("ddd startup: domain, application and infrastructure wired");
                Ok(())
            })
            .on_shutdown(|| async {
                println!("ddd shutdown: releasing in-memory adapters");
                Ok(())
            });

        Ok(DddApp {
            app,
            repository,
            events,
            audit,
            metrics,
        })
    }

    pub fn render_page(orders: &[Order], summary: AuditSummary) -> Document {
        let body = Element::new("main")
            .attr("class", "orders")
            .child(Element::new("h1").text("Orders"))
            .child(Element::new("p").attr("class", "audit").text(format!(
                "placed: {}, cancelled: {}",
                summary.placed, summary.cancelled
            )))
            .child(If::new(
                orders.is_empty(),
                Element::new("p")
                    .attr("class", "empty")
                    .text("No orders yet"),
            ))
            .child(
                Element::new("ul")
                    .attr("class", "order-list")
                    .child(For::new(orders.to_vec(), |order| {
                        Element::new("li")
                            .attr("data-id", order.id().value().to_string())
                            .child(Element::new("strong").text(order.customer().as_str()))
                            .child(Element::new("span").text(format!(
                                " {} · {} item(s) · {}¢",
                                order.status().as_str(),
                                order.items().len(),
                                order.total_cents()
                            )))
                    })),
            );
        let head = Head::new()
            .meta_charset("utf-8")
            .meta("viewport", "width=device-width, initial-scale=1")
            .style("body{font-family:system-ui;margin:2rem}.order-list span{color:#555}");
        Document::new("Orders").head(head).body(body)
    }
}

pub mod interface {
    use std::sync::Arc;

    use serde::{Deserialize, Serialize};
    use silent_app::{
        controller, AppError, Auth, Html, Json, Path, Query, StatusCode, Validate, Validated,
    };
    use silent_ssr::Document;

    use super::application::{
        ApplicationError, CancelOrder, GetOrder, ListOrders, OrderService, PlaceOrder,
    };
    use super::domain::{DomainError, Email, Order, OrderId, OrderItem, UserId};
    use super::infrastructure::{render_page, AuditLog};

    #[derive(Debug, Deserialize, Validate)]
    pub struct PlaceOrderItemDto {
        #[validate(length(min = 1, max = 64))]
        pub sku: String,
        #[validate(range(min = 1, max = 10_000))]
        pub quantity: u32,
        #[validate(range(max = 100_000_000))]
        pub unit_price_cents: u64,
    }

    fn non_empty_items(items: &[PlaceOrderItemDto]) -> Result<(), String> {
        if items.is_empty() {
            Err("at least one order item is required".to_owned())
        } else {
            Ok(())
        }
    }

    #[derive(Debug, Deserialize, Validate)]
    pub struct PlaceOrderDto {
        #[validate(email)]
        pub customer: String,
        #[validate(nested, custom = "non_empty_items")]
        pub items: Vec<PlaceOrderItemDto>,
    }

    #[derive(Debug, Default, Deserialize)]
    pub struct ListOrdersQuery {
        pub offset: Option<usize>,
        pub limit: Option<usize>,
    }

    #[derive(Debug, Clone, Serialize)]
    pub struct OrderItemView {
        pub sku: String,
        pub quantity: u32,
        pub unit_price_cents: u64,
    }

    #[derive(Debug, Clone, Serialize)]
    pub struct OrderView {
        pub id: u64,
        pub customer: String,
        pub status: &'static str,
        pub items: Vec<OrderItemView>,
        pub total_cents: u64,
    }

    impl From<&Order> for OrderView {
        fn from(order: &Order) -> Self {
            Self {
                id: order.id().value(),
                customer: order.customer().as_str().to_owned(),
                status: order.status().as_str(),
                items: order
                    .items()
                    .iter()
                    .map(|item| OrderItemView {
                        sku: item.sku().to_owned(),
                        quantity: item.quantity(),
                        unit_price_cents: item.unit_price_cents(),
                    })
                    .collect(),
                total_cents: order.total_cents(),
            }
        }
    }

    impl PlaceOrderDto {
        fn into_command(self) -> Result<PlaceOrder, AppError> {
            let customer = Email::parse(self.customer).map_err(domain_error)?;
            let items = self
                .items
                .into_iter()
                .map(|item| OrderItem::new(item.sku, item.quantity, item.unit_price_cents))
                .collect::<Result<Vec<_>, DomainError>>()
                .map_err(domain_error)?;
            Ok(PlaceOrder { customer, items })
        }
    }

    pub fn domain_error(error: DomainError) -> AppError {
        if error.is_conflict() {
            AppError::conflict(error.to_string())
        } else {
            AppError::unprocessable(error.to_string())
        }
    }

    pub fn map_error(error: ApplicationError) -> AppError {
        match error {
            ApplicationError::Domain(error) => domain_error(error),
            ApplicationError::NotFound => AppError::not_found("order not found"),
            ApplicationError::Forbidden => AppError::forbidden(error.to_string()),
            ApplicationError::Repository(message)
            | ApplicationError::EventDelivery(message)
            | ApplicationError::Compensation(message)
            | ApplicationError::Configuration(message) => AppError::internal(message),
        }
    }

    pub struct OrderController {
        service: OrderService,
    }

    #[controller("/orders")]
    impl OrderController {
        fn new(service: OrderService) -> Self {
            Self { service }
        }

        #[get("/")]
        async fn list(
            &self,
            Query(query): Query<ListOrdersQuery>,
        ) -> Result<Json<Vec<OrderView>>, AppError> {
            let orders = self
                .service
                .list(ListOrders {
                    offset: query.offset.unwrap_or(0),
                    limit: query.limit,
                })
                .await
                .map_err(map_error)?;
            Ok(Json(orders.iter().map(OrderView::from).collect()))
        }

        #[get("/{id}")]
        async fn show(&self, Path(id): Path<u64>) -> Result<Json<OrderView>, AppError> {
            let order = self
                .service
                .get(GetOrder {
                    id: OrderId::new(id),
                })
                .await
                .map_err(map_error)?;
            Ok(Json(OrderView::from(&order)))
        }

        #[post("/")]
        async fn place(
            &self,
            Validated(input): Validated<PlaceOrderDto>,
        ) -> Result<(StatusCode, Json<OrderView>), AppError> {
            let order = self
                .service
                .place(input.into_command()?)
                .await
                .map_err(map_error)?;
            Ok((StatusCode::CREATED, Json(OrderView::from(&order))))
        }

        #[delete("/{id}")]
        async fn cancel(
            &self,
            Path(id): Path<u64>,
            Auth(actor): Auth<UserId>,
        ) -> Result<Json<OrderView>, AppError> {
            let order = self
                .service
                .cancel(CancelOrder {
                    id: OrderId::new(id),
                    actor,
                })
                .await
                .map_err(map_error)?;
            Ok(Json(OrderView::from(&order)))
        }
    }

    pub struct PageController {
        service: OrderService,
        audit: Arc<AuditLog>,
    }

    #[controller("/")]
    impl PageController {
        fn new(service: OrderService, audit: Arc<AuditLog>) -> Self {
            Self { service, audit }
        }

        #[get("/")]
        async fn index(&self) -> Result<Html<Document>, AppError> {
            let orders = self
                .service
                .list(ListOrders {
                    offset: 0,
                    limit: None,
                })
                .await
                .map_err(map_error)?;
            Ok(Html(render_page(&orders, self.audit.summary())))
        }
    }
}

#[cfg(not(test))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::net::SocketAddr;

    use silent_app::Config;
    use silent_httpd::HttpServer;
    use silent_io::Runtime;

    use self::domain::OrderPlaced;
    use self::infrastructure::assemble;

    let config = Config::from_env("")
        .with_default("host", "127.0.0.1")
        .with_default("port", 18084u16);
    let host = config.require::<String>("host")?;
    let port = config.require::<u16>("port")?;
    let address: SocketAddr = format!("{host}:{port}").parse()?;
    let runtime = Runtime::new()?;
    let server = HttpServer::bind(address)?;
    let harness = assemble(config)?;
    let subscribers = harness.events.subscriber_count::<OrderPlaced>();
    let audit_entries = harness.audit.entries();
    let cancelled = harness.audit.cancelled();
    let metrics = harness.metrics;
    let _repository = harness.repository;
    let app = harness.app;

    if let Some(entry) = audit_entries.first() {
        println!(
            "last audit: {} #{} {} {}¢",
            entry.kind.as_str(),
            entry.order_id,
            entry.subject,
            entry.amount_cents
        );
    }

    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(4);

    runtime.block_on(app.startup())??;
    println!(
        "ddd demo: http://{address} ({workers} workers, {subscribers} order subscribers, \
         {} audit entries, {cancelled} cancelled, {} requests)",
        audit_entries.len(),
        metrics.requests_total()
    );
    let served = runtime.block_on(server.serve_workers_signals(app.clone(), workers));
    let shutdown = runtime.block_on(app.shutdown());
    served??;
    shutdown??;
    Ok(())
}
