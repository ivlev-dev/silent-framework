use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use serde::Serialize;

use crate::js::{JsError, JsLimits, RenderChunk};
use crate::manifest::HydrationManifest;
use crate::tsx::{RenderedPage, TsxBundle, TsxError, TsxOptions, TsxProject};

pub const DEFAULT_CHUNK_BYTES: usize = 8 * 1024;

static NEXT_ENGINE_ID: AtomicU64 = AtomicU64::new(1);

struct EngineShared {
    id: u64,
    project: Arc<TsxProject>,
}

struct CacheEntry {
    bundle: TsxBundle,
    owner: Weak<EngineShared>,
}

thread_local! {
    static CACHE: RefCell<HashMap<u64, CacheEntry>> = RefCell::new(HashMap::new());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SsrErrorKind {
    BadRequest,
    Timeout,
    Unavailable,
    Engine,
}

impl SsrErrorKind {
    pub fn status_code(self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::Timeout => 504,
            Self::Unavailable => 503,
            Self::Engine => 500,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad request",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::Engine => "engine",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsrError {
    kind: SsrErrorKind,
    message: String,
}

impl SsrError {
    pub fn new(kind: SsrErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(SsrErrorKind::BadRequest, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(SsrErrorKind::Timeout, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(SsrErrorKind::Unavailable, message)
    }

    pub fn engine(message: impl Into<String>) -> Self {
        Self::new(SsrErrorKind::Engine, message)
    }

    pub fn kind(&self) -> SsrErrorKind {
        self.kind
    }

    pub fn status_code(&self) -> u16 {
        self.kind.status_code()
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for SsrError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.kind.as_str(), self.message)
    }
}

impl std::error::Error for SsrError {}

impl From<JsError> for SsrError {
    fn from(error: JsError) -> Self {
        let kind = match error {
            JsError::InvalidProps { .. } | JsError::PropsLimitExceeded { .. } => {
                SsrErrorKind::BadRequest
            }
            JsError::Timeout { .. } => SsrErrorKind::Timeout,
            JsError::MemoryLimit { .. }
            | JsError::OutputLimitExceeded { .. }
            | JsError::SourceLimitExceeded { .. } => SsrErrorKind::Unavailable,
            _ => SsrErrorKind::Engine,
        };
        Self::new(kind, error.to_string())
    }
}

impl From<TsxError> for SsrError {
    fn from(error: TsxError) -> Self {
        match error {
            TsxError::Js(error) => Self::from(error),
            TsxError::State(message) => {
                Self::bad_request(format!("invalid hydration state json: {message}"))
            }
            other => Self::engine(other.to_string()),
        }
    }
}

impl From<serde_json::Error> for SsrError {
    fn from(error: serde_json::Error) -> Self {
        Self::bad_request(format!("invalid props json: {error}"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SsrOptions {
    manifest: Option<HydrationManifest>,
    chunk_size: Option<usize>,
}

impl SsrOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_manifest(mut self, manifest: HydrationManifest) -> Self {
        self.manifest = Some(manifest);
        self
    }

    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = Some(chunk_size.max(1));
        self
    }

    pub fn manifest(&self) -> Option<&HydrationManifest> {
        self.manifest.as_ref()
    }

    pub fn chunk_size(&self) -> usize {
        self.chunk_size.unwrap_or(DEFAULT_CHUNK_BYTES)
    }
}

/// Worker-affine SSR engine.
///
/// `SsrEngine` itself is `Clone + Send + Sync` and holds only the immutable
/// project plus options. The QuickJS isolate is `!Send`, so a compiled bundle
/// is cached in a thread-local slot keyed by the engine id: every worker thread
/// compiles the project lazily on its first render and reuses the isolate for
/// all subsequent requests handled by that thread.
#[derive(Clone)]
pub struct SsrEngine {
    shared: Arc<EngineShared>,
    limits: Option<JsLimits>,
    options: Option<TsxOptions>,
    ssr_options: SsrOptions,
}

impl fmt::Debug for SsrEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SsrEngine")
            .field("id", &self.shared.id)
            .field("entry", &self.shared.project.entry())
            .field("limits", &self.limits())
            .field("options", &self.options())
            .field("manifest", &self.ssr_options.manifest())
            .finish()
    }
}

impl SsrEngine {
    pub fn new(project: Arc<TsxProject>) -> Self {
        Self {
            shared: Arc::new(EngineShared {
                id: NEXT_ENGINE_ID.fetch_add(1, Ordering::Relaxed),
                project,
            }),
            limits: None,
            options: None,
            ssr_options: SsrOptions::new(),
        }
    }

    pub fn from_project(project: TsxProject) -> Self {
        Self::new(Arc::new(project))
    }

    pub fn with_limits(mut self, limits: JsLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    pub fn with_options(mut self, options: TsxOptions) -> Self {
        self.options = Some(options);
        self
    }

    pub fn with_ssr_options(mut self, options: SsrOptions) -> Self {
        self.ssr_options = options;
        self
    }

    pub fn with_manifest(mut self, manifest: HydrationManifest) -> Self {
        self.ssr_options = self.ssr_options.with_manifest(manifest);
        self
    }

    pub fn manifest(&self) -> Option<&HydrationManifest> {
        self.ssr_options.manifest()
    }

    pub fn id(&self) -> u64 {
        self.shared.id
    }

    pub fn project(&self) -> &TsxProject {
        &self.shared.project
    }

    pub fn limits(&self) -> JsLimits {
        self.limits.unwrap_or_else(|| self.shared.project.limits())
    }

    pub fn options(&self) -> &TsxOptions {
        match &self.options {
            Some(options) => options,
            None => self.shared.project.options(),
        }
    }

    pub fn is_warm(&self) -> bool {
        let id = self.shared.id;
        CACHE.with(|cache| {
            cache
                .try_borrow()
                .map(|cache| {
                    cache
                        .get(&id)
                        .is_some_and(|entry| entry.owner.strong_count() > 0)
                })
                .unwrap_or(false)
        })
    }

    pub fn prewarm(&self) -> Result<(), SsrError> {
        self.with_bundle(|_| Ok(()))
    }

    pub fn render(
        &self,
        function: &str,
        props_json: &str,
        state_json: &str,
    ) -> Result<RenderedPage, SsrError> {
        let page = self.with_bundle(|bundle| {
            bundle
                .render_page(function, props_json, state_json)
                .map_err(SsrError::from)
        })?;
        Ok(match self.ssr_options.manifest() {
            Some(manifest) => page.with_manifest(manifest.clone()),
            None => page,
        })
    }

    pub fn render_export(
        &self,
        props_json: &str,
        state_json: &str,
    ) -> Result<RenderedPage, SsrError> {
        let export = self.options().component_export().to_owned();
        self.render(&export, props_json, state_json)
    }

    pub fn render_typed<T: Serialize + ?Sized>(
        &self,
        function: &str,
        props: &T,
        state_json: &str,
    ) -> Result<RenderedPage, SsrError> {
        let props_json = serde_json::to_string(props)?;
        self.render(function, &props_json, state_json)
    }

    pub fn render_export_typed<T: Serialize + ?Sized>(
        &self,
        props: &T,
        state_json: &str,
    ) -> Result<RenderedPage, SsrError> {
        let export = self.options().component_export().to_owned();
        self.render_typed(&export, props, state_json)
    }

    pub fn render_to_writer<W: fmt::Write + ?Sized>(
        &self,
        function: &str,
        props_json: &str,
        state_json: &str,
        writer: &mut W,
    ) -> Result<(), SsrError> {
        let page = self.render(function, props_json, state_json)?;
        let result = if page.manifest().is_some() && !page.resource_tags().is_empty() {
            writer.write_str(&page.html_with_resource_tags())
        } else {
            writer.write_str(page.html())
        };
        result
            .and_then(|()| writer.write_str(&page.state_script(None)))
            .map_err(|_| SsrError::engine("ssr output writer failed"))
    }

    pub fn render_to_chunks<F>(
        &self,
        function: &str,
        props_json: &str,
        state_json: &str,
        on_chunk: F,
    ) -> Result<(), SsrError>
    where
        F: FnMut(RenderChunk<'_>) -> Result<(), SsrError>,
    {
        let page = self.render(function, props_json, state_json)?;
        emit_chunks(&page, self.ssr_options.chunk_size(), on_chunk)
    }

    pub fn render_export_to_chunks<F>(
        &self,
        props_json: &str,
        state_json: &str,
        on_chunk: F,
    ) -> Result<(), SsrError>
    where
        F: FnMut(RenderChunk<'_>) -> Result<(), SsrError>,
    {
        let export = self.options().component_export().to_owned();
        self.render_to_chunks(&export, props_json, state_json, on_chunk)
    }

    fn compile(&self) -> Result<TsxBundle, SsrError> {
        let mut project = (*self.shared.project).clone();
        if let Some(limits) = self.limits {
            project = project.with_limits(limits);
        }
        if let Some(options) = &self.options {
            project = project.with_options(options.clone());
        }
        project.compile().map_err(SsrError::from)
    }

    fn with_bundle<R>(
        &self,
        job: impl FnOnce(&mut TsxBundle) -> Result<R, SsrError>,
    ) -> Result<R, SsrError> {
        let id = self.shared.id;
        CACHE.with(|cache| {
            let mut cache = cache
                .try_borrow_mut()
                .map_err(|_| SsrError::engine("ssr engine cache is busy"))?;
            let live = cache
                .get(&id)
                .is_some_and(|entry| entry.owner.strong_count() > 0);
            if !live {
                cache.retain(|_, entry| entry.owner.strong_count() > 0);
                let bundle = self.compile()?;
                cache.insert(
                    id,
                    CacheEntry {
                        bundle,
                        owner: Arc::downgrade(&self.shared),
                    },
                );
            }
            let entry = cache
                .get_mut(&id)
                .ok_or_else(|| SsrError::engine("ssr engine cache entry is missing"))?;
            job(&mut entry.bundle)
        })
    }
}

fn emit_chunks<F>(page: &RenderedPage, chunk_size: usize, mut on_chunk: F) -> Result<(), SsrError>
where
    F: FnMut(RenderChunk<'_>) -> Result<(), SsrError>,
{
    let html = page.html();
    let chunk_size = chunk_size.max(1);
    let mut start = 0;
    while start < html.len() {
        let mut end = start.saturating_add(chunk_size).min(html.len());
        while end > start && !html.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end = start
                + html[start..]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(0);
        }
        on_chunk(RenderChunk::new(&html[start..end], false))?;
        start = end;
    }
    on_chunk(RenderChunk::new(&page.script_tags(None), true))
}
