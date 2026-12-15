#![cfg(feature = "tsx")]

use std::sync::Arc;
use std::thread;

use silent_app::{App, AppError, Method, RequestContext, Service, SsrOptions, StatusCode};
use silent_ssr::{HydrationManifest, SsrEngine, TsxProject};
use support::{block_on, body_text, header, request};

mod support;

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

fn engine() -> SsrEngine {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", PAGE);
    SsrEngine::new(Arc::new(project))
}

fn page_props(title: &str, items: &[&str]) -> String {
    serde_json::json!({ "title": title, "items": items }).to_string()
}

fn page_app(engine: SsrEngine) -> App {
    App::new()
        .with_ssr(engine.clone())
        .ssr("/", engine, |ctx: &RequestContext| {
            let name = ctx.query_map().get("name").map_or("world", String::as_str);
            let items = ["one", "two", "three"];
            Ok((
                page_props(&format!("Hello {name}"), &items),
                r#"{"route":"/","tick":1}"#.to_owned(),
            ))
        })
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn app_stays_send_and_sync() {
    assert_send_sync::<App>();
    assert_send_sync::<SsrEngine>();
}

#[test]
fn serves_buffered_html_with_markers_and_state() {
    let app = page_app(engine());
    let response = block_on(app.call(request(Method::Get, "/?name=Silent")));

    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
    let body = body_text(&response);
    assert!(body.contains("<h1>Hello Silent"), "{body}");
    assert!(body.contains("data-silent-"), "{body}");
    assert!(
        body.contains("<script>globalThis.__SILENT_STATE__="),
        "{body}"
    );
    assert!(body.contains("\"route\":\"/\""), "{body}");
    assert!(body.find("</main>") < body.rfind("globalThis.__SILENT_STATE__"));
}

#[test]
fn returns_bad_request_for_invalid_props_json() {
    let engine = engine();
    let app = App::new().ssr("/", engine, |_ctx: &RequestContext| {
        Ok(("not-json".to_owned(), "{}".to_owned()))
    });
    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    let body = body_text(&response);
    assert!(body.contains("invalid props json"), "{body}");
}

#[test]
fn returns_props_fn_error_status() {
    let engine = engine();
    let app = App::new().ssr("/", engine, |_ctx: &RequestContext| {
        Err::<(String, String), AppError>(AppError::bad_request("boom"))
    });
    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(body_text(&response).contains("boom"));
}

#[test]
fn returns_bad_request_for_invalid_state_json() {
    let engine = engine();
    let app = App::new().ssr("/", engine, |_ctx: &RequestContext| {
        Ok((page_props("State", &["a"]), "not-json".to_owned()))
    });
    let response = block_on(app.call(request(Method::Get, "/")));
    let body = body_text(&response);
    assert_eq!(response.status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("invalid hydration state"), "{body}");
}

#[test]
fn maps_engine_exception_to_internal_error_without_stack() {
    let engine = engine();
    let app = App::new().ssr("/", engine, |_ctx: &RequestContext| {
        Ok((r#"{"title":null,"items":null}"#.to_owned(), "{}".to_owned()))
    });
    let response = block_on(app.call(request(Method::Get, "/")));
    let body = body_text(&response);
    assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(body.contains("javascript exception"), "{body}");
    assert!(!body.contains("\n    at "), "{body}");
    assert!(!body.contains("render@"), "{body}");
}

#[test]
fn streams_large_page_in_multiple_chunks() {
    let engine = engine();
    let items: Vec<String> = (0..800).map(|index| format!("item-{index}")).collect();
    let app = App::new().ssr_stream("/", engine, move |_ctx: &RequestContext| {
        Ok((
            serde_json::json!({ "title": "Streaming", "items": items }).to_string(),
            r#"{"streamed":true}"#.to_owned(),
        ))
    });

    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.is_stream());
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );

    let mut stream = response.stream.clone().expect("stream");
    let mut chunks = Vec::new();
    let mut body = String::new();
    while let Some(chunk) = block_on(stream.next()) {
        let chunk = chunk.expect("chunk");
        body.push_str(&String::from_utf8_lossy(&chunk));
        chunks.push(chunk);
    }

    assert!(
        chunks.len() > 1,
        "expected several chunks, got {}",
        chunks.len()
    );
    assert!(body.contains("<h1>Streaming"), "{body}");
    assert!(body.contains("item-799"), "{body}");
    assert!(
        body.contains("<script>globalThis.__SILENT_STATE__="),
        "{body}"
    );
    assert!(body.find("</main>") < body.rfind("globalThis.__SILENT_STATE__"));
}

#[test]
fn escapes_state_script() {
    let engine = engine();
    let app = App::new().ssr("/", engine, |_ctx: &RequestContext| {
        Ok((
            r#"{"title":"</h1><script>alert(1)</script>","items":[]}"#.to_owned(),
            r#"{"name":"</script><script>alert(2)</script>"}"#.to_owned(),
        ))
    });
    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::OK);
    let body = body_text(&response);
    assert!(!body.contains("</h1><script>alert(1)"), "{body}");
    assert!(!body.contains("</script><script>alert(2)"), "{body}");
    assert!(body.contains("\\u003c/script\\u003e"), "{body}");
    assert!(body.contains("&lt;/h1&gt;"), "{body}");
}

