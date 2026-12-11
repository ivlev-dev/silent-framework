use silent_ssr::{
    render_with_limits, render_with_limits_to_writer, Document, Element, For, RenderError,
    RenderLimits, View,
};

#[test]
fn enforces_byte_limit() {
    let view = Element::new("p").text("hello");

    let result = render_with_limits(&view, RenderLimits::new(5, 10, 10));

    assert!(matches!(
        result,
        Err(RenderError::ByteLimitExceeded { limit: 5, .. })
    ));
}

#[test]
fn enforces_depth_limit() {
    let view = Element::new("div").child(Element::new("div").child(Element::new("div")));

    let result = render_with_limits(&view, RenderLimits::new(1024, 2, 100));

    assert_eq!(result, Err(RenderError::DepthLimitExceeded { limit: 2 }));
}

#[test]
fn enforces_node_limit() {
    let view = Element::new("div")
        .child(Element::new("span"))
        .child(Element::new("span"));

    let result = render_with_limits(&view, RenderLimits::new(1024, 10, 2));

    assert_eq!(result, Err(RenderError::NodeLimitExceeded { limit: 2 }));
}

#[test]
fn accepts_exact_limits() {
    let view = Element::new("p").text("ok");

    let result = render_with_limits(&view, RenderLimits::new(9, 1, 2));

    assert_eq!(result, Ok("<p>ok</p>".to_owned()));
}

#[test]
fn counts_for_and_text_nodes() {
    let view = For::new(["a", "b"], |value| Element::new("li").text(*value));

    let result = render_with_limits(&view, RenderLimits::new(1024, 10, 4));

    assert_eq!(result, Err(RenderError::NodeLimitExceeded { limit: 4 }));
}

#[test]
fn enforces_limits_for_document() {
    let document = Document::new("Title").body_child(Element::new("p").text("content"));

    let result = document.render_with_limits(RenderLimits::new(12, 10, 100));

    assert!(matches!(
        result,
        Err(RenderError::ByteLimitExceeded { limit: 12, .. })
    ));
}

#[test]
fn writes_with_limits_to_writer() {
    let view = Element::new("p").text("ok");
    let mut output = String::new();

    let result = render_with_limits_to_writer(&view, RenderLimits::new(9, 1, 2), &mut output);

    assert_eq!(result, Ok(()));
    assert_eq!(output, "<p>ok</p>");
}

#[test]
fn rejects_invalid_tag_names() {
    let view = Element::new("div><script");

    let result = render_with_limits(&view, RenderLimits::unlimited());

    assert!(matches!(result, Err(RenderError::InvalidTagName { .. })));
}

#[test]
fn rejects_invalid_attribute_names() {
    let view = Element::new("div").attr("x onmouseover", "alert(1)");

    let result = render_with_limits(&view, RenderLimits::unlimited());

    assert!(matches!(
        result,
        Err(RenderError::InvalidAttributeName { .. })
    ));
}

#[test]
fn escapes_hostile_text_and_attributes() {
    let hostile = "\"><img src=x onerror=alert(1)>";
    let view = Element::new("div")
        .attr("data-value", hostile)
        .text(hostile);

    let html = view.render_to_string();

    assert!(!html.contains("<img"));
    assert!(html.contains("&lt;img"));
    assert!(html.contains("&quot;&gt;"));
}

#[test]
fn escapes_hostile_document_title() {
    let document = Document::new("</title><script>alert(1)</script>");

    let html = document.render_to_string();

    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;/title&gt;"));
}
