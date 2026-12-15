mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use silent_app::modules::{Module, ModuleCatalog, ModuleError, ModuleSpec, RepositoryBoundary};
use silent_app::{
    controller, injectable, App, DiError, Injectable, Method, Next, RequestContext, Service,
    StatusCode,
};
use support::{block_on, body_text, header, request};

type RegisterFn = Box<dyn Fn(App) -> Result<App, ModuleError> + Send + Sync>;

struct TestModule {
    name: &'static str,
    dependencies: Vec<&'static str>,
    bounded_context: Option<&'static str>,
    version: Option<&'static str>,
    description: Option<&'static str>,
    repositories: Vec<RepositoryBoundary>,
    register: RegisterFn,
}

impl TestModule {
    fn new(
        name: &'static str,
        register: impl Fn(App) -> Result<App, ModuleError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            dependencies: Vec::new(),
            bounded_context: None,
            version: None,
            description: None,
            repositories: Vec::new(),
            register: Box::new(register),
        }
    }

    fn depends_on(mut self, dependency: &'static str) -> Self {
        self.dependencies.push(dependency);
        self
    }

    fn bounded_context(mut self, context: &'static str) -> Self {
        self.bounded_context = Some(context);
        self
    }

    fn version(mut self, version: &'static str) -> Self {
        self.version = Some(version);
        self
    }

    fn description(mut self, description: &'static str) -> Self {
        self.description = Some(description);
        self
    }

    fn repository(mut self, repository: RepositoryBoundary) -> Self {
        self.repositories.push(repository);
        self
    }
}

impl Module for TestModule {
    fn name(&self) -> &str {
        self.name
    }

    fn dependencies(&self) -> &[&str] {
        &self.dependencies
    }

    fn bounded_context(&self) -> Option<&str> {
        self.bounded_context
    }

    fn version(&self) -> Option<&str> {
        self.version
    }

    fn description(&self) -> Option<&str> {
        self.description
    }

    fn repositories(&self) -> &[RepositoryBoundary] {
        &self.repositories
    }

    fn register(&self, app: App) -> Result<App, ModuleError> {
        (self.register)(app)
    }
}

struct NamedModule {
    name: String,
}

impl Module for NamedModule {
    fn name(&self) -> &str {
        &self.name
    }

    fn register(&self, app: App) -> Result<App, ModuleError> {
        Ok(app)
    }
}

fn route_module(name: &'static str, path: &'static str, body: &'static str) -> TestModule {
    TestModule::new(name, move |app| {
        Ok(app.get(
            path,
            move |_ctx: RequestContext| async move { body.to_owned() },
        ))
    })
}

