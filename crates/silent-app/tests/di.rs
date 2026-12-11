mod support;

use std::sync::Arc;

use silent_app::{controller, injectable, App, AppContext, DiError, Injectable, Method, Service};
use support::{block_on, body_text, request};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    name: String,
}

#[derive(Debug, PartialEq, Eq)]
struct Repository {
    config: Config,
}

struct ServiceWithTwoDeps {
    config: Config,
    repository: Arc<Repository>,
}

#[injectable]
impl ServiceWithTwoDeps {
    fn new(config: Config, repository: Arc<Repository>) -> Self {
        Self { config, repository }
    }
}

#[derive(Debug)]
struct ServiceWithOneDep {
    config: Config,
}

#[injectable]
impl ServiceWithOneDep {
    fn new(config: Config) -> Self {
        Self { config }
    }
}

struct OptionalService {
    config: Option<Config>,
    repository: Option<Arc<Repository>>,
}

#[injectable]
impl OptionalService {
    fn new(config: Option<Config>, repository: Option<Arc<Repository>>) -> Self {
        Self { config, repository }
    }
}

#[injectable]
#[derive(Clone)]
struct FieldService {
    #[inject]
    config: Config,
    #[inject]
    repository: Arc<Repository>,
    #[inject]
    optional: Option<Config>,
    #[inject]
    context: AppContext,
    #[inject]
    app: App,
}

#[injectable]
struct ContextOnlyService {
    #[inject]
    optional_app: Option<App>,
}

fn repository(name: &str) -> Repository {
    Repository {
        config: Config {
            name: name.to_owned(),
        },
    }
}

fn configured_context() -> AppContext {
    let mut context = AppContext::new();
    context
        .provide(Config {
            name: "service".to_owned(),
        })
        .expect("config");
    context
        .provide_arc(Arc::new(repository("repository")))
        .expect("repository");
    context
}

#[test]
fn injectable_constructor_resolves_one_dependency() {
    let context = configured_context();
    let service = ServiceWithOneDep::inject(&context).expect("service");
    assert_eq!(service.config.name, "service");
}

#[test]
fn injectable_constructor_resolves_two_dependencies() {
    let context = configured_context();
    let service = ServiceWithTwoDeps::inject(&context).expect("service");
    assert_eq!(service.config.name, "service");
    assert_eq!(service.repository.config.name, "repository");
}

#[test]
fn injectable_resolves_arc_and_optional_dependencies() {
    let context = configured_context();
    let service = OptionalService::inject(&context).expect("service");
    assert_eq!(
        service.config,
        Some(Config {
            name: "service".to_owned()
        })
    );
    assert_eq!(
        service.repository.as_deref(),
        Some(&repository("repository"))
    );
}

#[test]
fn injectable_optional_dependencies_are_none_when_missing() {
    let context = AppContext::new();
    let service = OptionalService::inject(&context).expect("service");
    assert_eq!(service.config, None);
    assert_eq!(service.repository, None);
}

#[test]
fn injectable_struct_fields_are_resolved() {
    let app = App::new()
        .provide(Config {
            name: "service".to_owned(),
        })
        .provide_arc(Arc::new(repository("repository")));
    let context = app.context();
    let service = FieldService::inject(&context).expect("service");
    assert_eq!(service.config.name, "service");
    assert_eq!(service.repository.config.name, "repository");
    assert_eq!(
        service.optional,
        Some(Config {
            name: "service".to_owned()
        })
    );
    assert!(!service.context.state_map().is_empty());
    assert_eq!(
        service
            .app
            .state::<Config>()
            .map(|config| config.name.clone()),
        Some("service".to_owned())
    );
}

#[test]
fn optional_app_is_none_without_application_context() {
    let service = ContextOnlyService::inject(&AppContext::new()).expect("service");
    assert!(service.optional_app.is_none());
}

#[test]
fn optional_app_is_some_with_application_context() {
    let app = App::new();
    let service = ContextOnlyService::inject(&app.context()).expect("service");
    assert!(service.optional_app.is_some());
}

#[test]
fn missing_dependency_returns_error() {
    let context = AppContext::new();
    let error = ServiceWithOneDep::inject(&context).expect_err("missing dependency");
    assert!(matches!(error, DiError::Missing(name) if name.contains("Config")));
    assert!(error.to_string().contains("not provided"));
}

#[test]
fn duplicate_dependency_returns_error() {
    let mut context = AppContext::new();
    context
        .provide(Config {
            name: "first".to_owned(),
        })
        .expect("first");
    let error = context
        .provide(Config {
            name: "second".to_owned(),
        })
        .err()
        .expect("duplicate");
    assert!(matches!(error, DiError::Duplicate(name) if name.contains("Config")));
}

#[test]
fn arc_fields_accept_arc_or_value_providers() {
    let app = App::new()
        .provide(Config {
            name: "service".to_owned(),
        })
        .provide(Arc::new(repository("provided-arc")));
    let service = ServiceWithTwoDeps::inject(&app.context()).expect("service");
    assert_eq!(service.repository.config.name, "provided-arc");

    let resolved = app
        .context()
        .resolve::<Arc<Repository>>()
        .expect("arc value");
    assert_eq!(resolved.config.name, "provided-arc");
}

#[test]
fn app_providers_are_shared_between_cloned_workers() {
    let app = App::new().provide_arc(Arc::new(repository("shared")));
    let worker = app.clone();

    let original = app.context().resolve_arc::<Repository>().expect("original");
    let shared = worker
        .context()
        .resolve_arc::<Repository>()
        .expect("worker");
    assert!(Arc::ptr_eq(&original, &shared));

    let via_value = App::new()
        .provide(Config {
            name: "value".to_owned(),
        })
        .context()
        .resolve::<Config>()
        .expect("value");
    assert_eq!(via_value.name, "value");
}

struct UsersController {
    config: Config,
    repository: Arc<Repository>,
}

#[controller("/users")]
impl UsersController {
    fn new(config: Config, repository: Arc<Repository>) -> Self {
        Self { config, repository }
    }

    #[get("/")]
    async fn index(&self) -> String {
        format!("{}:{}", self.config.name, self.repository.config.name)
    }
}

#[injectable]
struct FieldController {
    #[inject]
    config: Config,
}

#[controller("/field")]
impl FieldController {
    #[get("/")]
    async fn label(&self) -> String {
        self.config.name.clone()
    }
}

#[test]
fn controller_is_built_through_injectable_constructor() {
    let app = App::new()
        .provide(Config {
            name: "controller".to_owned(),
        })
        .provide_arc(Arc::new(repository("store")))
        .inject_controller::<UsersController>()
        .expect("controller");

    let response = block_on(app.call(request(Method::Get, "/users/")));
    assert_eq!(body_text(&response), "controller:store");
}

#[test]
fn controller_with_inject_fields_is_built_through_injectable() {
    let app = App::new()
        .provide(Config {
            name: "field".to_owned(),
        })
        .inject_controller::<FieldController>()
        .expect("controller");

    let response = block_on(app.call(request(Method::Get, "/field")));
    assert_eq!(body_text(&response), "field");
}

#[test]
fn controller_injection_reports_missing_dependencies() {
    let error = App::new()
        .inject_controller::<UsersController>()
        .err()
        .expect("missing dependency");
    assert!(matches!(error, DiError::Missing(name) if name.contains("Config")));
}

#[test]
fn app_is_injectable_from_context() {
    let app = App::new().provide(Config {
        name: "app".to_owned(),
    });
    let injected = App::inject(&app.context()).expect("app");
    assert!(injected.state::<Config>().is_some());
}
