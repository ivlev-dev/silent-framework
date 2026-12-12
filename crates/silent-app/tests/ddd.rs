mod support;

#[path = "../examples/ddd.rs"]
mod ddd;

use serde_json::Value;
use silent_app::{Config, Headers, Method, Response, StatusCode};
use silent_app_events::EventError;
use silent_app_orm::Repository;

use ddd::application::{
    ApplicationError, CancelOrder, GetOrder, ListOrders, OrderService, PlaceOrder,
};
use ddd::domain::{DomainError, Email, Order, OrderId, OrderItem, OrderStatus, UserId};
use ddd::infrastructure::{AuditKind, DddApp};
use support::{block_on, body_text, header, request, request_json, request_with_headers};

fn test_config() -> Config {
    Config::new()
        .set("auth.token", "secret-token")
        .set("orders.operator", "operator")
}

fn harness() -> DddApp {
    ddd::infrastructure::assemble(test_config()).expect("ddd application")
}

fn service(harness: &DddApp) -> OrderService {
    harness
        .app
        .state::<OrderService>()
        .expect("order service")
        .as_ref()
        .clone()
}

fn email() -> Email {
    Email::parse("ada@example.com").expect("email")
}

fn item(quantity: u32) -> OrderItem {
    OrderItem::new("silent-handbook", quantity, 500).expect("order item")
}

fn place_order() -> PlaceOrder {
    PlaceOrder {
        customer: email(),
        items: vec![item(2)],
    }
}

fn json_body(response: &Response) -> Value {
    serde_json::from_slice(&response.body).expect("json body")
}

fn authorized(method: Method, target: &str) -> silent_app::Request {
    let mut headers = Headers::new();
    headers
        .append_str("authorization", "Bearer secret-token")
        .expect("authorization header");
    request_with_headers(method, target, &[], headers)
}

#[test]
fn domain_rejects_empty_orders_zero_quantities_and_bad_emails() {
    let empty = Order::place(OrderId::new(1), email(), Vec::new());
    assert_eq!(empty.unwrap_err(), DomainError::EmptyOrder);

    let zero = OrderItem::new("silent-handbook", 0, 500);
    assert_eq!(zero.unwrap_err(), DomainError::ZeroQuantity);

    assert!(Email::parse("not-an-email").is_err());
}

#[test]
fn domain_allows_a_single_cancellation_transition() {
    let order = Order::place(OrderId::new(7), email(), vec![item(3)]).expect("order");
    assert_eq!(order.status(), OrderStatus::Placed);
    assert_eq!(order.total_cents(), 1500);

    let cancelled = order.cancel().expect("cancel");
    assert_eq!(cancelled.status(), OrderStatus::Cancelled);

    let error = cancelled.cancel().unwrap_err();
    assert_eq!(
        error,
        DomainError::InvalidTransition {
            from: OrderStatus::Cancelled,
            to: OrderStatus::Cancelled,
        }
    );
}

#[test]
fn placing_an_order_persists_it_and_delivers_the_event() {
    let harness = harness();
    let service = service(&harness);

    let order = block_on(service.place(place_order())).expect("place order");
    assert_eq!(order.id().value(), 1);
    assert_eq!(order.total_cents(), 1000);

    let stored = block_on(harness.repository.find(order.id())).expect("find");
    assert_eq!(stored.as_ref(), Some(&order));
    assert_eq!(block_on(harness.repository.count()).expect("count"), 1);

    assert_eq!(harness.audit.placed(), 1);
    let entries = harness.audit.entries();
    let entry = entries.first().expect("audit entry");
    assert_eq!(entry.kind, AuditKind::Placed);
    assert_eq!(entry.kind.as_str(), "placed");
    assert_eq!(entry.order_id, 1);
    assert_eq!(entry.subject, "ada@example.com");
    assert_eq!(entry.amount_cents, 1000);
}

#[test]
fn a_failing_event_subscriber_compensates_the_committed_order() {
    let harness = harness();
    let _failing = harness
        .events
        .subscribe::<ddd::domain::OrderPlaced, _, _>(|_event| async {
            Err::<(), _>(EventError::handler("audit sink is down"))
        });
    let service = service(&harness);

    let result = block_on(service.place(place_order()));
    assert!(matches!(result, Err(ApplicationError::EventDelivery(_))));
    assert_eq!(block_on(harness.repository.count()).expect("count"), 0);
    assert!(block_on(harness.repository.find(&OrderId::new(1)))
        .expect("find")
        .is_none());
}

#[test]
fn a_repository_conflict_rolls_back_the_unit_of_work() {
    let harness = harness();
    let seeded = Order::place(OrderId::new(2), email(), vec![item(1)]).expect("seed order");
    block_on(harness.repository.insert(seeded)).expect("seed insert");
    let service = service(&harness);

    let result = block_on(service.place(place_order()));
    assert!(matches!(result, Err(ApplicationError::Repository(_))));
    assert_eq!(block_on(harness.repository.count()).expect("count"), 1);
    assert!(block_on(harness.repository.find(&OrderId::new(1)))
        .expect("find")
        .is_none());
}

