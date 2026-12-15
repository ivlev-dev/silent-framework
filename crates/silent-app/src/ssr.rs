use std::io;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use silent_http::{BodyStream, Headers, Method, StatusCode};
use silent_httpd::Response;
use silent_ssr::{escape_html, HydrationManifest, SsrEngine, SsrError, SsrErrorKind};

use crate::app::App;
use crate::context::RequestContext;
use crate::error::AppError;
use crate::handler::{BoxFuture, Handler};
use crate::response::IntoResponse;

const CONTENT_TYPE: &str = "text/html; charset=utf-8";
const STATE_SCRIPT_PREFIX: &str = "<script>globalThis.";
const DEFAULT_CHUNK_BYTES: usize = 8 * 1024;

type PropsFn =
    dyn Fn(&RequestContext) -> Result<(String, String), AppError> + Send + Sync + 'static;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SsrOptions {
    csp_nonce: Option<String>,
    manifest: Option<HydrationManifest>,
    chunk_size: Option<usize>,
}

impl SsrOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_csp_nonce(mut self, nonce: impl Into<String>) -> Self {
        self.csp_nonce = Some(nonce.into());
        self
    }

    pub fn with_manifest(mut self, manifest: HydrationManifest) -> Self {
        self.manifest = Some(manifest);
        self
    }

    pub fn with_chunk_size(mut self, chunk_size: usize) -> Self {
        self.chunk_size = Some(chunk_size.max(1));
        self
    }

    pub fn csp_nonce(&self) -> Option<&str> {
        self.csp_nonce.as_deref()
    }

    pub fn manifest(&self) -> Option<&HydrationManifest> {
        self.manifest.as_ref()
    }

    pub fn chunk_size(&self) -> usize {
        self.chunk_size.unwrap_or(DEFAULT_CHUNK_BYTES)
    }

    fn apply_nonce(&self, script: &str) -> String {
        match self.csp_nonce.as_deref() {
            Some(nonce) if !nonce.is_empty() => match script.find(STATE_SCRIPT_PREFIX) {
                Some(index) => {
                    let mut output = String::with_capacity(script.len() + nonce.len() + 16);
                    output.push_str(&script[..index]);
                    output.push_str("<script nonce=\"");
                    output.push_str(&escape_html(nonce));
                    output.push_str("\">globalThis.");
                    output.push_str(&script[index + STATE_SCRIPT_PREFIX.len()..]);
                    output
                }
                None => script.to_owned(),
            },
            _ => script.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsrPage {
    html: String,
    hydration_script: String,
}

impl SsrPage {
    pub fn html(&self) -> &str {
        &self.html
    }

    pub fn hydration_script(&self) -> &str {
        &self.hydration_script
    }

    pub fn into_parts(self) -> (String, String) {
        (self.html, self.hydration_script)
    }

    pub fn into_html(self) -> String {
        let mut output = String::with_capacity(self.html.len() + self.hydration_script.len());
        output.push_str(&self.html);
        output.push_str(&self.hydration_script);
        output
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SsrMode {
    Buffered,
    Streaming,
}

#[derive(Clone)]
pub struct Ssr {
    engine: SsrEngine,
    props: Arc<PropsFn>,
    options: SsrOptions,
    mode: SsrMode,
}

impl Ssr {
    pub fn new<P>(engine: SsrEngine, props: P) -> Self
    where
        P: Fn(&RequestContext) -> Result<(String, String), AppError> + Send + Sync + 'static,
    {
        Self {
            engine,
            props: Arc::new(props),
            options: SsrOptions::new(),
            mode: SsrMode::Buffered,
        }
    }

    pub fn stream<P>(engine: SsrEngine, props: P) -> Self
    where
        P: Fn(&RequestContext) -> Result<(String, String), AppError> + Send + Sync + 'static,
    {
        Self {
            mode: SsrMode::Streaming,
            ..Self::new(engine, props)
        }
    }

    pub fn with_options(mut self, options: SsrOptions) -> Self {
        self.options = options;
        self
    }

    pub fn with_manifest(mut self, manifest: HydrationManifest) -> Self {
        self.options = self.options.with_manifest(manifest);
        self
    }

    pub fn engine(&self) -> &SsrEngine {
        &self.engine
    }

    pub fn manifest(&self) -> Option<&HydrationManifest> {
        self.options.manifest()
    }

    pub fn render_page(&self, ctx: &RequestContext) -> Result<SsrPage, AppError> {
        let (props_json, state_json) = (self.props)(ctx)?;
        let page = self
            .engine
            .render_export(&props_json, &state_json)
            .map_err(ssr_error)?;
        let page = match self.options.manifest() {
            Some(manifest) => page.with_manifest(manifest.clone()),
            None => page,
        };
        Ok(SsrPage {
            html: page.html_with_resource_tags(),
            hydration_script: page.state_script(self.options.csp_nonce()),
        })
    }

    pub fn render_chunks(&self, ctx: &RequestContext) -> Result<Vec<Bytes>, AppError> {
        Ok(self.prepare_stream(ctx)?.into_chunks())
    }

    fn prepare_stream(&self, ctx: &RequestContext) -> Result<SsrStreamParts, AppError> {
        let (props_json, state_json) = (self.props)(ctx)?;
        let page = self
            .engine
            .render_export(&props_json, &state_json)
            .map_err(ssr_error)?;
        let engine_script = page.script_tags(None);
        let script = match self.options.manifest() {
            Some(manifest) => manifest.script_tags(&state_json, self.options.csp_nonce()),
            None => self.options.apply_nonce(&engine_script),
        };
        let (html, _) = page.into_parts();
        Ok(SsrStreamParts {
            html,
            script,
            chunk_size: self.options.chunk_size(),
        })
    }

    pub fn respond(&self, ctx: &RequestContext) -> Response {
        if ctx.method() == &Method::Head {
            return Response::empty(StatusCode::OK).header("content-type", CONTENT_TYPE);
        }
        match self.mode {
            SsrMode::Buffered => match self.render_page(ctx) {
                Ok(page) => Response::html(page.into_html()),
                Err(error) => error.into_response(),
            },
            SsrMode::Streaming => match self.prepare_stream(ctx) {
                Ok(parts) => {
                    let mut headers = Headers::new();
                    let _ = headers.append_static("content-type", CONTENT_TYPE);
                    Response::stream(StatusCode::OK, headers, parts.into_body())
                }
                Err(error) => error.into_response(),
            },
        }
    }
}

struct SsrStreamParts {
    html: String,
    script: String,
    chunk_size: usize,
}

impl SsrStreamParts {
    fn into_chunks(self) -> Vec<Bytes> {
        let chunk_size = self.chunk_size.max(1);
        let mut chunks = Vec::new();
        let mut start = 0;
        while start < self.html.len() {
            let end = next_chunk_end(&self.html, start, chunk_size);
            chunks.push(Bytes::copy_from_slice(&self.html.as_bytes()[start..end]));
            start = end;
        }
        chunks.push(Bytes::from(self.script));
        chunks
    }

    fn into_body(self) -> SsrStreamBody {
        SsrStreamBody {
            html: self.html,
            offset: 0,
            chunk_size: self.chunk_size.max(1),
            tail: Some(self.script),
        }
    }
}

struct SsrStreamBody {
    html: String,
    offset: usize,
    chunk_size: usize,
    tail: Option<String>,
}

impl BodyStream for SsrStreamBody {
    fn poll_next(&mut self, _cx: &mut Context<'_>) -> Poll<Option<io::Result<Bytes>>> {
        if self.offset < self.html.len() {
            let end = next_chunk_end(&self.html, self.offset, self.chunk_size);
            let chunk = Bytes::copy_from_slice(&self.html.as_bytes()[self.offset..end]);
            self.offset = end;
            return Poll::Ready(Some(Ok(chunk)));
        }
        if let Some(tail) = self.tail.take() {
            return Poll::Ready(Some(Ok(Bytes::from(tail))));
        }
        Poll::Ready(None)
    }
}

fn next_chunk_end(html: &str, start: usize, chunk_size: usize) -> usize {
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
    end
}

impl Handler for Ssr {
    fn call(&self, ctx: RequestContext) -> BoxFuture {
        let ssr = self.clone();
        Box::pin(async move { ssr.respond(&ctx) })
    }
}

impl std::fmt::Debug for Ssr {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Ssr")
            .field("engine", &self.engine)
            .field("options", &self.options)
            .field("mode", &self.mode)
            .finish()
    }
}

impl App {
    pub fn with_ssr(self, engine: SsrEngine) -> Self {
        self.with_state(engine)
    }

    pub fn ssr<P>(self, path: &str, engine: SsrEngine, props: P) -> Self
    where
        P: Fn(&RequestContext) -> Result<(String, String), AppError> + Send + Sync + 'static,
    {
        self.ssr_with_options(path, engine, SsrOptions::new(), props)
    }

    pub fn ssr_with_options<P>(
        self,
        path: &str,
        engine: SsrEngine,
        options: SsrOptions,
        props: P,
    ) -> Self
    where
        P: Fn(&RequestContext) -> Result<(String, String), AppError> + Send + Sync + 'static,
    {
        self.with_ssr(engine.clone())
            .get(path, Ssr::new(engine, props).with_options(options))
    }

    pub fn ssr_stream<P>(self, path: &str, engine: SsrEngine, props: P) -> Self
    where
        P: Fn(&RequestContext) -> Result<(String, String), AppError> + Send + Sync + 'static,
    {
        self.ssr_stream_with_options(path, engine, SsrOptions::new(), props)
    }

    pub fn ssr_stream_with_options<P>(
        self,
        path: &str,
        engine: SsrEngine,
        options: SsrOptions,
        props: P,
    ) -> Self
    where
        P: Fn(&RequestContext) -> Result<(String, String), AppError> + Send + Sync + 'static,
    {
        self.with_ssr(engine.clone())
            .get(path, Ssr::stream(engine, props).with_options(options))
    }
}

fn ssr_error(error: SsrError) -> AppError {
    match error.kind() {
        SsrErrorKind::BadRequest => AppError::bad_request(error.message().to_owned()),
        SsrErrorKind::Timeout => status_error(
            StatusCode::GATEWAY_TIMEOUT,
            error.message(),
            "ssr render timed out",
        ),
        SsrErrorKind::Unavailable => status_error(
            StatusCode::SERVICE_UNAVAILABLE,
            error.message(),
            "ssr engine is unavailable",
        ),
        SsrErrorKind::Engine => status_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            error.message(),
            "ssr render failed",
        ),
    }
}

fn status_error(status: StatusCode, message: &str, fallback: &str) -> AppError {
    let body = serde_json::json!({
        "error": {
            "status": status.as_u16(),
            "message": message,
        }
    });
    match serde_json::to_vec(&body) {
        Ok(body) => {
            let mut response = Response::new(status, Bytes::from(body));
            let _ = response
                .headers
                .append_static("content-type", "application/json");
            AppError::custom(response)
        }
        Err(_) => {
            let mut response = Response::text(fallback.to_owned()).status(status);
            let _ = response
                .headers
                .append_static("content-type", "text/plain; charset=utf-8");
            AppError::custom(response)
        }
    }
}
