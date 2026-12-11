use std::collections::BTreeMap;

use silent_ssr::{escape_html, Element, Raw, TrustedHtml, View};

#[test]
fn escapes_all_five_characters() {
    assert_eq!(escape_html("&<>\"'"), "&amp;&lt;&gt;&quot;&#39;");
    assert_eq!(escape_html("plain text"), "plain text");
}

#[test]
fn escapes_text_and_attributes() {
    let html = Element::new("a")
        .attr("href", "\" onmouseover=\"alert(1)")
        .attr("title", "it's <b>")
        .text("<script>alert('x') & \"y\"</script>")
        .render_to_string();

    assert_eq!(
        html,
        "<a href=\"&quot; onmouseover=&quot;alert(1)\" title=\"it&#39;s &lt;b&gt;\">&lt;script&gt;alert(&#39;x&#39;) &amp; &quot;y&quot;&lt;/script&gt;</a>"
    );
}

#[test]
fn renders_nested_elements() {
    let html = Element::new("ul")
        .attr("class", "list")
        .child(
            Element::new("li")
                .child(Element::new("b").text("one"))
                .child(Element::new("span").text(" more")),
        )
        .child(Element::new("li").text("two"))
        .render_to_string();

    assert_eq!(
        html,
        "<ul class=\"list\"><li><b>one</b><span> more</span></li><li>two</li></ul>"
    );
}

#[test]
fn renders_canonical_void_elements() {
    assert_eq!(Element::new("br").render_to_string(), "<br>");
    assert_eq!(
        Element::new("input")
            .attr("type", "checkbox")
            .attr("checked", true)
            .render_to_string(),
        "<input type=\"checkbox\" checked>"
    );
    assert_eq!(
        Element::new("img")
            .attr("src", "/logo.png")
            .text("ignored")
            .render_to_string(),
        "<img src=\"/logo.png\">"
    );
    assert_eq!(Element::new("div").render_to_string(), "<div></div>");
}

#[test]
fn renders_boolean_attributes() {
    let html = Element::new("button")
        .attr("disabled", true)
        .attr("aria-pressed", false)
        .attr("data-count", 0)
        .render_to_string();

    assert_eq!(html, "<button disabled data-count=\"0\"></button>");
}

#[test]
fn merges_class_helpers() {
    let mut flags = BTreeMap::new();
    flags.insert("primary", true);
    flags.insert("hidden", false);

    let html = Element::new("button")
        .class(["btn", "large"])
        .class(flags)
        .class(("active", true))
        .class_if("disabled", false)
        .class_if("wide", true)
        .render_to_string();

    assert_eq!(
        html,
        "<button class=\"btn large primary active wide\"></button>"
    );
}

#[test]
fn merges_style_helpers() {
    let html = Element::new("div")
        .style("color:red;")
        .style([("display", "block"), ("margin", "0")])
        .style_if("opacity", "0.5", true)
        .style_if("visibility", "hidden", false)
        .render_to_string();

    assert_eq!(
        html,
        "<div style=\"color:red;display:block;margin:0;opacity:0.5\"></div>"
    );
}

#[test]
fn renders_raw_markup_only_when_explicit() {
    assert_eq!(
        Element::new("div").raw("<b>bold</b>").render_to_string(),
        "<div><b>bold</b></div>"
    );
    assert_eq!(
        Element::new("div")
            .child(Raw::from(TrustedHtml::new("<i>trusted</i>")))
            .render_to_string(),
        "<div><i>trusted</i></div>"
    );
    assert_eq!(
        Element::new("div")
            .text("<b>escaped</b>")
            .render_to_string(),
        "<div>&lt;b&gt;escaped&lt;/b&gt;</div>"
    );
}

#[test]
fn renders_raw_text_elements() {
    let script = "if (a < b && c > d) { console.log(\"<x>\"); }";
    assert_eq!(
        Element::new("script").text(script).render_to_string(),
        format!("<script>{script}</script>")
    );

    let css = "a > b { content: \"<x>\"; }";
    assert_eq!(
        Element::new("style").text(css).render_to_string(),
        format!("<style>{css}</style>")
    );
}

#[test]
fn renders_svg_without_html_void_rules() {
    let html = Element::new("svg")
        .attr("viewBox", "0 0 10 10")
        .child(
            Element::new("circle")
                .attr("cx", 5)
                .attr("cy", 5)
                .attr("r", 4),
        )
        .child(Element::new("image").attr("href", "/x.png"))
        .render_to_string();

    assert_eq!(
        html,
        "<svg viewBox=\"0 0 10 10\"><circle cx=\"5\" cy=\"5\" r=\"4\"></circle><image href=\"/x.png\"></image></svg>"
    );
}

#[test]
fn keeps_first_attribute_position_when_overwritten() {
    let html = Element::new("div")
        .attr("id", "first")
        .attr("title", "t")
        .attr("id", "second")
        .render_to_string();

    assert_eq!(html, "<div id=\"second\" title=\"t\"></div>");
}