#[test]
fn cancelling_is_allowed_once_and_only_for_the_operator() {
    let harness = harness();
    let service = service(&harness);
    let order = block_on(service.place(place_order())).expect("place");

    let intruder = block_on(service.cancel(CancelOrder {
        id: *order.id(),
        actor: UserId::new("intruder"),
    }));
    assert!(matches!(intruder, Err(ApplicationError::Forbidden)));

    let cancelled = block_on(service.cancel(CancelOrder {
        id: *order.id(),
        actor: UserId::new("operator"),
    }))
    .expect("cancel");
    assert_eq!(cancelled.status(), OrderStatus::Cancelled);
    assert_eq!(harness.audit.cancelled(), 1);

    let repeated = block_on(service.cancel(CancelOrder {
        id: *order.id(),
        actor: UserId::new("operator"),
    }));
    assert!(matches!(
        repeated,
        Err(ApplicationError::Domain(
            DomainError::InvalidTransition { .. }
        ))
    ));
}

#[test]
fn listing_and_loading_orders_respects_pagination_and_not_found() {
    let harness = harness();
    let service = service(&harness);
    block_on(service.place(place_order())).expect("first order");
    block_on(service.place(place_order())).expect("second order");

    let all = block_on(service.list(ListOrders {
        offset: 0,
        limit: None,
    }))
    .expect("list");
    assert_eq!(all.len(), 2);

    let page = block_on(service.list(ListOrders {
        offset: 1,
        limit: Some(1),
    }))
    .expect("page");
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id().value(), 2);

    let found = block_on(service.get(GetOrder {
        id: OrderId::new(1),
    }))
    .expect("get");
    assert_eq!(found.id().value(), 1);

    let missing = block_on(service.get(GetOrder {
        id: OrderId::new(99),
    }));
    assert!(matches!(missing, Err(ApplicationError::NotFound)));
}

#[test]
fn validation_reports_422_for_the_http_boundary() {
    let harness = harness();
    let app = &harness.app;

    let bad_email = block_on(app.handle(request_json(
        Method::Post,
        "/orders",
        r#"{"customer":"not-an-email","items":[{"sku":"book","quantity":1,"unit_price_cents":100}]}"#,
    )));
    assert_eq!(bad_email.status, StatusCode::UNPROCESSABLE_CONTENT);
    let body = json_body(&bad_email);
    assert_eq!(body["errors"][0]["field"], "customer");
    assert_eq!(body["errors"][0]["code"], "email");

    let empty_items = block_on(app.handle(request_json(
        Method::Post,
        "/orders",
        r#"{"customer":"ada@example.com","items":[]}"#,
    )));
    assert_eq!(empty_items.status, StatusCode::UNPROCESSABLE_CONTENT);
    let body = json_body(&empty_items);
    assert!(body["errors"].as_array().is_some_and(|errors| errors
        .iter()
        .any(|error| error["field"] == "items" && error["code"] == "custom")));

    let zero_quantity = block_on(app.handle(request_json(
        Method::Post,
        "/orders",
        r#"{"customer":"ada@example.com","items":[{"sku":"book","quantity":0,"unit_price_cents":100}]}"#,
    )));
    assert_eq!(zero_quantity.status, StatusCode::UNPROCESSABLE_CONTENT);
}

#[test]
fn end_to_end_post_get_delete_through_app_handle() {
    let harness = harness();
    let app = &harness.app;
    block_on(app.startup()).expect("startup");

    let created = block_on(app.handle(request_json(
        Method::Post,
        "/orders",
        r#"{"customer":"ada@example.com","items":[{"sku":"book","quantity":2,"unit_price_cents":450}]}"#,
    )));
    assert_eq!(created.status, StatusCode::CREATED);
    assert!(header(&created, "x-request-id").is_some());
    let body = json_body(&created);
    assert_eq!(body["status"], "placed");
    assert_eq!(body["customer"], "ada@example.com");
    assert_eq!(body["total_cents"], 900);
    let id = body["id"].as_u64().expect("order id");

    let fetched = block_on(app.handle(request(Method::Get, &format!("/orders/{id}"))));
    assert_eq!(fetched.status, StatusCode::OK);
    assert_eq!(json_body(&fetched)["status"], "placed");

    let unauthorized = block_on(app.handle(request(Method::Delete, &format!("/orders/{id}"))));
    assert_eq!(unauthorized.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&unauthorized, "www-authenticate").as_deref(),
        Some("Bearer")
    );

    let cancelled = block_on(app.handle(authorized(Method::Delete, &format!("/orders/{id}"))));
    assert_eq!(cancelled.status, StatusCode::OK);
    assert_eq!(json_body(&cancelled)["status"], "cancelled");

    let repeated = block_on(app.handle(authorized(Method::Delete, &format!("/orders/{id}"))));
    assert_eq!(repeated.status, StatusCode::CONFLICT);

    let missing = block_on(app.handle(request(Method::Get, "/orders/999")));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let list = block_on(app.handle(request(Method::Get, "/orders")));
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(json_body(&list).as_array().expect("order list").len(), 1);

    let health = block_on(app.handle(request(Method::Get, "/health")));
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(json_body(&health)["status"], "ok");

    let page = block_on(app.handle(request(Method::Get, "/")));
    assert_eq!(page.status, StatusCode::OK);
    let html = body_text(&page);
    assert!(html.contains("Orders"));
    assert!(html.contains("ada@example.com"));

    assert!(harness.metrics.requests_total() >= 9);
    assert_eq!(harness.audit.placed(), 1);
    assert_eq!(harness.audit.cancelled(), 1);

    block_on(app.shutdown()).expect("shutdown");
}
