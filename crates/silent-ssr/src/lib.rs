#![forbid(unsafe_code)]

mod component;
mod document;
mod element;
#[cfg(feature = "tsx")]
mod engine;
mod error;
mod escape;
#[cfg(feature = "js-engine")]
mod js;
mod render;
#[cfg(feature = "tsx")]
pub mod tsx;
mod view;

pub use component::{Component, For, If, KeyedFor, Match};
pub use document::{Document, Head};
pub use element::{AttrValue, Element, IntoClass, IntoStyle};
#[cfg(feature = "tsx")]
pub use engine::{SsrEngine, SsrError, SsrErrorKind};
pub use error::RenderError;
pub use escape::{escape_html, escape_html_into};
#[cfg(feature = "js-engine")]
pub use js::{
    escape_json_for_script, hydration_script, JsBundle, JsBundlePool, JsBundlePoolConfig, JsError,
    JsLimits, JsPoolLease, JsRenderer, RenderChunk, StatePolicy,
};
pub use render::{render_with_limits, render_with_limits_to_writer, RenderContext, RenderLimits};
#[cfg(feature = "tsx")]
pub use tsx::{
    RenderedPage, TsxBundle, TsxError, TsxOptions, TsxProject, TsxProjectBuilder, TsxRenderer,
    SILENT_SSR_RUNTIME,
};
pub use view::{Fragment, Raw, Text, TrustedHtml, View, ViewExt};

pub type Html = Element;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