fn logged_module(
    name: &'static str,
    dependencies: Vec<&'static str>,
    log: Arc<Mutex<Vec<&'static str>>>,
) -> TestModule {
    let mut module = TestModule::new(name, move |app| {
        let log = Arc::clone(&log);
        let app = app.with_middleware(move |ctx: RequestContext, next: Next| {
            let log = Arc::clone(&log);
            async move {
                if let Ok(mut entries) = log.lock() {
                    entries.push(name);
                }
                next.run(ctx).await
            }
        });
        let path = format!("/{name}");
        Ok(app.get(&path, |_ctx: RequestContext| async { "ok".to_owned() }))
    });
    for dependency in dependencies {
        module = module.depends_on(dependency);
    }
    module
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Token(String);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Greeter {
    token: Token,
}

#[injectable]
impl Greeter {
    fn new(token: Token) -> Self {
        Self { token }
    }
}

struct GreetController {
    greeter: Greeter,
}

#[controller("/module")]
impl GreetController {
    fn new(greeter: Greeter) -> Self {
        Self { greeter }
    }

    #[get("/greet")]
    async fn greet(&self) -> String {
        format!("hello {}", self.greeter.token.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MissingDependency;

#[derive(Clone)]
struct MissingConsumer {
    _dependency: MissingDependency,
}

#[injectable]
impl MissingConsumer {
    fn new(dependency: MissingDependency) -> Self {
        Self {
            _dependency: dependency,
        }
    }
}

#[test]
fn empty_catalog_resolves_and_leaves_app_usable() {
    let catalog = ModuleCatalog::new();
    assert!(catalog.is_empty());
    assert_eq!(catalog.len(), 0);
    assert!(!catalog.contains("missing"));
    assert!(catalog.specs().is_empty());
    assert_eq!(
        catalog.resolve().expect("resolve empty"),
        Vec::<String>::new()
    );

    let app = catalog
        .apply(App::new().get("/", |_ctx| async { "root".to_owned() }))
        .expect("apply empty");
    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(body_text(&response), "root");
}

#[test]
fn module_registers_route_state_middleware_and_controller_through_di() {
    let module = TestModule::new("greetings", |app| {
        let app = app.with_middleware(|ctx: RequestContext, next: Next| async move {
            let mut response = next.run(ctx).await;
            let _ = response.headers.append_str("x-module", "greetings");
            response
        });
        let app = app
            .provide(Token("catalog".to_owned()))
            .provide_injectable::<Greeter>()
            .map_err(|error| ModuleError::injection("greetings", error))?
            .inject_controller::<GreetController>()
            .map_err(|error| ModuleError::injection("greetings", error))?
            .get("/module/state", |ctx: RequestContext| async move {
                ctx.state::<Greeter>()
                    .map(|greeter| greeter.token.0.clone())
            });
        Ok(app)
    });

    let catalog = ModuleCatalog::new()
        .with_module(module)
        .expect("register module");
    let app = catalog.apply(App::new()).expect("apply catalog");

    assert!(app.state::<Token>().is_some());
    assert_eq!(
        app.state::<Greeter>()
            .map(|greeter| greeter.token.0.clone()),
        Some("catalog".to_owned())
    );

    let greet = block_on(app.call(request(Method::Get, "/module/greet")));
    assert_eq!(greet.status, StatusCode::OK);
    assert_eq!(body_text(&greet), "hello catalog");
    assert_eq!(header(&greet, "x-module").as_deref(), Some("greetings"));

    let state = block_on(app.call(request(Method::Get, "/module/state")));
    assert_eq!(state.status, StatusCode::OK);
    assert_eq!(body_text(&state), "catalog");
}

#[test]
fn modules_apply_in_dependency_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let catalog = ModuleCatalog::new()
        .with_module(logged_module("top", vec!["middle"], Arc::clone(&log)))
        .expect("top")
        .with_module(logged_module("base", Vec::new(), Arc::clone(&log)))
        .expect("base")
        .with_module(logged_module("middle", vec!["base"], Arc::clone(&log)))
        .expect("middle");

    assert_eq!(
        catalog.resolve().expect("resolve"),
        vec!["base".to_owned(), "middle".to_owned(), "top".to_owned()]
    );

    let app = catalog.apply(App::new()).expect("apply");
    let response = block_on(app.call(request(Method::Get, "/top")));
    assert_eq!(body_text(&response), "ok");
    assert_eq!(*log.lock().expect("log"), vec!["base", "middle", "top"]);
}

#[test]
fn independent_modules_have_deterministic_lexicographic_order() {
    let catalog = ModuleCatalog::new()
        .with_module(route_module("zeta", "/zeta", "zeta"))
        .expect("zeta")
        .with_module(route_module("alpha", "/alpha", "alpha"))
        .expect("alpha")
        .with_module(route_module("mid", "/mid", "mid"))
        .expect("mid");

    assert_eq!(
        catalog.resolve().expect("resolve"),
        vec!["alpha".to_owned(), "mid".to_owned(), "zeta".to_owned()]
    );
}

#[test]
fn duplicate_dependency_entries_are_deduplicated() {
    let catalog = ModuleCatalog::new()
        .with_module(
            route_module("consumer", "/consumer", "ok")
                .depends_on("base")
                .depends_on("base"),
        )
        .expect("consumer")
        .with_module(route_module("base", "/base", "base"))
        .expect("base");

    assert_eq!(
        catalog.resolve().expect("resolve"),
        vec!["base".to_owned(), "consumer".to_owned()]
    );
}

#[test]
fn duplicate_names_are_rejected() {
    let mut catalog = ModuleCatalog::new();
    catalog
        .add(route_module("orders", "/orders", "orders"))
        .expect("first");
    let error = catalog
        .add(route_module("orders", "/orders-two", "orders two"))
        .expect_err("duplicate");
    assert_eq!(error, ModuleError::DuplicateName("orders".to_owned()));
    assert_eq!(catalog.len(), 1);
}

#[test]
fn missing_dependency_is_rejected_without_registering_modules() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let module = TestModule::new("orders", move |app| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(app)
    })
    .depends_on("missing");
    let catalog = ModuleCatalog::new()
        .with_module(module)
        .expect("register module");

    let error = catalog.resolve().expect_err("missing dependency");
    assert_eq!(
        error,
        ModuleError::MissingDependency {
            module: "orders".to_owned(),
            dependency: "missing".to_owned(),
        }
    );
    let error = catalog.apply(App::new()).err().expect("apply missing");
    assert!(matches!(error, ModuleError::MissingDependency { .. }));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn cycles_and_self_dependencies_are_rejected() {
    let self_catalog =
        ModuleCatalog::new().with_module(route_module("loop", "/loop", "loop").depends_on("loop"));
    assert_eq!(
        self_catalog.expect_err("self dependency"),
        ModuleError::SelfDependency("loop".to_owned())
    );

    let mutual = ModuleCatalog::new()
        .with_module(route_module("a", "/a", "a").depends_on("b"))
        .expect("a")
        .with_module(route_module("b", "/b", "b").depends_on("a"))
        .expect("b");
    let error = mutual.resolve().expect_err("cycle");
    assert_eq!(
        error,
        ModuleError::Cycle(vec!["a".to_owned(), "b".to_owned()])
    );
    assert!(mutual.apply(App::new()).is_err());

    let triple = ModuleCatalog::new()
        .with_module(route_module("a", "/a", "a").depends_on("b"))
        .expect("a")
        .with_module(route_module("b", "/b", "b").depends_on("c"))
        .expect("b")
        .with_module(route_module("c", "/c", "c").depends_on("a"))
        .expect("c");
    let error = triple.resolve().expect_err("triple cycle");
    assert_eq!(
        error,
        ModuleError::Cycle(vec!["a".to_owned(), "b".to_owned(), "c".to_owned()])
    );
}

#[test]
fn names_are_validated_and_unicode_or_long_names_are_accepted() {
    let mut catalog = ModuleCatalog::new();
    let empty = catalog
        .add(NamedModule {
            name: String::new(),
        })
        .expect_err("empty name");
    assert_eq!(empty, ModuleError::InvalidName(String::new()));

    let blank = catalog
        .add(NamedModule {
            name: " \t\n".to_owned(),
        })
        .expect_err("blank name");
    assert_eq!(blank, ModuleError::InvalidName(" \t\n".to_owned()));

    let long = "x".repeat(1024);
    catalog
        .add(NamedModule { name: long.clone() })
        .expect("long name");
    catalog
        .add(NamedModule {
            name: "магазин-заказов-😀".to_owned(),
        })
        .expect("unicode name");
    assert!(catalog.contains(&long));
    assert!(catalog.contains("магазин-заказов-😀"));
    assert_eq!(
        catalog.resolve().expect("resolve"),
        vec![long, "магазин-заказов-😀".to_owned()]
    );
}

#[test]
fn specs_expose_module_metadata_and_repository_boundaries() {
    let repository = RepositoryBoundary::new("orders")
        .with_entity("domain::Order")
        .with_key("id")
        .with_keys(["customer", "status"])
        .with_cacheable(true);
    let module = route_module("orders", "/orders", "ok")
        .bounded_context("orders")
        .version("1.2.0")
        .description("order management")
        .repository(repository.clone());

    let catalog = ModuleCatalog::new()
        .with_module(module)
        .expect("register module");
    let spec = catalog.spec("orders").expect("spec");
    assert_eq!(spec.name(), "orders");
    assert!(spec.dependencies().is_empty());
    assert_eq!(spec.bounded_context(), Some("orders"));
    assert_eq!(spec.version(), Some("1.2.0"));
    assert_eq!(spec.description(), Some("order management"));
    assert_eq!(spec.repositories(), std::slice::from_ref(&repository));
    assert_eq!(catalog.specs(), vec![spec.clone()]);

    assert_eq!(repository.name(), "orders");
    assert_eq!(repository.entity(), Some("domain::Order"));
    assert_eq!(repository.keys(), &["id", "customer", "status"]);
    assert!(repository.is_cacheable());

    let builder_spec = ModuleSpec::new("billing")
        .depends_on("orders")
        .with_bounded_context("billing")
        .with_version("0.1.0")
        .with_description("invoices")
        .with_repository(RepositoryBoundary::new("invoices").with_key("id"));
    assert_eq!(builder_spec.name(), "billing");
    assert_eq!(builder_spec.dependencies(), &["orders".to_owned()]);
    assert_eq!(builder_spec.repositories().len(), 1);
}

#[test]
fn injection_failure_is_reported_as_typed_module_error() {
    let module = TestModule::new("broken", |app| {
        app.provide_injectable::<MissingConsumer>()
            .map_err(|error| ModuleError::injection("broken", error))
    });
    let catalog = ModuleCatalog::new()
        .with_module(module)
        .expect("register module");
    let error = catalog.apply(App::new()).err().expect("injection error");
    match &error {
        ModuleError::Injection { module, error } => {
            assert_eq!(module, "broken");
            assert!(matches!(error, DiError::Missing(name) if name.contains("MissingDependency")));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(error.to_string().contains("broken"));
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn catalog_is_reusable_cloneable_and_send_sync() {
    fn assert_traits<T: Send + Sync + Clone>() {}
    assert_traits::<ModuleCatalog>();
    fn assert_module<T: Module>() {}
    assert_module::<TestModule>();
    assert_module::<NamedModule>();

    let mut catalog = ModuleCatalog::new()
        .with_module(route_module("alpha", "/alpha", "alpha"))
        .expect("alpha");
    let snapshot = catalog.clone();

    let app_before = catalog.apply(App::new()).expect("first apply");
    catalog
        .add(route_module("beta", "/beta", "beta"))
        .expect("beta");

    let beta_missing = block_on(app_before.call(request(Method::Get, "/beta")));
    assert_eq!(beta_missing.status, StatusCode::NOT_FOUND);

    let app_snapshot = snapshot.apply(App::new()).expect("snapshot apply");
    assert_eq!(
        block_on(app_snapshot.call(request(Method::Get, "/alpha"))).status,
        StatusCode::OK
    );
    assert_eq!(
        block_on(app_snapshot.call(request(Method::Get, "/beta"))).status,
        StatusCode::NOT_FOUND
    );

    let app_after = catalog.apply(App::new()).expect("second apply");
    assert_eq!(
        block_on(app_after.call(request(Method::Get, "/alpha"))).status,
        StatusCode::OK
    );
    assert_eq!(
        block_on(app_after.call(request(Method::Get, "/beta"))).status,
        StatusCode::OK
    );
}

#[test]
fn applying_the_same_catalog_twice_runs_registration_again() {
    let registrations = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&registrations);
    let catalog = ModuleCatalog::new()
        .with_module(TestModule::new("counter", move |app| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(app.get("/counter", |_ctx| async { "ok".to_owned() }))
        }))
        .expect("counter");

    let app = catalog.apply(App::new()).expect("first apply");
    let app = catalog.apply(app).expect("second apply");
    assert_eq!(registrations.load(Ordering::SeqCst), 2);
    let response = block_on(app.call(request(Method::Get, "/counter")));
    assert_eq!(body_text(&response), "ok");
}

#[test]
fn injectable_state_is_visible_to_controller_registered_by_module() {
    let module = TestModule::new("greetings", |app| {
        let app = app
            .provide(Token("direct".to_owned()))
            .provide_injectable::<Greeter>()
            .map_err(|error| ModuleError::injection("greetings", error))?
            .inject_controller::<GreetController>()
            .map_err(|error| ModuleError::injection("greetings", error))?;
        Ok(app)
    });
    let app = ModuleCatalog::new()
        .with_module(module)
        .expect("module")
        .apply(App::new())
        .expect("apply");
    let response = block_on(app.call(request(Method::Get, "/module/greet")));
    assert_eq!(body_text(&response), "hello direct");
    let injected = Greeter::inject(&app.context()).expect("greeter");
    assert_eq!(injected.token, Token("direct".to_owned()));
}
