#![cfg(feature = "js-engine")]

use std::time::Duration;

use silent_ssr::{JsBundle, JsBundlePool, JsBundlePoolConfig, JsError, JsLimits};

const SIMPLE_SOURCE: &str = r#"
function render(props) {
    return "<h1>" + props.title + "</h1>";
}
"#;

const HANGING_SOURCE: &str = r#"
function hang() {
    while (true) {}
}
function render(props) {
    return props.title;
}
"#;

fn timeout_limits() -> JsLimits {
    JsLimits::default().with_timeout(Some(Duration::from_millis(25)))
}

#[test]
fn renders_on_isolates_and_reports_exhaustion() {
    let pool = JsBundlePool::from_source("app.js", SIMPLE_SOURCE, JsBundlePoolConfig::new(2))
        .expect("pool");

    let first = pool
        .render("render", r#"{"title":"One"}"#)
        .expect("first render");
    assert_eq!(first, "<h1>One</h1>");
    assert_eq!(pool.available(), 2);

    let mut lease_a = pool.acquire().expect("lease a");
    let mut lease_b = pool.acquire().expect("lease b");
    assert_eq!(pool.leased(), 2);
    assert_eq!(pool.available(), 0);

    let error = pool.acquire().unwrap_err();
    assert_eq!(error, JsError::PoolExhausted { capacity: 2 });

    assert_eq!(
        lease_a
            .render("render", r#"{"title":"A"}"#)
            .expect("lease a render"),
        "<h1>A</h1>"
    );
    assert_eq!(
        lease_b
            .render("render", r#"{"title":"B"}"#)
            .expect("lease b render"),
        "<h1>B</h1>"
    );

    drop(lease_a);
    assert_eq!(pool.available(), 1);
    assert_eq!(
        pool.render("render", r#"{"title":"C"}"#)
            .expect("render after release"),
        "<h1>C</h1>"
    );
}

#[test]
fn with_isolate_runs_job() {
    let pool = JsBundlePool::from_source("app.js", SIMPLE_SOURCE, JsBundlePoolConfig::new(1))
        .expect("pool");

    let html = pool
        .with_isolate(|bundle| bundle.render("render", r#"{"title":"Job"}"#))
        .expect("job");

    assert_eq!(html, "<h1>Job</h1>");
    assert_eq!(pool.available(), 1);
}

#[test]
fn discards_poisoned_isolate_after_timeout() {
    let bundle = JsBundle::from_source_with_limits("app.js", HANGING_SOURCE, timeout_limits())
        .expect("bundle");
    let pool = JsBundlePool::from_bundle(&bundle, JsBundlePoolConfig::new(1)).expect("pool");

    let mut lease = pool.acquire().expect("lease");
    let error = lease.render("hang", "{}").unwrap_err();
    assert_eq!(error, JsError::Timeout { millis: 25 });
    drop(lease);

    assert_eq!(pool.poisoned_isolates(), 1);
    assert_eq!(pool.discarded_isolates(), 1);

    let html = pool
        .render("render", r#"{"title":"Recovered"}"#)
        .expect("render on rebuilt isolate");

    assert_eq!(html, "Recovered");
    assert_eq!(pool.poisoned_isolates(), 0);
    assert_eq!(pool.available(), 1);
}

#[test]
fn queues_bounded_jobs() {
    let pool = JsBundlePool::from_source(
        "app.js",
        SIMPLE_SOURCE,
        JsBundlePoolConfig::new(1).with_max_queue(1),
    )
    .expect("pool");

    let lease = pool.acquire().expect("lease");

    pool.submit(|bundle| bundle.render("render", r#"{"title":"Queued"}"#))
        .expect("first submit");

    let error = pool
        .submit(|bundle| bundle.render("render", "{}"))
        .unwrap_err();
    assert_eq!(error, JsError::PoolExhausted { capacity: 1 });

    drop(lease);
    let results = pool.drain();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].as_ref().expect("job output"), "<h1>Queued</h1>");
    assert_eq!(pool.queued(), 0);
}

#[test]
fn rejects_zero_capacity() {
    let bundle = JsBundle::from_source("app.js", SIMPLE_SOURCE).expect("bundle");

    let error = JsBundlePool::from_bundle(&bundle, JsBundlePoolConfig::new(0)).unwrap_err();

    assert!(matches!(error, JsError::InvalidPool { .. }), "{error:?}");
}

#[test]
fn pool_keeps_isolates_independent() {
    let mut bundle = JsBundle::from_source(
        "app.js",
        r#"
        let rendered = 0;
        function render() {
            rendered += 1;
            return String(rendered);
        }
        "#,
    )
    .expect("bundle");
    bundle.precompile().expect("precompile");
    let pool = JsBundlePool::from_bundle(&bundle, JsBundlePoolConfig::new(2)).expect("pool");

    let first = pool.render("render", "{}").expect("first");
    let second = pool.render("render", "{}").expect("second");
    let third = pool.render("render", "{}").expect("third");

    assert_eq!(first, "1");
    assert_eq!(second, "1");
    assert_eq!(third, "1");
}
