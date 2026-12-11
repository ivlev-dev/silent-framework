#![cfg(feature = "js-engine")]

use std::time::Duration;

use silent_ssr::{JsError, JsLimits, JsRenderer};

const SIMPLE_SOURCE: &str = r#"
function render(props) {
    return "<h1>" + props.title + "</h1>";
}
"#;

const ESCAPING_SOURCE: &str = r#"
function render(props) {
    return "<div>" + props.html + "</div>";
}
"#;

#[test]
fn renders_simple_function() {
    let mut renderer = JsRenderer::new().expect("renderer");

    let html = renderer
        .render(SIMPLE_SOURCE, "render", r#"{"title":"Hello"}"#)
        .expect("render");

    assert_eq!(html, "<h1>Hello</h1>");
}

#[test]
fn returns_string_without_escaping() {
    let mut renderer = JsRenderer::new().expect("renderer");
    let html = renderer
        .render(
            ESCAPING_SOURCE,
            "render",
            r#"{"html":"<script>alert(1)</script>"}"#,
        )
        .expect("render");

    assert_eq!(html, "<div><script>alert(1)</script></div>");
}

#[test]
fn reports_thrown_error() {
    let mut renderer = JsRenderer::new().expect("renderer");
    let source = r#"function render() { throw new Error("boom"); }"#;

    let error = renderer.render(source, "render", "{}").unwrap_err();

    match error {
        JsError::Exception { message } => assert!(message.contains("boom"), "{message}"),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn reports_thrown_non_error_value() {
    let mut renderer = JsRenderer::new().expect("renderer");
    let source = r#"function render() { throw 42; }"#;

    let error = renderer.render(source, "render", "{}").unwrap_err();

    assert!(matches!(error, JsError::Exception { .. }), "{error:?}");
}

#[test]
fn reports_syntax_error() {
    let mut renderer = JsRenderer::new().expect("renderer");

    let error = renderer
        .render("function render( {", "render", "{}")
        .unwrap_err();

    assert!(matches!(error, JsError::Script { .. }), "{error:?}");
}

#[test]
fn reports_missing_function() {
    let mut renderer = JsRenderer::new().expect("renderer");

    let error = renderer
        .render("function other() { return ''; }", "render", "{}")
        .unwrap_err();

    assert_eq!(
        error,
        JsError::FunctionNotFound {
            name: "render".to_owned()
        }
    );
}

#[test]
fn reports_invalid_props() {
    let mut renderer = JsRenderer::new().expect("renderer");

    let error = renderer
        .render(SIMPLE_SOURCE, "render", "{not json}")
        .unwrap_err();

    assert!(matches!(error, JsError::InvalidProps { .. }), "{error:?}");
}

#[test]
fn reports_type_mismatch() {
    let mut renderer = JsRenderer::new().expect("renderer");
    let source = r#"function render() { return { html: "<h1>x</h1>" }; }"#;

    let error = renderer.render(source, "render", "{}").unwrap_err();

    assert!(matches!(error, JsError::TypeMismatch { .. }), "{error:?}");
}

#[test]
fn reports_script_runtime_error() {
    let mut renderer = JsRenderer::new().expect("renderer");
    let source = r#"throw new Error("init failed"); function render() { return ""; }"#;

    let error = renderer.render(source, "render", "{}").unwrap_err();

    match error {
        JsError::Script { message } => assert!(message.contains("init failed"), "{message}"),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn enforces_timeout() {
    let limits = JsLimits::default()
        .with_timeout(Some(Duration::from_millis(25)))
        .with_memory_bytes(16 * 1024 * 1024);
    let mut renderer = JsRenderer::with_limits(limits).expect("renderer");
    let source = r#"function render() { while (true) {} }"#;

    let error = renderer.render(source, "render", "{}").unwrap_err();

    assert_eq!(error, JsError::Timeout { millis: 25 });
}

#[test]
fn renders_after_timeout_in_one_renderer() {
    let limits = JsLimits::default().with_timeout(Some(Duration::from_millis(25)));
    let mut renderer = JsRenderer::with_limits(limits).expect("renderer");
    let source = r#"function render() { while (true) {} }"#;

    assert!(matches!(
        renderer.render(source, "render", "{}"),
        Err(JsError::Timeout { .. })
    ));

    let html = renderer
        .render(SIMPLE_SOURCE, "render", r#"{"title":"Recovered"}"#)
        .expect("render after timeout");

    assert_eq!(html, "<h1>Recovered</h1>");
}

#[test]
fn enforces_memory_limit() {
    let limits = JsLimits::default().with_memory_bytes(2 * 1024 * 1024);
    let mut renderer = JsRenderer::with_limits(limits).expect("renderer");
    let source = r#"
        function render() {
            let chunk = "x".repeat(64 * 1024);
            let parts = [];
            while (true) {
                parts.push(chunk);
            }
        }
    "#;

    let error = renderer.render(source, "render", "{}").unwrap_err();

    assert!(matches!(error, JsError::MemoryLimit { .. }), "{error:?}");
}

#[test]
fn enforces_output_limit() {
    let limits = JsLimits::default().with_max_output_bytes(8);
    let mut renderer = JsRenderer::with_limits(limits).expect("renderer");

    let error = renderer
        .render(SIMPLE_SOURCE, "render", r#"{"title":"Hello"}"#)
        .unwrap_err();

    assert!(
        matches!(error, JsError::OutputLimitExceeded { limit: 8, .. }),
        "{error:?}"
    );
}

#[test]
fn enforces_source_limit() {
    let limits = JsLimits::default().with_max_source_bytes(8);
    let mut renderer = JsRenderer::with_limits(limits).expect("renderer");

    let error = renderer.render(SIMPLE_SOURCE, "render", "{}").unwrap_err();

    assert!(
        matches!(error, JsError::SourceLimitExceeded { limit: 8, .. }),
        "{error:?}"
    );
}

#[test]
fn provides_console_shim() {
    let mut renderer = JsRenderer::new().expect("renderer");
    let source = r#"
        function render() {
            console.log("debug");
            console.error("still works");
            return "ok";
        }
    "#;

    let html = renderer.render(source, "render", "{}").expect("render");

    assert_eq!(html, "ok");
}

#[test]
fn renders_repeatedly_in_one_renderer() {
    let mut renderer = JsRenderer::new().expect("renderer");

    let first = renderer
        .render(SIMPLE_SOURCE, "render", r#"{"title":"One"}"#)
        .expect("first render");
    let second = renderer
        .render(SIMPLE_SOURCE, "render", r#"{"title":"Two"}"#)
        .expect("second render");

    assert_eq!(first, "<h1>One</h1>");
    assert_eq!(second, "<h1>Two</h1>");
}

#[test]
fn renders_after_error_in_one_renderer() {
    let mut renderer = JsRenderer::new().expect("renderer");
    let broken = r#"function render() { throw new Error("boom"); }"#;

    assert!(renderer.render(broken, "render", "{}").is_err());

    let html = renderer
        .render(SIMPLE_SOURCE, "render", r#"{"title":"Recovered"}"#)
        .expect("render after error");

    assert_eq!(html, "<h1>Recovered</h1>");
}
