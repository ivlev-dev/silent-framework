#![cfg(feature = "tsx")]

use std::sync::Arc;

use silent_ssr::{HydrationManifest, SsrEngine, TsxProject};

const PAGE: &str = r#"
export function render(props: { title: string }) {
    return (
        <html>
            <head><title>{props.title}</title></head>
            <body>
                <main><h1>{props.title}</h1></main>
            </body>
        </html>
    );
}
"#;

const PROPS: &str = r#"{"title":"Manifest"}"#;
const STATE: &str = r#"{"route":"/","count":1}"#;

fn engine() -> SsrEngine {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", PAGE);
    SsrEngine::new(Arc::new(project))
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
fn rendered_page_without_manifest_keeps_state_script_only() {
    let page = engine().render("render", PROPS, STATE).expect("render");

    assert!(page.manifest().is_none());
    assert!(page.resource_tags().is_empty());
    let html = page.into_html_with_manifest();
    assert!(!html.contains("modulepreload"), "{html}");
    assert!(
        html.contains("<script>globalThis.__SILENT_STATE__="),
        "{html}"
    );
}

#[test]
fn rendered_page_inserts_manifest_tags_before_body_close() {
    let page = engine()
        .render("render", PROPS, STATE)
        .expect("render")
        .with_manifest(manifest());

    assert!(page.manifest().is_some());
    let html = page.into_html_with_manifest_and_nonce(Some("nonce"));

    let preload = html.find(r#"<link rel="modulepreload" href="/assets/vendor.js">"#);
    let entry = html.find(r#"<script type="module" src="/assets/app.js"></script>"#);
    let state = html.find(r#"<script nonce="nonce">globalThis.__SILENT_STATE__="#);
    let body_close = html.find("</body>");

    assert!(preload.is_some(), "{html}");
    assert!(entry.is_some(), "{html}");
    assert!(state.is_some(), "{html}");
    assert!(preload < entry, "{html}");
    assert!(entry < body_close, "{html}");
    assert!(body_close < state, "{html}");
    assert!(html.contains(r#"href="/assets/chunk.js""#), "{html}");
}

#[test]
fn rendered_page_uses_manifest_state_global() {
    let manifest = manifest()
        .with_state_global("APP_STATE")
        .expect("state global");
    let page = engine()
        .render("render", PROPS, STATE)
        .expect("render")
        .with_manifest(manifest);

    let html = page.into_html_with_manifest();

    assert!(html.contains("globalThis.APP_STATE="), "{html}");
    assert!(!html.contains("globalThis.__SILENT_STATE__"), "{html}");
}

#[test]
fn streaming_last_chunk_contains_manifest_tags_and_state() {
    let engine = engine().with_manifest(manifest());
    let mut chunks = Vec::new();

    engine
        .render_to_chunks("render", PROPS, STATE, |chunk| {
            chunks.push((chunk.html().to_owned(), chunk.is_last()));
            Ok(())
        })
        .expect("chunks");

    assert!(chunks.len() > 1, "expected several chunks");
    assert!(chunks[..chunks.len() - 1].iter().all(|(_, last)| !last));
    assert!(chunks[..chunks.len() - 1]
        .iter()
        .all(|(html, _)| !html.contains("modulepreload")));
    let (last, is_last) = chunks.last().expect("last chunk");
    assert!(is_last);
    assert!(
        last.starts_with(r#"<link rel="modulepreload" href="/assets/vendor.js">"#),
        "{last}"
    );
    let entry = last.find(r#"<script type="module" src="/assets/app.js"></script>"#);
    let state = last.find("globalThis.__SILENT_STATE__=");
    assert!(entry.is_some(), "{last}");
    assert!(state.is_some(), "{last}");
    assert!(entry < state, "{last}");
}

#[test]
fn writer_output_respects_manifest_contract() {
    let engine = engine().with_manifest(manifest());
    let mut output = String::new();

    engine
        .render_to_writer("render", PROPS, STATE, &mut output)
        .expect("writer");

    let entry = output.find(r#"<script type="module" src="/assets/app.js"></script>"#);
    let body_close = output.find("</body>");
    let state = output.find("globalThis.__SILENT_STATE__=");
    assert!(entry.is_some(), "{output}");
    assert!(entry < body_close, "{output}");
    assert!(body_close < state, "{output}");
}

#[test]
fn engine_manifest_is_attached_to_rendered_page() {
    let engine = engine().with_manifest(manifest());
    let page = engine.render("render", PROPS, STATE).expect("render");

    assert_eq!(page.manifest(), Some(&manifest()));
}
