use std::fmt;
use std::sync::Arc;

use crate::error::RenderError;
use crate::render::{
    render_with_limits, render_with_limits_to_chunks, render_with_limits_to_writer, RenderContext,
    RenderLimits,
};

pub trait View {
    fn render(&self, out: &mut String);

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.node(|context| {
            let mut buffer = String::new();
            self.render(&mut buffer);
            context.write_str(&buffer)
        })
    }

    fn render_to_string(&self) -> String {
        let mut output = String::new();
        self.render(&mut output);
        output
    }
}

pub trait ViewExt: View {
    fn render_to_writer<W: fmt::Write>(&self, writer: &mut W) -> fmt::Result {
        render_with_limits_to_writer(self, RenderLimits::unlimited(), writer)
            .map_err(|_| fmt::Error)
    }

    fn render_with_limits(&self, limits: RenderLimits) -> Result<String, RenderError> {
        render_with_limits(self, limits)
    }

    fn render_with_limits_to_chunks<F>(
        &self,
        limits: RenderLimits,
        chunk_bytes: usize,
        on_chunk: F,
    ) -> Result<(), RenderError>
    where
        F: FnMut(&str) -> Result<(), RenderError>,
    {
        render_with_limits_to_chunks(self, limits, chunk_bytes, on_chunk)
    }
}

impl<T: View + ?Sized> ViewExt for T {}

pub(crate) fn render_unlimited<V: View + ?Sized>(view: &V, out: &mut String) {
    let mut context = RenderContext::new(out, RenderLimits::unlimited());
    let _ = view.render_with(&mut context);
}

fn render_text(value: &str, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
    context.leaf()?;
    if context.in_raw_text() {
        context.write_str(value)
    } else {
        context.write_escaped(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Text(String);

impl Text {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl View for Text {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        render_text(&self.0, context)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustedHtml(String);

impl TrustedHtml {
    pub fn new(html: impl Into<String>) -> Self {
        Self(html.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Raw(String);

impl Raw {
    pub fn new(html: impl Into<String>) -> Self {
        Self(html.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<TrustedHtml> for Raw {
    fn from(value: TrustedHtml) -> Self {
        Self(value.0)
    }
}

impl View for Raw {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.leaf()?;
        context.write_str(&self.0)
    }
}

#[derive(Clone, Default)]
pub struct Fragment {
    children: Vec<Arc<dyn View>>,
}

impl Fragment {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn child(mut self, child: impl View + 'static) -> Self {
        self.children.push(Arc::new(child));
        self
    }

    pub fn children<I>(mut self, children: I) -> Self
    where
        I: IntoIterator,
        I::Item: View + 'static,
    {
        for child in children {
            self.children.push(Arc::new(child));
        }
        self
    }

    pub fn push(&mut self, child: impl View + 'static) {
        self.children.push(Arc::new(child));
    }
}

impl View for Fragment {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.node(|context| {
            for child in &self.children {
                child.render_with(context)?;
            }
            Ok(())
        })
    }
}

impl View for str {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        render_text(self, context)
    }
}

impl View for String {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        render_text(self, context)
    }
}

impl View for &str {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        render_text(self, context)
    }
}

impl View for () {
    fn render(&self, _out: &mut String) {}

    fn render_with(&self, _context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        Ok(())
    }
}

impl<V: View> View for Option<V> {
    fn render(&self, out: &mut String) {
        if let Some(value) = self {
            value.render(out);
        }
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        match self {
            Some(value) => value.render_with(context),
            None => Ok(()),
        }
    }
}

impl View for Box<dyn View> {
    fn render(&self, out: &mut String) {
        (**self).render(out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        (**self).render_with(context)
    }
}

impl View for Arc<dyn View> {
    fn render(&self, out: &mut String) {
        (**self).render(out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        (**self).render_with(context)
    }
}
