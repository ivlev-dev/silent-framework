#![cfg(feature = "tsx")]

use serde::Serialize;
use silent_ssr::{TsxError, TsxOptions, TsxProject, TsxProjectBuilder};

#[derive(Serialize)]
struct TitleProps {
    title: String,
}

fn page_source() -> &'static str {
    r#"
import { Card } from "./components/card";
import { Badge } from "./components/badge";
import { list } from "./data/list";
import { upper } from "./util";

export function render(props: { title: string }) {
    return (
        <main>
            <h1>{upper(props.title)}</h1>
            <Card title={props.title} />
            <Badge label={props.title} />
            <ul>{list.map((item) => <li>{item}</li>)}</ul>
        </main>
    );
}
"#
}

fn project() -> TsxProject {
    TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", page_source())
        .with_file(
            "src/components/card/index.tsx",
            r#"
export function Card(props: { title: string }) {
    return <article class="card"><h2>{props.title}</h2></article>;
}
"#,
        )
        .with_file(
            "src/components/badge.jsx",
            r#"
export function Badge(props) {
    return <span class="badge">{props.label}</span>;
}
"#,
        )
        .with_file(
            "src/data/list.ts",
            r#"
export const list = ["one", "two"];
"#,
        )
        .with_file(
            "src/util.js",
            r#"
export function upper(value) {
    return String(value).toUpperCase();
}
"#,
        )
}

