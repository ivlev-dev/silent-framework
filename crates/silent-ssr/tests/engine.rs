#![cfg(feature = "tsx")]

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::Serialize;
use silent_ssr::{JsLimits, SsrEngine, SsrErrorKind, TsxProject};

const PAGE: &str = r#"
import { For } from "@ivlev-dev/silent-core";

export function render(props: { title: string; items: string[] }) {
    return (
        <main data-count={props.items.length}>
            <h1>{props.title}</h1>
            <ul><For each={props.items}>{(item: string) => <li>{item}</li>}</For></ul>
        </main>
    );
}
"#;

const HANGING: &str = r#"
export function render(props: { title: string }) {
    while (true) {}
}
"#;

const NOISY: &str = r#"
export function render(props: { title: string }) {
    let text = "";
    for (let index = 0; index < 5000; index += 1) {
        text += "abcdefghij";
    }
    return <pre>{text}</pre>;
}
"#;

#[derive(Serialize)]
struct PageProps {
    title: String,
    items: Vec<String>,
}

fn project() -> TsxProject {
    TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", PAGE)
}

fn engine() -> SsrEngine {
    SsrEngine::new(Arc::new(project()))
}

fn props_json(title: &str, items: usize) -> String {
    let items: Vec<String> = (0..items).map(|index| format!("item-{index}")).collect();
    serde_json::to_string(&PageProps {
        title: title.to_owned(),
        items,
    })
    .expect("props")
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn engine_is_send_and_sync() {
    assert_send_sync::<SsrEngine>();
    assert_send_sync::<silent_ssr::RenderedPage>();
}

#[test]
fn renders_page_with_markers_and_state() {
    let engine = engine();
    let page = engine
        .render(
            "render",
            &props_json("Hello", 2),
            r#"{"route":"/","count":2}"#,
        )
        .expect("render");

    assert!(page.html().contains("<h1>Hello"), "{}", page.html());
    assert!(page.html().contains("item-0"), "{}", page.html());
    assert!(page.html().contains("item-1"), "{}", page.html());
    assert!(page.html().contains("data-silent-"), "{}", page.html());
    let script = page.hydration_script();
    assert!(
        script.starts_with("<script>globalThis.__SILENT_STATE__="),
        "{script}"
    );
    assert!(script.contains("\"route\":\"/\""), "{script}");
    assert!(script.contains("\"count\":2"), "{script}");
    assert!(script.ends_with(";</script>"), "{script}");
}

#[test]
fn reuses_isolate_between_renders_on_one_thread() {
    let engine = engine();
    assert!(!engine.is_warm());
    let first = engine
        .render("render", &props_json("One", 1), "{}")
        .expect("first");
    assert!(engine.is_warm());
    for index in 0..5 {
        let page = engine
            .render("render", &props_json("Again", index), "{}")
            .expect("repeat");
        assert!(page.html().contains("<h1>Again"));
    }
    assert!(first.html().contains("<h1>One"));
    assert!(engine.is_warm());
}

#[test]
fn renders_typed_props() {
    let engine = engine();
    let page = engine
        .render_typed(
            "render",
            &PageProps {
                title: "Typed".to_owned(),
                items: vec!["a".to_owned(), "b".to_owned()],
            },
            r#"{"typed":true}"#,
        )
        .expect("typed");
    assert!(page.html().contains("<h1>Typed"));
    assert!(page.hydration_script().contains(r#"{"typed":true}"#));
}

#[test]
fn prewarm_compiles_in_current_thread() {
    let engine = engine();
    assert!(!engine.is_warm());
    engine.prewarm().expect("prewarm");
    assert!(engine.is_warm());
    let page = engine
        .render("render", &props_json("Warm", 1), "{}")
        .expect("render");
    assert!(page.html().contains("<h1>Warm"));
}

#[test]
fn prewarm_reports_compile_errors() {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file(
            "src/page.tsx",
            r#"import { missing } from "./nope"; export function render() { return <div>{missing}</div>; }"#,
        );
    let engine = SsrEngine::new(Arc::new(project));
    let error = engine.prewarm().expect_err("compile must fail");
    assert_eq!(error.kind(), SsrErrorKind::Engine);
    assert_eq!(error.status_code(), 500);
    assert!(!engine.is_warm());
}

#[test]
fn maps_invalid_props_to_bad_request() {
    let engine = engine();
    let error = engine
        .render("render", "not-json", "{}")
        .expect_err("invalid props");
    assert_eq!(error.kind(), SsrErrorKind::BadRequest);
    assert_eq!(error.status_code(), 400);

    let small = engine_limits(JsLimits::default().with_max_props_bytes(4));
    let error = small
        .render("render", &props_json("Too large", 0), "{}")
        .expect_err("props limit");
    assert_eq!(error.kind(), SsrErrorKind::BadRequest);
    assert_eq!(error.status_code(), 400);
}

#[test]
fn maps_invalid_state_to_bad_request() {
    let engine = engine();
    let error = engine
        .render("render", &props_json("State", 1), "not-json")
        .expect_err("invalid state");
    assert_eq!(error.kind(), SsrErrorKind::BadRequest);
    assert_eq!(error.status_code(), 400);
}

#[test]
fn maps_timeout_to_gateway_timeout() {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", HANGING);
    let engine = SsrEngine::new(Arc::new(project))
        .with_limits(JsLimits::default().with_timeout(Some(Duration::from_millis(50))));
    let error = engine
        .render("render", r#"{"title":"hang"}"#, "{}")
        .expect_err("timeout");
    assert_eq!(error.kind(), SsrErrorKind::Timeout);
    assert_eq!(error.status_code(), 504);
    assert!(!error.message().contains("\n    at "));
}

#[test]
fn maps_output_limit_to_unavailable() {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", NOISY);
    let engine = SsrEngine::new(Arc::new(project))
        .with_limits(JsLimits::default().with_max_output_bytes(1024));
    let error = engine
        .render("render", r#"{"title":"noisy"}"#, "{}")
        .expect_err("output limit");
    assert_eq!(error.kind(), SsrErrorKind::Unavailable);
    assert_eq!(error.status_code(), 503);
}

#[test]
fn maps_source_limit_to_unavailable() {
    let engine = engine_limits(JsLimits::default().with_max_source_bytes(64));
    engine.prewarm().expect_err("source limit");
}

#[test]
fn maps_missing_function_to_engine_error() {
    let engine = engine();
    let error = engine
        .render("missing", "{}", "{}")
        .expect_err("missing function");
    assert_eq!(error.kind(), SsrErrorKind::Engine);
    assert_eq!(error.status_code(), 500);
}

#[test]
fn streams_chunks_with_hydration_script_last() {
    let engine = engine();
    let props = props_json("Chunks", 600);
    let page = engine.render("render", &props, "{}").expect("render");

    let mut collected = String::new();
    let mut chunks = 0usize;
    let mut last_flags = Vec::new();
    engine
        .render_to_chunks("render", &props, "{}", |chunk| {
            collected.push_str(chunk.html());
            chunks += 1;
            last_flags.push(chunk.is_last());
            Ok(())
        })
        .expect("chunks");

    assert!(chunks > 1, "expected several chunks, got {chunks}");
    assert!(last_flags.last().copied().unwrap_or(false));
    assert!(last_flags[..last_flags.len() - 1].iter().all(|last| !last));
    assert_eq!(
        collected,
        format!("{}{}", page.html(), page.hydration_script())
    );
}

#[test]
fn writes_page_to_writer() {
    let engine = engine();
    let props = props_json("Writer", 2);
    let page = engine.render("render", &props, "{}").expect("render");
    let mut written = String::new();
    engine
        .render_to_writer("render", &props, "{}", &mut written)
        .expect("writer");
    assert_eq!(
        written,
        format!("{}{}", page.html(), page.hydration_script())
    );
}

#[test]
fn renders_in_four_threads_with_independent_isolates() {
    let engine = Arc::new(engine());
    let mut handles = Vec::new();
    for index in 0..4 {
        let engine = Arc::clone(&engine);
        handles.push(thread::spawn(move || {
            assert!(!engine.is_warm());
            for attempt in 0..3 {
                let title = format!("thread-{index}-{attempt}");
                let page = engine
                    .render("render", &props_json(&title, 3), r#"{"thread":true}"#)
                    .expect("thread render");
                assert!(page.html().contains(&title), "{}", page.html());
                assert!(page.html().contains("data-silent-"));
            }
            assert!(engine.is_warm());
        }));
    }
    for handle in handles {
        handle.join().expect("join");
    }
}

#[test]
fn cloned_engine_shares_project_and_cache_key() {
    let engine = engine();
    let clone = engine.clone();
    assert_eq!(engine.id(), clone.id());
    engine.prewarm().expect("prewarm");
    assert!(clone.is_warm());
    let page = clone.render("render", &props_json("Clone", 1), "{}");
    assert!(page.is_ok());
}

fn engine_limits(limits: JsLimits) -> SsrEngine {
    SsrEngine::new(Arc::new(project())).with_limits(limits)
}
