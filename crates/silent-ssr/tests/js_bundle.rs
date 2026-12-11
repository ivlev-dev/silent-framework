#![cfg(feature = "js-engine")]

use std::time::Duration;

use serde::Serialize;
use silent_ssr::{JsBundle, JsError, JsLimits, StatePolicy};

const SIMPLE_SOURCE: &str = r#"
function render(props) {
    return "<h1>" + props.title + "</h1>";
}
"#;

const COUNTER_SOURCE: &str = r#"
let rendered = 0;
function render(props) {
    rendered += 1;
    return props.title + ":" + rendered;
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

const MODULE_ENTRY: &str = r#"
import { decorate } from "./util.js";
let rendered = 0;
export function render(props) {
    rendered += 1;
    return decorate("<h1>" + props.title + "</h1>") + ":" + rendered;
}
"#;

const MODULE_UTIL: &str = r#"
export function decorate(value) {
    return "[" + value + "]";
}
"#;

#[derive(Serialize)]
struct TitleProps {
    title: String,
}

fn timeout_limits() -> JsLimits {
    JsLimits::default().with_timeout(Some(Duration::from_millis(25)))
}

#[test]
fn precompiles_and_renders_repeatedly() {
    let mut bundle = JsBundle::from_source("app.js", SIMPLE_SOURCE).expect("bundle");
    bundle.precompile().expect("precompile");

    for _ in 0..3 {
        let html = bundle
            .render("render", r#"{"title":"Hello"}"#)
            .expect("render");
        assert_eq!(html, "<h1>Hello</h1>");
    }
}

#[test]
fn stateless_policy_resets_module_state() {
    let mut bundle = JsBundle::from_source("app.js", COUNTER_SOURCE).expect("bundle");
    bundle.precompile().expect("precompile");

    for _ in 0..3 {
        let html = bundle
            .render("render", r#"{"title":"hit"}"#)
            .expect("render");
        assert_eq!(html, "hit:1");
    }
}

#[test]
fn stateful_policy_keeps_module_state() {
    let mut bundle = JsBundle::from_source("app.js", COUNTER_SOURCE)
        .expect("bundle")
        .with_policy(StatePolicy::Stateful);
    bundle.precompile().expect("precompile");

    let first = bundle
        .render("render", r#"{"title":"hit"}"#)
        .expect("first");
    let second = bundle
        .render("render", r#"{"title":"hit"}"#)
        .expect("second");

    assert_eq!(first, "hit:1");
    assert_eq!(second, "hit:2");
}

#[test]
fn renders_typed_props() {
    let mut bundle = JsBundle::from_source("app.js", SIMPLE_SOURCE).expect("bundle");

    let html = bundle
        .render_typed(
            "render",
            &TitleProps {
                title: "Typed".to_owned(),
            },
        )
        .expect("render");

    assert_eq!(html, "<h1>Typed</h1>");
}

#[test]
fn reports_missing_function() {
    let mut bundle = JsBundle::from_source("app.js", SIMPLE_SOURCE).expect("bundle");

    let error = bundle.render("other", "{}").unwrap_err();

    assert_eq!(
        error,
        JsError::FunctionNotFound {
            name: "other".to_owned()
        }
    );
}

#[test]
fn reports_thrown_error() {
    let mut bundle = JsBundle::from_source(
        "app.js",
        r#"function render() { throw new Error("boom"); }"#,
    )
    .expect("bundle");

    let error = bundle.render("render", "{}").unwrap_err();

    match error {
        JsError::Exception { message } => assert!(message.contains("boom"), "{message}"),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn reports_type_mismatch() {
    let mut bundle = JsBundle::from_source(
        "app.js",
        r#"function render() { return { html: "<h1>x</h1>" }; }"#,
    )
    .expect("bundle");

    let error = bundle.render("render", "{}").unwrap_err();

    assert!(matches!(error, JsError::TypeMismatch { .. }), "{error:?}");
}

#[test]
fn reports_invalid_props() {
    let mut bundle = JsBundle::from_source("app.js", SIMPLE_SOURCE).expect("bundle");

    let error = bundle.render("render", "{not json}").unwrap_err();

    assert!(matches!(error, JsError::InvalidProps { .. }), "{error:?}");
}

#[test]
fn enforces_source_limit() {
    let limits = JsLimits::default().with_max_source_bytes(8);

    let error = JsBundle::from_source_with_limits("app.js", SIMPLE_SOURCE, limits).unwrap_err();

    assert!(
        matches!(error, JsError::SourceLimitExceeded { limit: 8, .. }),
        "{error:?}"
    );
}

#[test]
fn enforces_props_limit() {
    let limits = JsLimits::default().with_max_props_bytes(4);
    let mut bundle =
        JsBundle::from_source_with_limits("app.js", SIMPLE_SOURCE, limits).expect("bundle");

    let error = bundle.render("render", r#"{"title":"Hello"}"#).unwrap_err();

    assert!(
        matches!(error, JsError::PropsLimitExceeded { limit: 4, .. }),
        "{error:?}"
    );
}

#[test]
fn enforces_output_limit() {
    let limits = JsLimits::default().with_max_output_bytes(8);
    let mut bundle =
        JsBundle::from_source_with_limits("app.js", SIMPLE_SOURCE, limits).expect("bundle");

    let error = bundle.render("render", r#"{"title":"Hello"}"#).unwrap_err();

    assert!(
        matches!(error, JsError::OutputLimitExceeded { limit: 8, .. }),
        "{error:?}"
    );
}

#[test]
fn enforces_memory_limit_and_recovers() {
    let limits = JsLimits::default().with_memory_bytes(2 * 1024 * 1024);
    let source = r#"
        function exhaust() {
            let chunk = "x".repeat(64 * 1024);
            let parts = [];
            while (true) {
                parts.push(chunk);
            }
        }
        function render(props) {
            return props.title;
        }
    "#;
    let mut bundle = JsBundle::from_source_with_limits("app.js", source, limits).expect("bundle");

    let error = bundle.render("exhaust", "{}").unwrap_err();
    assert!(matches!(error, JsError::MemoryLimit { .. }), "{error:?}");
    assert!(bundle.is_poisoned());

    let html = bundle
        .render("render", r#"{"title":"Recovered"}"#)
        .expect("render after memory limit");

    assert_eq!(html, "Recovered");
}

#[test]
fn times_out_and_recovers() {
    let mut bundle = JsBundle::from_source_with_limits("app.js", HANGING_SOURCE, timeout_limits())
        .expect("bundle");
    bundle.precompile().expect("precompile");

    let error = bundle.render("hang", "{}").unwrap_err();
    assert_eq!(error, JsError::Timeout { millis: 25 });
    assert!(bundle.is_poisoned());

    let html = bundle
        .render("render", r#"{"title":"Recovered"}"#)
        .expect("render after timeout");

    assert_eq!(html, "Recovered");
    assert!(!bundle.is_poisoned());
}

#[test]
fn stateful_times_out_and_recovers() {
    let mut bundle = JsBundle::from_source_with_limits("app.js", HANGING_SOURCE, timeout_limits())
        .expect("bundle")
        .with_policy(StatePolicy::Stateful);
    bundle.precompile().expect("precompile");

    assert!(matches!(
        bundle.render("hang", "{}"),
        Err(JsError::Timeout { .. })
    ));
    assert!(bundle.is_poisoned());

    let html = bundle
        .render("render", r#"{"title":"Recovered"}"#)
        .expect("render after timeout");

    assert_eq!(html, "Recovered");
}

#[test]
fn writes_output_to_writer() {
    let mut bundle = JsBundle::from_source("app.js", SIMPLE_SOURCE).expect("bundle");
    let mut output = String::new();

    bundle
        .render_to_writer("render", r#"{"title":"Writer"}"#, &mut output)
        .expect("render");

    assert_eq!(output, "<h1>Writer</h1>");
}

struct FailingWriter;

impl std::fmt::Write for FailingWriter {
    fn write_str(&mut self, _segment: &str) -> std::fmt::Result {
        Err(std::fmt::Error)
    }
}

#[test]
fn reports_writer_failure() {
    let mut bundle = JsBundle::from_source("app.js", SIMPLE_SOURCE).expect("bundle");

    let error = bundle
        .render_to_writer("render", r#"{"title":"Writer"}"#, &mut FailingWriter)
        .unwrap_err();

    assert_eq!(error, JsError::Writer);
}

#[test]
fn streams_output_in_chunks() {
    let source = r#"function render() { return "x".repeat(20000); }"#;
    let mut bundle = JsBundle::from_source("app.js", source).expect("bundle");
    let mut collected = String::new();
    let mut chunks = 0;
    let mut last_seen = false;

    bundle
        .render_to_chunks("render", "{}", |chunk| {
            assert!(!last_seen);
            chunks += 1;
            last_seen = chunk.is_last();
            collected.push_str(chunk.html());
            Ok(())
        })
        .expect("render");

    assert_eq!(collected.len(), 20000);
    assert_eq!(collected, "x".repeat(20000));
    assert!(chunks > 1);
    assert!(last_seen);
}

#[test]
fn renders_module_with_allowlisted_import() {
    let mut bundle = JsBundle::from_module("entry.js", MODULE_ENTRY)
        .expect("bundle")
        .with_module("./util.js", MODULE_UTIL)
        .expect("module");

    bundle.precompile().expect("precompile");
    assert!(
        bundle
            .precompiled_bytecode()
            .iter()
            .any(|(name, bytes)| name == "util.js" && !bytes.is_empty()),
        "dependency bytecode missing"
    );

    for _ in 0..3 {
        let html = bundle
            .render("render", r#"{"title":"Module"}"#)
            .expect("render");
        assert_eq!(html, "[<h1>Module</h1>]:1");
    }
}

#[test]
fn renders_module_statefully() {
    let mut bundle = JsBundle::from_module("entry.js", MODULE_ENTRY)
        .expect("bundle")
        .with_module("./util.js", MODULE_UTIL)
        .expect("module")
        .with_policy(StatePolicy::Stateful);

    bundle.precompile().expect("precompile");

    assert_eq!(
        bundle.render("render", r#"{"title":"M"}"#).expect("first"),
        "[<h1>M</h1>]:1"
    );
    assert_eq!(
        bundle.render("render", r#"{"title":"M"}"#).expect("second"),
        "[<h1>M</h1>]:2"
    );
}

#[test]
fn rejects_import_outside_allowlist() {
    let source = r#"
        import { secret } from "./secret.js";
        export function render() { return secret; }
    "#;
    let mut bundle = JsBundle::from_module("entry.js", source).expect("bundle");

    let error = bundle.render("render", "{}").unwrap_err();

    assert!(matches!(error, JsError::Script { .. }), "{error:?}");
}

#[test]
fn rejects_absolute_module_names() {
    let error = JsBundle::from_module(
        "https://evil.example/app.js",
        "export function render(){return '';}",
    )
    .unwrap_err();

    assert!(matches!(error, JsError::InvalidBundle { .. }), "{error:?}");
}

#[test]
fn rejects_module_escaping_bundle_root() {
    let error =
        JsBundle::from_module("../escape.js", "export function render(){return '';}").unwrap_err();

    assert!(matches!(error, JsError::InvalidBundle { .. }), "{error:?}");
}

#[test]
fn reports_missing_module_for_module_bundle() {
    let mut bundle =
        JsBundle::from_module("entry.js", "export function render(){return '';}").expect("bundle");
    bundle.precompile().expect("precompile");
    bundle.precompile().expect("second precompile");

    assert_eq!(
        bundle
            .render("render", "{}")
            .expect("render after recompile"),
        ""
    );
}
