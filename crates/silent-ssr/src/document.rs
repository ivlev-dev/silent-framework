use std::fmt;
use std::sync::Arc;

use crate::element::Element;
use crate::error::RenderError;
use crate::render::{
    render_with_limits, render_with_limits_to_writer, RenderContext, RenderLimits,
};
use crate::view::{render_unlimited, Raw, View};

#[derive(Clone, Default)]
pub struct Head {
    entries: Vec<Arc<dyn View>>,
}

impl Head {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(mut self, view: impl View + 'static) -> Self {
        self.entries.push(Arc::new(view));
        self
    }

    pub fn meta(self, name: impl Into<String>, content: impl Into<String>) -> Self {
        self.push(
            Element::new("meta")
                .attr("name", name.into())
                .attr("content", content.into()),
        )
    }

    pub fn meta_charset(self, charset: impl Into<String>) -> Self {
        self.push(Element::new("meta").attr("charset", charset.into()))
    }

    pub fn meta_property(self, property: impl Into<String>, content: impl Into<String>) -> Self {
        self.push(
            Element::new("meta")
                .attr("property", property.into())
                .attr("content", content.into()),
        )
    }

    pub fn meta_http_equiv(
        self,
        http_equiv: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        self.push(
            Element::new("meta")
                .attr("http-equiv", http_equiv.into())
                .attr("content", content.into()),
        )
    }

    pub fn link(self, rel: impl Into<String>, href: impl Into<String>) -> Self {
        self.push(
            Element::new("link")
                .attr("rel", rel.into())
                .attr("href", href.into()),
        )
    }

    pub fn stylesheet(self, href: impl Into<String>) -> Self {
        self.link("stylesheet", href)
    }

    pub fn style(self, css: impl Into<String>) -> Self {
        self.push(Element::new("style").raw(css))
    }

    pub fn raw(self, html: impl Into<String>) -> Self {
        self.push(Raw::new(html))
    }

    pub fn element(self, element: Element) -> Self {
        self.push(element)
    }
}

impl View for Head {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.node(|context| {
            for entry in &self.entries {
                entry.render_with(context)?;
            }
            Ok(())
        })
    }
}

#[derive(Clone)]
pub struct Document {
    pub title: String,
    pub head: Head,
    pub body: Element,
}

impl Document {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            head: Head::new(),
            body: Element::new("body"),
        }
    }

    pub fn head(mut self, head: Head) -> Self {
        self.head = head;
        self
    }

    pub fn body(mut self, body: Element) -> Self {
        self.body = if body.tag().eq_ignore_ascii_case("body") {
            body
        } else {
            Element::new("body").child(body)
        };
        self
    }

    pub fn body_child(mut self, child: impl View + 'static) -> Self {
        self.body = self.body.child(child);
        self
    }

    pub fn render_to_string(&self) -> String {
        View::render_to_string(self)
    }

    pub fn render_to_writer<W: fmt::Write>(&self, writer: &mut W) -> fmt::Result {
        render_with_limits_to_writer(self, RenderLimits::unlimited(), writer)
            .map_err(|_| fmt::Error)
    }

    pub fn render_with_limits(&self, limits: RenderLimits) -> Result<String, RenderError> {
        render_with_limits(self, limits)
    }
}

impl View for Document {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.node(|context| {
            context.write_str("<!doctype html><html><head><title>")?;
            context.write_escaped(&self.title)?;
            context.write_str("</title>")?;
            self.head.render_with(context)?;
            context.write_str("</head>")?;
            self.body.render_with(context)?;
            context.write_str("</html>")
        })
    }
}
