use std::fmt;

use crate::error::RenderError;
use crate::view::View;

const DEFAULT_MAX_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_MAX_DEPTH: usize = 256;
const DEFAULT_MAX_NODES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderLimits {
    pub max_bytes: usize,
    pub max_depth: usize,
    pub max_nodes: usize,
}

impl RenderLimits {
    pub const UNLIMITED: Self = Self {
        max_bytes: usize::MAX,
        max_depth: usize::MAX,
        max_nodes: usize::MAX,
    };

    pub fn new(max_bytes: usize, max_depth: usize, max_nodes: usize) -> Self {
        Self {
            max_bytes,
            max_depth,
            max_nodes,
        }
    }

    pub fn unlimited() -> Self {
        Self::UNLIMITED
    }

    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    pub fn with_max_nodes(mut self, max_nodes: usize) -> Self {
        self.max_nodes = max_nodes;
        self
    }
}

impl Default for RenderLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_BYTES,
            max_depth: DEFAULT_MAX_DEPTH,
            max_nodes: DEFAULT_MAX_NODES,
        }
    }
}

pub struct RenderContext<'a> {
    out: &'a mut String,
    limits: RenderLimits,
    depth: usize,
    nodes: usize,
    html: bool,
    raw_text: bool,
}

impl<'a> RenderContext<'a> {
    pub fn new(out: &'a mut String, limits: RenderLimits) -> Self {
        Self {
            out,
            limits,
            depth: 0,
            nodes: 0,
            html: true,
            raw_text: false,
        }
    }

    pub fn limits(&self) -> RenderLimits {
        self.limits
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    pub fn nodes(&self) -> usize {
        self.nodes
    }

    pub fn bytes_written(&self) -> usize {
        self.out.len()
    }

    pub fn in_html(&self) -> bool {
        self.html
    }

    pub fn in_raw_text(&self) -> bool {
        self.raw_text
    }

    pub fn write_str(&mut self, value: &str) -> Result<(), RenderError> {
        let written = self.out.len();
        let next = written
            .checked_add(value.len())
            .ok_or(RenderError::ByteLimitExceeded {
                limit: self.limits.max_bytes,
                written,
            })?;
        if next > self.limits.max_bytes {
            return Err(RenderError::ByteLimitExceeded {
                limit: self.limits.max_bytes,
                written,
            });
        }
        self.out.push_str(value);
        Ok(())
    }

    pub fn write_char(&mut self, value: char) -> Result<(), RenderError> {
        let mut buffer = [0; 4];
        self.write_str(value.encode_utf8(&mut buffer))
    }

    pub fn write_escaped(&mut self, value: &str) -> Result<(), RenderError> {
        let mut start = 0;
        for (index, character) in value.char_indices() {
            let replacement = match character {
                '&' => "&amp;",
                '<' => "&lt;",
                '>' => "&gt;",
                '"' => "&quot;",
                '\'' => "&#39;",
                _ => continue,
            };
            if start < index {
                self.write_str(&value[start..index])?;
            }
            self.write_str(replacement)?;
            start = index + character.len_utf8();
        }
        if start < value.len() {
            self.write_str(&value[start..])?;
        }
        Ok(())
    }

    pub fn leaf(&mut self) -> Result<(), RenderError> {
        self.count_node()
    }

    pub fn node<T>(
        &mut self,
        render: impl FnOnce(&mut Self) -> Result<T, RenderError>,
    ) -> Result<T, RenderError> {
        self.count_node()?;
        if self.depth >= self.limits.max_depth {
            return Err(RenderError::DepthLimitExceeded {
                limit: self.limits.max_depth,
            });
        }
        self.depth += 1;
        let result = render(self);
        self.depth -= 1;
        result
    }

    pub(crate) fn set_html(&mut self, html: bool) -> bool {
        std::mem::replace(&mut self.html, html)
    }

    pub(crate) fn set_raw_text(&mut self, raw_text: bool) -> bool {
        std::mem::replace(&mut self.raw_text, raw_text)
    }

    fn count_node(&mut self) -> Result<(), RenderError> {
        let next = self
            .nodes
            .checked_add(1)
            .ok_or(RenderError::NodeLimitExceeded {
                limit: self.limits.max_nodes,
            })?;
        if next > self.limits.max_nodes {
            return Err(RenderError::NodeLimitExceeded {
                limit: self.limits.max_nodes,
            });
        }
        self.nodes = next;
        Ok(())
    }
}

pub fn render_with_limits<V>(view: &V, limits: RenderLimits) -> Result<String, RenderError>
where
    V: View + ?Sized,
{
    let mut output = String::new();
    let mut context = RenderContext::new(&mut output, limits);
    view.render_with(&mut context)?;
    Ok(output)
}

pub fn render_with_limits_to_writer<V, W>(
    view: &V,
    limits: RenderLimits,
    writer: &mut W,
) -> Result<(), RenderError>
where
    V: View + ?Sized,
    W: fmt::Write,
{
    let html = render_with_limits(view, limits)?;
    writer.write_str(&html)?;
    Ok(())
}
