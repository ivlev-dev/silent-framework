use std::cell::Cell;
use std::rc::Rc;

use silent_ssr::{
    render_with_limits_to_chunks, render_with_limits_to_writer, Document, Element, Fragment,
    RenderContext, RenderError, RenderLimits, View, ViewExt,
};

struct ProbeView {
    flag: Rc<Cell<bool>>,
    completed: Rc<Cell<bool>>,
}

impl View for ProbeView {
    fn render(&self, out: &mut String) {
        out.push_str(&"a".repeat(64));
        out.push_str("tail");
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.node(|context| {
            context.write_str(&"a".repeat(64))?;
            assert!(
                self.flag.get(),
                "chunk callback must run before the next sibling renders"
            );
            context.write_str("tail")?;
            self.completed.set(true);
            Ok(())
        })
    }
}

struct FailingAfterPrefix {
    completed: Rc<Cell<bool>>,
}

impl View for FailingAfterPrefix {
    fn render(&self, out: &mut String) {
        out.push_str("aaaaaaaaaabbbbbb");
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.node(|context| {
            context.write_str("aaaaaaaaaa")?;
            context.write_str("bbbbbb")?;
            self.completed.set(true);
            Ok(())
        })
    }
}

#[test]
fn view_chunks_are_emitted_during_render() {
    let flag = Rc::new(Cell::new(false));
    let completed = Rc::new(Cell::new(false));
    let view = ProbeView {
        flag: Rc::clone(&flag),
        completed: Rc::clone(&completed),
    };
    let mut chunks = Vec::new();

    render_with_limits_to_chunks(&view, RenderLimits::default(), 32, |chunk| {
        flag.set(true);
        chunks.push(chunk.to_owned());
        Ok(())
    })
    .expect("chunks");

    assert!(completed.get());
    assert!(chunks.len() >= 3, "{chunks:?}");
    assert_eq!(chunks.concat(), format!("{}{}", "a".repeat(64), "tail"));
    for chunk in &chunks[..chunks.len() - 1] {
        assert_eq!(chunk.len(), 32);
    }
}

#[test]
fn view_chunks_preserve_utf8_and_order() {
    let view = Element::new("ul").child(
        Fragment::new()
            .children((0..40).map(|index| Element::new("li").text(format!("привет-{index}-😀")))),
    );
    let expected = view.render_to_string();
    let mut chunks = Vec::new();

    view.render_with_limits_to_chunks(RenderLimits::default(), 3, |chunk| {
        assert!(chunk.len() <= 3 || chunk.chars().count() == 1, "{chunk:?}");
        chunks.push(chunk.to_owned());
        Ok(())
    })
    .expect("chunks");

    assert!(chunks.len() > 10);
    assert_eq!(chunks.concat(), expected);
}

#[test]
fn view_chunks_empty_render_emits_nothing() {
    let mut chunks = 0;
    render_with_limits_to_chunks(&(), RenderLimits::default(), 8, |_| {
        chunks += 1;
        Ok(())
    })
    .expect("chunks");
    assert_eq!(chunks, 0);
}

#[test]
fn view_chunk_byte_limit_fails_mid_stream() {
    let completed = Rc::new(Cell::new(false));
    let view = FailingAfterPrefix {
        completed: Rc::clone(&completed),
    };
    let mut chunks = Vec::new();

    let result = render_with_limits_to_chunks(&view, RenderLimits::new(12, 10, 10), 4, |chunk| {
        chunks.push(chunk.to_owned());
        Ok(())
    });

    assert!(matches!(
        result,
        Err(RenderError::ByteLimitExceeded { limit: 12, .. })
    ));
    assert!(!completed.get());
    assert_eq!(chunks, vec!["aaaa", "aaaa"]);
}

#[test]
fn view_chunk_callback_error_stops_rendering() {
    let completed = Rc::new(Cell::new(false));
    let view = FailingAfterPrefix {
        completed: Rc::clone(&completed),
    };
    let mut calls = 0;

    let result = render_with_limits_to_chunks(&view, RenderLimits::unlimited(), 4, |_| {
        calls += 1;
        Err(RenderError::WriteFailed)
    });

    assert_eq!(result, Err(RenderError::WriteFailed));
    assert_eq!(calls, 1);
    assert!(!completed.get());
}