#[test]
fn renders_multi_module_project_with_props() {
    let mut bundle = project().compile().expect("compile");
    let html = bundle
        .render("render", r#"{"title":"hello"}"#)
        .expect("render");
    assert_eq!(
        html,
        r#"<main><h1>HELLO</h1><article class="card"><h2>hello</h2></article><span class="badge">hello</span><ul><li>one</li><li>two</li></ul></main>"#
    );
    assert_eq!(
        bundle
            .render_typed(
                "render",
                &TitleProps {
                    title: "hello".to_owned(),
                },
            )
            .expect("typed"),
        html
    );
    assert_eq!(
        bundle
            .render_export(r#"{"title":"hello"}"#)
            .expect("export"),
        html
    );
}

#[test]
fn builds_project_from_entries_and_iterators() {
    let builder = TsxProjectBuilder::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", page_source())
        .with_file(
            "src/components/card/index.tsx",
            r#"export function Card(props: { title: string }) { return <b>{props.title}</b>; }"#,
        )
        .with_file(
            "src/components/badge.jsx",
            r#"export function Badge(props) { return <i>{props.label}</i>; }"#,
        )
        .with_file("src/data/list.ts", r#"export const list = ["a"];"#)
        .with_file(
            "src/util.js",
            r#"export function upper(value) { return value; }"#,
        );
    let project = builder.build().expect("build");
    assert_eq!(project.entry(), "src/page.tsx");
    assert_eq!(project.files().count(), 5);
    assert!(project.compile().is_ok());

    let files = [(
        "page.tsx",
        r#"export function render() { return <p>direct</p>; }"#,
    )];
    let mut direct = TsxProject::from_files(files)
        .with_entry("page.tsx")
        .compile()
        .expect("compile");
    assert_eq!(
        direct.render("render", "{}").expect("render"),
        "<p>direct</p>"
    );
}

#[test]
fn reports_missing_relative_module() {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file(
            "src/page.tsx",
            r#"import { value } from "./missing"; export function render() { return <div>{value}</div>; }"#,
        );
    match project.compile() {
        Err(TsxError::MissingModule(path)) => assert!(path.contains("missing"), "{path}"),
        other => panic!("expected missing module, got {other:?}"),
    }
}

#[test]
fn reports_import_cycle() {
    let project = TsxProject::new()
        .with_entry("src/a.tsx")
        .with_file(
            "src/a.tsx",
            r#"import { b } from "./b"; export function a() { return "a"; } export function render() { return <div>{b()}</div>; }"#,
        )
        .with_file(
            "src/b.tsx",
            r#"import { a } from "./a"; export function b() { return a(); }"#,
        );
    match project.compile() {
        Err(TsxError::Cycle(paths)) => {
            assert_eq!(paths, vec!["src/a.tsx", "src/b.tsx", "src/a.tsx"]);
        }
        other => panic!("expected cycle, got {other:?}"),
    }
}

#[test]
fn rejects_paths_outside_project_root() {
    let project = TsxProject::new()
        .with_entry("page.tsx")
        .with_file(
            "page.tsx",
            r#"import { value } from "../outside"; export function render() { return <div>{value}</div>; }"#,
        );
    match project.compile() {
        Err(TsxError::MissingModule(path)) => assert!(path.contains("outside"), "{path}"),
        other => panic!("expected missing module, got {other:?}"),
    }
}

#[test]
fn renders_control_flow_components_from_core() {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file(
            "src/page.tsx",
            r#"
import { For, Fragment, Index, Match, Show, Switch } from "@ivlev-dev/silent-core";

export function render(props: { items: string[]; active: boolean; mode: string }) {
    return (
        <section>
            <ul>
                <For each={props.items}>{(item: string, index: number) => <li>{index}:{item}</li>}</For>
            </ul>
            <Fragment>
                <Show when={props.active} fallback={<p>off</p>}><p>on</p></Show>
            </Fragment>
            <Switch fallback={<i>none</i>}>
                <Match when={props.mode === "a"}><b>a</b></Match>
                <Match when={props.mode === "b"}><b>b</b></Match>
            </Switch>
            <Index each={props.items}>{(item: string, index: number) => <span>{index}-{item}</span>}</Index>
        </section>
    );
}
"#,
        );
    let mut bundle = project.compile().expect("compile");
    let html = bundle
        .render("render", r#"{"items":["x","y"],"active":true,"mode":"b"}"#)
        .expect("render");
    assert_eq!(
        html,
        "<section><ul><li>0:x</li><li>1:y</li></ul><p>on</p><b>b</b><span>0-x</span><span>1-y</span></section>"
    );
}

fn hydratable_source() -> &'static str {
    r#"
export function render(props: { url: string; cls: string; label: string }) {
    return <a class={props.cls} href={props.url}>{props.label}</a>;
}
"#
}

#[test]
fn clean_render_strips_hydration_markers() {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", hydratable_source());
    let mut bundle = project.compile().expect("compile");
    let html = bundle
        .render("render", r#"{"url":"/next","cls":"on","label":"Go"}"#)
        .expect("render");
    assert_eq!(html, r#"<a class="on" href="/next">Go</a>"#);
    assert!(!html.contains("silent-"));
}

#[test]
fn hydratable_render_keeps_markers_and_escapes_state() {
    let project = TsxProject::new().with_options(TsxOptions::new().with_markers(true));
    let project = project
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", hydratable_source());
    let mut bundle = project.compile().expect("compile");

    let marked = bundle
        .render(
            "render",
            r#"{"url":"/next?a=1&b=2","cls":"on","label":"Go"}"#,
        )
        .expect("marked render");
    assert!(marked.contains("silent-hole-"), "{marked}");
    assert!(marked.contains("data-silent-"), "{marked}");
    assert!(marked.contains("class=\"on\""), "{marked}");
    assert!(marked.contains("href=\"/next?a=1&amp;b=2\""), "{marked}");

    let state = r#"{"name":"</script><script>alert(1)</script>","note":"a&b","count":2}"#;
    let page = bundle
        .render_page(
            "render",
            r#"{"url":"/next","cls":"on","label":"Go"}"#,
            state,
        )
        .expect("page");
    assert!(page.html().contains("silent-hole-"), "{}", page.html());
    assert!(page.html().contains("data-silent-"), "{}", page.html());
    let script = page.hydration_script();
    assert!(script.starts_with("<script>globalThis.__SILENT_STATE__="));
    assert!(!script.contains("</script><script>alert(1)"));
    assert!(script.contains("\\u003c/script\\u003e"), "{script}");
    assert!(script.contains("\\u0026"), "{script}");
    assert!(!page.html().contains("<script>"), "{}", page.html());
}

#[test]
fn rejects_invalid_hydration_state() {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file("src/page.tsx", hydratable_source());
    let mut bundle = project.compile().expect("compile");
    let result = bundle.render_page(
        "render",
        r#"{"url":"/next","cls":"on","label":"Go"}"#,
        r#"{"name":"</script><script>alert(1)</script>"}"#,
    );
    assert!(result.is_ok());
    match bundle.render_page("render", "{}", "not json") {
        Err(TsxError::State(message)) => assert!(message.contains("key") || !message.is_empty()),
        other => panic!("expected state error, got {other:?}"),
    }
}

#[test]
fn streams_with_writer_and_chunks() {
    let mut bundle = project().compile().expect("compile");
    let props = r#"{"title":"stream"}"#;
    let html = bundle.render("render", props).expect("render");

    let mut written = String::new();
    bundle
        .render_to_writer("render", props, &mut written)
        .expect("writer");
    assert_eq!(written, html);

    let mut collected = String::new();
    bundle
        .render_to_chunks("render", props, |chunk| {
            collected.push_str(chunk.html());
            Ok(())
        })
        .expect("chunks");
    assert_eq!(collected, html);
}

#[test]
fn reports_transform_errors_with_file_path() {
    let project = TsxProject::new()
        .with_entry("src/page.tsx")
        .with_file(
            "src/page.tsx",
            r#"import { broken } from "./broken"; export function render() { return <div>{broken}</div>; }"#,
        )
        .with_file(
            "src/broken.tsx",
            r#"export function broken( { return <div>; }"#,
        );
    match project.compile() {
        Err(TsxError::Transform(message)) => {
            assert!(message.contains("src/broken.tsx"), "{message}");
        }
        other => panic!("expected transform error, got {other:?}"),
    }
}

#[test]
fn rejects_empty_entry_and_export() {
    let project = TsxProject::new().with_entry("   ");
    assert!(matches!(project.compile(), Err(TsxError::MissingModule(_))));

    let project = TsxProject::new()
        .with_options(TsxOptions::new().with_component_export("  "))
        .with_entry("src/page.tsx")
        .with_file(
            "src/page.tsx",
            r#"export function render() { return <div />; }"#,
        );
    assert!(matches!(project.compile(), Err(TsxError::Code(_))));
}