#[test]
fn applies_csp_nonce_to_hydration_script() {
    let engine = engine();
    let app = App::new().ssr_with_options(
        "/",
        engine,
        SsrOptions::new().with_csp_nonce("r4nd0m+n/ce"),
        |_ctx: &RequestContext| Ok((page_props("Nonce", &["a"]), "{}".to_owned())),
    );
    let response = block_on(app.call(request(Method::Get, "/")));
    let body = body_text(&response);
    assert!(
        body.contains("<script nonce=\"r4nd0m+n/ce\">globalThis.__SILENT_STATE__="),
        "{body}"
    );
    assert!(!body.contains("<script>globalThis"), "{body}");
}

#[test]
fn applies_csp_nonce_to_streamed_script() {
    let engine = engine();
    let app = App::new().ssr_stream_with_options(
        "/",
        engine,
        SsrOptions::new().with_csp_nonce("stream-nonce"),
        |_ctx: &RequestContext| Ok((page_props("Nonce", &["a"]), "{}".to_owned())),
    );
    let response = block_on(app.call(request(Method::Get, "/")));
    let mut stream = response.stream.clone().expect("stream");
    let mut body = String::new();
    while let Some(chunk) = block_on(stream.next()) {
        body.push_str(&String::from_utf8_lossy(&chunk.expect("chunk")));
    }
    assert!(
        body.contains("<script nonce=\"stream-nonce\">globalThis.__SILENT_STATE__="),
        "{body}"
    );
}

fn manifest() -> HydrationManifest {
    HydrationManifest::new("/assets/app.js")
        .expect("entry")
        .with_preload("/assets/vendor.js")
        .expect("preload")
        .with_module("/assets/chunk.js")
        .expect("module")
}

