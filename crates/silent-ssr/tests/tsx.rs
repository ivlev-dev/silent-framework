#![cfg(feature = "tsx")]

use serde::Serialize;
use silent_ssr::{JsError, TsxError, TsxOptions, TsxRenderer};

fn renderer() -> TsxRenderer {
    TsxRenderer::new()
}

fn render(source: &str, props_json: &str) -> String {
    let mut bundle = renderer().compile(source).expect("compile");
    bundle.render("render", props_json).expect("render")
}

const STATIC_PAGE: &str = r#"
export function render(props: Record<string, unknown>) {
    return <div class="x">hello</div>;
}
"#;

#[test]
fn renders_static_tsx_to_exact_html() {
    assert_eq!(render(STATIC_PAGE, "{}"), r#"<div class="x">hello</div>"#);
}

#[test]
fn renders_props_and_escapes_html() {
    let html = render(
        r#"
export function render(props: { title: string }) {
    return <h1>{props.title}</h1>;
}
"#,
        r#"{"title":"A & B <C> \"D\" 'E'"}"#,
    );
    assert_eq!(
        html,
        "<h1>A &amp; B &lt;C&gt; &quot;D&quot; &#39;E&#39;</h1>"
    );
}

#[test]
fn escapes_xss_payloads() {
    let html = render(
        r#"
export function render(props: { body: string }) {
    return <div>{props.body}</div>;
}
"#,
        r#"{"body":"</script><script>alert(1)</script>"}"#,
    );
    assert_eq!(
        html,
        "<div>&lt;/script&gt;&lt;script&gt;alert(1)&lt;/script&gt;</div>"
    );
    assert!(!html.contains("<script>"));
}

#[test]
fn renders_nested_elements_and_attributes() {
    let html = render(
        r#"
export function render(props: { text: string }) {
    return (
        <section class="card" data-id="7" hidden>
            <span>{props.text}</span>
        </section>
    );
}
"#,
        r#"{"text":"body"}"#,
    );
    assert_eq!(
        html,
        r#"<section class="card" data-id="7" hidden=""><span>body</span></section>"#
    );
}

#[test]
fn renders_list_items_from_props() {
    let html = render(
        r#"
export function render(props: { items: string[] }) {
    return <ul>{props.items.map((item) => <li>{item}</li>)}</ul>;
}
"#,
        r#"{"items":["one","<two>","three"]}"#,
    );
    assert_eq!(
        html,
        "<ul><li>one</li><li>&lt;two&gt;</li><li>three</li></ul>"
    );
}

#[test]
fn renders_conditional_ternary() {
    let source = r#"
export function render(props: { on: boolean }) {
    return <div>{props.on ? <b>yes</b> : <i>no</i>}</div>;
}
"#;
    assert_eq!(render(source, r#"{"on":true}"#), "<div><b>yes</b></div>");
    assert_eq!(render(source, r#"{"on":false}"#), "<div><i>no</i></div>");
}

#[test]
fn renders_nested_component_function() {
    let html = render(
        r#"
function Card(props: { text: string }) {
    return <b>{props.text}</b>;
}

export function render(props: { title: string }) {
    return <div><Card text={props.title} /></div>;
}
"#,
        r#"{"title":"Hi"}"#,
    );
    assert_eq!(html, "<div><b>Hi</b></div>");
}

#[test]
fn renders_numbers_null_and_missing_values() {
    let html = render(
        r#"
export function render(props: { n: number; none: null }) {
    return <div>{props.n}|{props.none}|{props.missing}</div>;
}
"#,
        r#"{"n":42,"none":null}"#,
    );
    assert_eq!(html, "<div>42||</div>");
}

#[test]
fn strips_server_markers_from_static_events() {
    let html = render(
        r#"
export function render(props: { label: string }) {
    return <button type="button" onClick={() => props.label}>{props.label}</button>;
}
"#,
        r#"{"label":"Go"}"#,
    );
    assert_eq!(html, r#"<button type="button">Go</button>"#);
}

#[test]
fn renders_dynamic_attributes_through_template_holes() {
    let html = render(
        r#"
export function render(props: { active: boolean; url: string; label: string }) {
    return <a class={props.active ? "on" : "off"} href={props.url}>{props.label}</a>;
}
"#,
        r#"{"active":true,"url":"/next?a=1&b=2","label":"next"}"#,
    );
    assert_eq!(html, r#"<a class="on" href="/next?a=1&amp;b=2">next</a>"#);
}

#[test]
fn renders_spread_attributes() {
    let html = render(
        r#"
export function render(props: { attrs: Record<string, unknown> }) {
    return <div {...props.attrs}>body</div>;
}
"#,
        r#"{"attrs":{"class":"box","data-x":"1","hidden":true}}"#,
    );
    assert_eq!(html, r#"<div class="box" data-x="1" hidden="">body</div>"#);
}

#[test]
fn renders_dynamic_style_and_boolean_attributes() {
    let source = r#"
export function render(props: { color: string; disabled: boolean }) {
    return <div style={{ color: props.color, fontSize: 12 }} hidden={props.disabled}>x</div>;
}
"#;
    assert_eq!(
        render(source, r#"{"color":"red","disabled":true}"#),
        r#"<div style="color: red; font-size: 12;" hidden="">x</div>"#
    );
    assert_eq!(
        render(source, r#"{"color":"red","disabled":false}"#),
        r#"<div style="color: red; font-size: 12;">x</div>"#
    );
}

#[test]
fn respects_custom_component_export() {
    let renderer = TsxRenderer::with_options(
        TsxOptions::new()
            .with_filename("page.tsx")
            .with_component_export("Page"),
    );
    let mut bundle = renderer
        .compile(
            r#"
export function Page(props: { text: string }) {
    return <p>{props.text}</p>;
}

export function render(props: { text: string }) {
    return <div>{props.text}</div>;
}
"#,
        )
        .expect("compile");

    assert_eq!(
        bundle.render_export(r#"{"text":"ok"}"#).expect("render"),
        "<p>ok</p>"
    );
    assert_eq!(
        bundle.render("render", r#"{"text":"ok"}"#).expect("render"),
        "<div>ok</div>"
    );
}

#[test]
fn reports_transform_errors() {
    let result = renderer().compile("export function render(props: {}) { return <div>; }");
    assert!(matches!(result, Err(TsxError::Transform(_))));
}

#[test]
fn reports_render_exceptions_as_js_errors() {
    let mut bundle = renderer()
        .compile(
            r#"
export function render(props: Record<string, unknown>) {
    throw new Error("boom");
}
"#,
        )
        .expect("compile");
    match bundle.render("render", "{}") {
        Err(TsxError::Js(JsError::Exception { message })) => {
            assert!(message.contains("boom"), "{message}");
        }
        other => panic!("expected js exception, got {other:?}"),
    }
}

#[test]
fn reports_missing_export_as_js_error() {
    let mut bundle = renderer().compile(STATIC_PAGE).expect("compile");
    assert!(matches!(
        bundle.render("missing", "{}"),
        Err(TsxError::Js(_))
    ));
}

#[derive(Serialize)]
struct Item {
    label: String,
}

#[derive(Serialize)]
struct Props {
    title: String,
    items: Vec<Item>,
}

#[test]
fn renders_repeatedly_and_with_typed_props() {
    let mut bundle = renderer()
        .compile(
            r#"
export function render(props: { title: string; items: { label: string }[] }) {
    return (
        <article>
            <h2>{props.title}</h2>
            <ul>{props.items.map((item) => <li>{item.label}</li>)}</ul>
        </article>
    );
}
"#,
        )
        .expect("compile");

    let first = bundle
        .render_typed(
            "render",
            &Props {
                title: "first".to_owned(),
                items: vec![Item {
                    label: "a".to_owned(),
                }],
            },
        )
        .expect("render first");
    assert_eq!(
        first,
        "<article><h2>first</h2><ul><li>a</li></ul></article>"
    );

    let second = bundle
        .render_typed(
            "render",
            &Props {
                title: "second".to_owned(),
                items: vec![
                    Item {
                        label: "b".to_owned(),
                    },
                    Item {
                        label: "c".to_owned(),
                    },
                ],
            },
        )
        .expect("render second");
    assert_eq!(
        second,
        "<article><h2>second</h2><ul><li>b</li><li>c</li></ul></article>"
    );
}

#[test]
fn compiles_with_hydration_option_enabled() {
    let renderer = TsxRenderer::with_options(TsxOptions::new().with_hydrate(true));
    let mut bundle = renderer
        .compile(
            r#"
export function render(props: { text: string }) {
    return <div>{props.text}</div>;
}
"#,
        )
        .expect("compile");
    assert_eq!(
        bundle.render("render", r#"{"text":"ok"}"#).expect("render"),
        "<div>ok</div>"
    );
}

#[test]
fn rejects_empty_component_export() {
    let renderer = TsxRenderer::with_options(TsxOptions::new().with_component_export("  "));
    assert!(matches!(
        renderer.compile(STATIC_PAGE),
        Err(TsxError::Code(_))
    ));
}

#[test]
fn renders_for_and_show_from_core_package() {
    let mut bundle = renderer()
        .compile(
            r#"
import { For, Show } from "@ivlev-dev/silent-core";

export function render(props: { items: string[]; on: boolean }) {
    return (
        <div>
            <For each={props.items}>{(item: string) => <b>{item}</b>}</For>
            <Show when={props.on} fallback={<i>off</i>}><i>on</i></Show>
        </div>
    );
}
"#,
        )
        .expect("compile");
    assert_eq!(
        bundle
            .render("render", r#"{"items":["a","b"],"on":true}"#)
            .expect("render"),
        "<div><b>a</b><b>b</b><i>on</i></div>"
    );
    assert_eq!(
        bundle
            .render("render", r#"{"items":[],"on":false}"#)
            .expect("render"),
        "<div><i>off</i></div>"
    );
}

#[test]
fn render_page_returns_hydration_script() {
    let renderer = TsxRenderer::with_options(TsxOptions::new().with_markers(true));
    let mut bundle = renderer
        .compile(
            r#"
export function render(props: { url: string; text: string }) {
    return <a href={props.url}>{props.text}</a>;
}
"#,
        )
        .expect("compile");
    let page = bundle
        .render_page(
            "render",
            r#"{"url":"/next?a=1&b=2","text":"Go"}"#,
            r#"{"token":"</script>"}"#,
        )
        .expect("page");
    assert!(page.html().contains("silent-hole-"), "{}", page.html());
    assert!(page.html().contains("data-silent-"), "{}", page.html());
    assert!(page.html().contains("href=\"/next?a=1&amp;b=2\""));
    assert!(!page.hydration_script().contains("</script>\"}"));
    assert!(page.hydration_script().contains("\\u003c/script\\u003e"));
}