#[test]
fn view_writer_streams_and_reports_errors() {
    let document = Document::new("Title").body_child(Element::new("p").text("content"));
    let expected = document.render_to_string();
    let mut output = String::new();
    render_with_limits_to_writer(&document, RenderLimits::default(), &mut output).expect("writer");
    assert_eq!(output, expected);

    struct LimitedWriter {
        remaining: usize,
        written: usize,
    }

    impl std::fmt::Write for LimitedWriter {
        fn write_str(&mut self, value: &str) -> std::fmt::Result {
            if value.len() > self.remaining {
                return Err(std::fmt::Error);
            }
            self.remaining -= value.len();
            self.written += value.len();
            Ok(())
        }
    }

    let mut writer = LimitedWriter {
        remaining: 50,
        written: 0,
    };
    let result = render_with_limits_to_writer(&document, RenderLimits::unlimited(), &mut writer);
    assert_eq!(result, Err(RenderError::WriteFailed));
    assert!(
        writer.written > 0 && writer.written <= 50,
        "{}",
        writer.written
    );
    assert!(writer.written < expected.len());
}

#[test]
fn document_streams_in_order() {
    let document = Document::new("Stream")
        .head(silent_ssr::Head::new().meta_charset("utf-8"))
        .body_child(Element::new("main").text("hello"));
    let expected = document.render_to_string();
    let mut chunks = Vec::new();

    render_with_limits_to_chunks(&document, RenderLimits::default(), 5, |chunk| {
        chunks.push(chunk.to_owned());
        Ok(())
    })
    .expect("chunks");

    assert!(chunks.len() > 5);
    assert_eq!(chunks.concat(), expected);
    assert!(chunks[0].starts_with("<!doc"));
}

#[cfg(feature = "tsx")]
mod tsx {
    use std::sync::Arc;

    use silent_ssr::{
        HydrationManifest, SsrEngine, SsrErrorKind, SsrOptions, TsxProject, DEFAULT_CHUNK_BYTES,
    };

    const PAGE: &str = r#"
    import { For } from "@ivlev-dev/silent-core";

    export function render(props: { title: string; items: string[] }) {
        return (
            <main>
                <h1>{props.title}</h1>
                <ul><For each={props.items}>{(item: string) => <li>{item}</li>}</For></ul>
            </main>
        );
    }
    "#;

    const EMPTY: &str = r#"
    export function render() {
        return null;
    }
    "#;

    fn engine_with(source: &'static str) -> SsrEngine {
        let project = TsxProject::new()
            .with_entry("src/page.tsx")
            .with_file("src/page.tsx", source);
        SsrEngine::new(Arc::new(project))
    }

    fn props(items: usize) -> String {
        let items: Vec<String> = (0..items)
            .map(|index| format!("элемент-{index}-😀"))
            .collect();
        serde_json::json!({ "title": "Прогресс", "items": items }).to_string()
    }

    #[test]
    fn chunk_size_option_controls_emitted_chunks() {
        let engine = engine_with(PAGE).with_ssr_options(SsrOptions::new().with_chunk_size(32));
        let props = props(80);
        let page = engine
            .render("render", &props, r#"{"ok":true}"#)
            .expect("page");
        let mut chunks = Vec::new();

        engine
            .render_to_chunks("render", &props, r#"{"ok":true}"#, |chunk| {
                chunks.push((chunk.html().to_owned(), chunk.is_last()));
                Ok(())
            })
            .expect("chunks");

        assert!(chunks.len() > 10);
        for (html, last) in &chunks[..chunks.len() - 1] {
            assert!(!last);
            assert!(html.len() <= 32, "{}", html.len());
        }
        let (last_html, last) = chunks.last().expect("last");
        assert!(last);
        assert!(last_html.contains("globalThis.__SILENT_STATE__="));
        assert_eq!(
            chunks
                .iter()
                .map(|(html, _)| html.as_str())
                .collect::<String>(),
            format!("{}{}", page.html(), page.hydration_script())
        );
    }