#[test]
fn renders_manifest_entry_and_state_with_nonce() {
    let engine = engine();
    let app = App::new().ssr_with_options(
        "/",
        engine,
        SsrOptions::new()
            .with_manifest(manifest())
            .with_csp_nonce("manifest-nonce"),
        |_ctx: &RequestContext| Ok((page_props("Manifest", &["a"]), "{}".to_owned())),
    );

    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::OK);
    let body = body_text(&response);

    let preload = body.find(r#"<link rel="modulepreload" href="/assets/vendor.js">"#);
    let chunk = body.find(r#"href="/assets/chunk.js""#);
    let entry = body.find(r#"<script type="module" src="/assets/app.js"></script>"#);
    let state = body.find(r#"<script nonce="manifest-nonce">globalThis.__SILENT_STATE__="#);

    assert!(preload.is_some(), "{body}");
    assert!(chunk.is_some(), "{body}");
    assert!(entry.is_some(), "{body}");
    assert!(state.is_some(), "{body}");
    assert!(preload < entry, "{body}");
    assert!(entry < state, "{body}");
    assert!(body.find("</main>") < entry, "{body}");
}

#[test]
fn streams_manifest_tags_in_the_last_chunk() {
    let engine = engine();
    let items: Vec<String> = (0..800).map(|index| format!("item-{index}")).collect();
    let app = App::new().ssr_stream_with_options(
        "/",
        engine,
        SsrOptions::new()
            .with_manifest(manifest())
            .with_csp_nonce("stream-manifest"),
        move |_ctx: &RequestContext| {
            Ok((
                serde_json::json!({ "title": "Streaming", "items": items }).to_string(),
                r#"{"streamed":true}"#.to_owned(),
            ))
        },
    );

    let response = block_on(app.call(request(Method::Get, "/")));
    assert!(response.is_stream());
    let mut stream = response.stream.clone().expect("stream");
    let mut chunks = Vec::new();
    while let Some(chunk) = block_on(stream.next()) {
        chunks.push(String::from_utf8_lossy(&chunk.expect("chunk")).into_owned());
    }

    assert!(chunks.len() > 1, "expected several chunks");
    let last = chunks.last().expect("last chunk");
    assert!(
        last.starts_with(r#"<link rel="modulepreload" href="/assets/vendor.js">"#),
        "{last}"
    );
    assert!(
        last.contains(r#"<script type="module" src="/assets/app.js"></script>"#),
        "{last}"
    );
    assert!(
        last.contains(r#"<script nonce="stream-manifest">globalThis.__SILENT_STATE__="#),
        "{last}"
    );
    assert!(
        chunks[..chunks.len() - 1]
            .iter()
            .all(|chunk| !chunk.contains("modulepreload")),
        "{chunks:?}"
    );
}

#[test]
fn rejects_unsafe_urls_in_manifest() {
    for url in [
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "vbscript:msgbox(1)",
        "../../etc/passwd",
    ] {
        assert!(HydrationManifest::new(url).is_err(), "{url}");
    }
    assert!(HydrationManifest::new("/assets/app.js")
        .expect("entry")
        .with_preload("javascript:alert(1)")
        .is_err());
}

#[test]
fn ssr_options_exposes_manifest() {
    let options = SsrOptions::new().with_manifest(manifest());

    assert_eq!(options.manifest(), Some(&manifest()));
}

#[test]
fn with_ssr_registers_engine_in_state() {
    let engine = engine();
    let app = App::new().with_ssr(engine.clone());
    assert!(app.has_state::<SsrEngine>());
    assert_eq!(
        app.state::<SsrEngine>().map(|state| state.id()),
        Some(engine.id())
    );
}

#[test]
fn cloned_app_renders_from_another_thread() {
    let app = page_app(engine());
    let clone = app.clone();
    let status = thread::spawn(move || {
        let response = block_on(clone.call(request(Method::Get, "/?name=Thread")));
        let status = response.status;
        let body = body_text(&response);
        assert!(body.contains("<h1>Hello Thread"), "{body}");
        status
    })
    .join()
    .expect("join");
    assert_eq!(status, StatusCode::OK);
}

#[test]
fn head_request_has_no_body() {
    let app = page_app(engine());
    let response = block_on(app.call(request(Method::Head, "/")));
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.body.is_empty());
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
}

#[test]
fn streams_custom_chunk_size_without_buffering_body_upfront() {
    let engine = engine();
    let items: Vec<String> = (0..800).map(|index| format!("item-{index}")).collect();
    let app = App::new().ssr_stream_with_options(
        "/",
        engine,
        SsrOptions::new().with_chunk_size(64),
        move |_ctx: &RequestContext| {
            Ok((
                serde_json::json!({ "title": "Lazy", "items": items }).to_string(),
                r#"{"lazy":true}"#.to_owned(),
            ))
        },
    );

    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.is_stream());
    assert!(response.body.is_empty());
    let mut stream = response.stream.clone().expect("stream");
    let first = block_on(stream.next())
        .expect("first chunk")
        .expect("chunk");
    assert_eq!(first.len(), 64);
    assert!(String::from_utf8_lossy(&first).contains("<main"));

    let mut body = String::from_utf8_lossy(&first).into_owned();
    let mut chunk_count = 1usize;
    while let Some(chunk) = block_on(stream.next()) {
        body.push_str(&String::from_utf8_lossy(&chunk.expect("chunk")));
        chunk_count += 1;
    }
    assert!(chunk_count > 2);
    assert!(body.contains("item-799"), "{body}");
    assert!(
        body.contains("<script>globalThis.__SILENT_STATE__="),
        "{body}"
    );
}

#[test]
fn streaming_errors_before_first_chunk_return_http_error() {
    let engine = engine();
    let app = App::new().ssr_stream("/", engine, |_ctx: &RequestContext| {
        Ok(("not-json".to_owned(), "{}".to_owned()))
    });
    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(!response.is_stream());
    assert!(body_text(&response).contains("invalid props json"));
}

#[test]
fn streaming_empty_render_returns_state_script_only() {
    const EMPTY: &str = r#"
    export function render() {
        return null;
    }
    "#;
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", EMPTY);
    let engine = SsrEngine::new(Arc::new(project));
    let app = App::new().ssr_stream("/", engine, |_ctx: &RequestContext| {
        Ok(("{}".to_owned(), r#"{"empty":true}"#.to_owned()))
    });
    let response = block_on(app.call(request(Method::Get, "/")));
    assert_eq!(response.status, StatusCode::OK);
    let mut stream = response.stream.clone().expect("stream");
    let mut chunks = Vec::new();
    while let Some(chunk) = block_on(stream.next()) {
        chunks.push(String::from_utf8_lossy(&chunk.expect("chunk")).into_owned());
    }
    assert_eq!(chunks.len(), 1);
    assert_eq!(
        chunks[0],
        r#"<script>globalThis.__SILENT_STATE__={"empty":true};</script>"#
    );
}

#[test]
fn head_request_streaming_has_no_body() {
    let engine = engine();
    let app = App::new().ssr_stream("/", engine, |_ctx: &RequestContext| {
        Ok((page_props("Head", &["a"]), "{}".to_owned()))
    });
    let response = block_on(app.call(request(Method::Head, "/")));
    assert_eq!(response.status, StatusCode::OK);
    assert!(response.body.is_empty());
    assert!(!response.is_stream());
    assert_eq!(
        header(&response, "content-type").as_deref(),
        Some("text/html; charset=utf-8")
    );
}

#[test]
fn ssr_options_chunk_size_defaults_and_clamps() {
    assert_eq!(SsrOptions::new().chunk_size(), 8 * 1024);
    assert_eq!(SsrOptions::new().with_chunk_size(0).chunk_size(), 1);
    assert_eq!(SsrOptions::new().with_chunk_size(128).chunk_size(), 128);
}
