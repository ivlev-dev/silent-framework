use std::fmt;

use silent_ssr::{Document, Element, Head};

#[test]
fn renders_document_golden() {
    let head = Head::new()
        .meta_charset("utf-8")
        .meta("description", "A & B")
        .meta_property("og:title", "Silent <SSR>")
        .link("icon", "/favicon.ico?x=1&y=2")
        .stylesheet("/app.css")
        .style("body > main { color: red; }")
        .raw("<meta name=\"x\" content=\"y\">");

    let document = Document::new("Hello <World>").head(head).body(
        Element::new("body")
            .attr("class", "page")
            .child(Element::new("main").attr("id", "app").text("Hi & bye")),
    );

    assert_eq!(
        document.render_to_string(),
        concat!(
            "<!doctype html><html><head><title>Hello &lt;World&gt;</title>",
            "<meta charset=\"utf-8\">",
            "<meta name=\"description\" content=\"A &amp; B\">",
            "<meta property=\"og:title\" content=\"Silent &lt;SSR&gt;\">",
            "<link rel=\"icon\" href=\"/favicon.ico?x=1&amp;y=2\">",
            "<link rel=\"stylesheet\" href=\"/app.css\">",
            "<style>body > main { color: red; }</style>",
            "<meta name=\"x\" content=\"y\">",
            "</head><body class=\"page\"><main id=\"app\">Hi &amp; bye</main></body></html>"
        )
    );
}

#[test]
fn renders_empty_document() {
    let document = Document::new("Title");

    assert_eq!(
        document.render_to_string(),
        "<!doctype html><html><head><title>Title</title></head><body></body></html>"
    );
}

#[test]
fn wraps_non_body_element_in_body() {
    let document = Document::new("Title").body(Element::new("main").text("content"));

    assert_eq!(
        document.render_to_string(),
        "<!doctype html><html><head><title>Title</title></head><body><main>content</main></body></html>"
    );
}

#[test]
fn writes_document_to_fmt_writer() {
    let document = Document::new("Title").body_child(Element::new("p").text("content"));
    let expected = document.render_to_string();
    let mut output = String::new();

    assert!(document.render_to_writer(&mut output).is_ok());
    assert_eq!(output, expected);
}

#[test]
fn reports_writer_failure() {
    struct FailingWriter;

    impl fmt::Write for FailingWriter {
        fn write_str(&mut self, _: &str) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    let document = Document::new("Title");

    assert!(document.render_to_writer(&mut FailingWriter).is_err());
}

#[test]
fn escapes_title_and_metadata() {
    let document = Document::new("</title><script>alert(1)</script>")
        .head(Head::new().meta("x", "\"><img src=x onerror=alert(1)>"));

    let html = document.render_to_string();

    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;/title&gt;"));
    assert!(!html.contains("<img"));
    assert!(html.contains("&quot;&gt;&lt;img"));
}