    #[test]
    fn chunk_size_one_splits_on_char_boundaries() {
        let engine = engine_with(PAGE).with_ssr_options(SsrOptions::new().with_chunk_size(1));
        let props = props(8);
        let page = engine.render("render", &props, "{}").expect("page");
        let mut chunks = Vec::new();

        engine
            .render_to_chunks("render", &props, "{}", |chunk| {
                chunks.push((chunk.html().to_owned(), chunk.is_last()));
                Ok(())
            })
            .expect("chunks");

        for (html, last) in &chunks[..chunks.len() - 1] {
            assert!(!last);
            assert!(html.len() <= 4, "{html:?}");
        }
        assert_eq!(
            chunks
                .iter()
                .map(|(html, _)| html.as_str())
                .collect::<String>(),
            format!("{}{}", page.html(), page.hydration_script())
        );
    }

    #[test]
    fn zero_chunk_size_is_clamped_to_one() {
        let options = SsrOptions::new().with_chunk_size(0);
        assert_eq!(options.chunk_size(), 1);
        assert_eq!(SsrOptions::new().chunk_size(), DEFAULT_CHUNK_BYTES);
    }

    #[test]
    fn manifest_and_state_stay_in_last_chunk_with_custom_size() {
        let manifest = HydrationManifest::new("/assets/app.js")
            .expect("entry")
            .with_preload("/assets/vendor.js")
            .expect("preload");
        let engine = engine_with(PAGE)
            .with_ssr_options(SsrOptions::new().with_chunk_size(48))
            .with_manifest(manifest);
        let props = props(40);
        let mut chunks = Vec::new();

        engine
            .render_to_chunks("render", &props, r#"{"route":"/"}"#, |chunk| {
                chunks.push((chunk.html().to_owned(), chunk.is_last()));
                Ok(())
            })
            .expect("chunks");

        let (last, is_last) = chunks.last().expect("last");
        assert!(is_last);
        assert!(last.starts_with(r#"<link rel="modulepreload" href="/assets/vendor.js">"#));
        assert!(last.contains(r#"<script type="module" src="/assets/app.js"></script>"#));
        assert!(last.contains("<script>globalThis.__SILENT_STATE__="));
        assert!(chunks[..chunks.len() - 1]
            .iter()
            .all(|(html, _)| !html.contains("modulepreload")));
    }

    #[test]
    fn empty_render_emits_single_last_chunk() {
        let engine = engine_with(EMPTY);
        let mut chunks = Vec::new();

        engine
            .render_to_chunks("render", "{}", r#"{"empty":true}"#, |chunk| {
                chunks.push((chunk.html().to_owned(), chunk.is_last()));
                Ok(())
            })
            .expect("chunks");

        assert_eq!(chunks.len(), 1);
        let (html, last) = &chunks[0];
        assert!(last);
        assert!(
            html.starts_with("<script>globalThis.__SILENT_STATE__="),
            "{html}"
        );
        assert!(html.contains(r#"{"empty":true}"#));
    }

    #[test]
    fn render_error_happens_before_any_chunk() {
        let engine = engine_with(PAGE);
        let mut calls = 0;
        let error = engine
            .render_to_chunks("render", "not-json", "{}", |_| {
                calls += 1;
                Ok(())
            })
            .expect_err("invalid props");
        assert_eq!(error.kind(), SsrErrorKind::BadRequest);
        assert_eq!(calls, 0);
    }

    #[test]
    fn callback_error_aborts_chunks() {
        let engine = engine_with(PAGE).with_ssr_options(SsrOptions::new().with_chunk_size(8));
        let props = props(20);
        let mut calls = 0;
        let error = engine
            .render_to_chunks("render", &props, "{}", |_| {
                calls += 1;
                Err(silent_ssr::SsrError::engine("sink closed"))
            })
            .expect_err("sink error");
        assert_eq!(error.status_code(), 500);
        assert_eq!(calls, 1);
    }
}
