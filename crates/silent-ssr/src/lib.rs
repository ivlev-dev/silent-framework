#![forbid(unsafe_code)]

mod component;
mod document;
mod element;
mod error;
mod escape;
#[cfg(feature = "js-engine")]
mod js;
mod render;
mod view;

pub use component::{Component, For, If, KeyedFor, Match};
pub use document::{Document, Head};
pub use element::{AttrValue, Element, IntoClass, IntoStyle};
pub use error::RenderError;
pub use escape::{escape_html, escape_html_into};
#[cfg(feature = "js-engine")]
pub use js::{JsError, JsLimits, JsRenderer};
pub use render::{render_with_limits, render_with_limits_to_writer, RenderContext, RenderLimits};
pub use view::{Fragment, Raw, Text, TrustedHtml, View, ViewExt};

pub type Html = Element;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
