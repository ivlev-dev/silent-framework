use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::{Context, Ctx, Error as EngineError, Function, Object, Runtime, Value};

mod bundle;
mod hydration;
mod pool;

pub use bundle::{JsBundle, RenderChunk, StatePolicy};
pub use hydration::{escape_json_for_script, hydration_script};
pub use pool::{JsBundlePool, JsBundlePoolConfig, JsPoolLease};

pub(crate) const DEFAULT_MEMORY_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const DEFAULT_STACK_BYTES: usize = 1024 * 1024;
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const DEFAULT_MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const DEFAULT_MAX_PROPS_BYTES: usize = 1024 * 1024;
pub(crate) const DEFAULT_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

pub(crate) const CONSOLE_SHIM: &str = r#"
globalThis.console = Object.freeze({
    log() {},
    info() {},
    warn() {},
    error() {},
    debug() {},
    trace() {},
});
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsLimits {
    pub memory_bytes: usize,
    pub stack_bytes: usize,
    pub timeout: Option<Duration>,
    pub max_source_bytes: usize,
    pub max_props_bytes: usize,
    pub max_output_bytes: usize,
}

impl JsLimits {
    pub fn new(memory_bytes: usize, stack_bytes: usize, timeout: Option<Duration>) -> Self {
        Self {
            memory_bytes,
            stack_bytes,
            timeout,
            max_source_bytes: DEFAULT_MAX_SOURCE_BYTES,
            max_props_bytes: DEFAULT_MAX_PROPS_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }

    pub fn with_memory_bytes(mut self, memory_bytes: usize) -> Self {
        self.memory_bytes = memory_bytes;
        self
    }

    pub fn with_stack_bytes(mut self, stack_bytes: usize) -> Self {
        self.stack_bytes = stack_bytes;
        self
    }

    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_max_source_bytes(mut self, max_source_bytes: usize) -> Self {
        self.max_source_bytes = max_source_bytes;
        self
    }

    pub fn with_max_props_bytes(mut self, max_props_bytes: usize) -> Self {
        self.max_props_bytes = max_props_bytes;
        self
    }

    pub fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }
}

impl Default for JsLimits {
    fn default() -> Self {
        Self {
            memory_bytes: DEFAULT_MEMORY_BYTES,
            stack_bytes: DEFAULT_STACK_BYTES,
            timeout: Some(DEFAULT_TIMEOUT),
            max_source_bytes: DEFAULT_MAX_SOURCE_BYTES,
            max_props_bytes: DEFAULT_MAX_PROPS_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsError {
    SourceLimitExceeded { limit: usize, size: usize },
    PropsLimitExceeded { limit: usize, size: usize },
    OutputLimitExceeded { limit: usize, size: usize },
    InvalidProps { message: String },
    InvalidBundle { message: String },
    Script { message: String },
    FunctionNotFound { name: String },
    Exception { message: String },
    TypeMismatch { message: String },
    Timeout { millis: u64 },
    MemoryLimit { limit: usize },
    Pending,
    PoolExhausted { capacity: usize },
    InvalidPool { message: String },
    Writer,
    Engine { message: String },
}

impl fmt::Display for JsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceLimitExceeded { limit, size } => {
                write!(
                    formatter,
                    "script source exceeded {limit} bytes (size: {size})"
                )
            }
            Self::PropsLimitExceeded { limit, size } => {
                write!(formatter, "props exceeded {limit} bytes (size: {size})")
            }
            Self::OutputLimitExceeded { limit, size } => {
                write!(
                    formatter,
                    "render output exceeded {limit} bytes (size: {size})"
                )
            }
            Self::InvalidProps { message } => write!(formatter, "invalid props json: {message}"),
            Self::InvalidBundle { message } => write!(formatter, "invalid js bundle: {message}"),
            Self::Script { message } => write!(formatter, "script evaluation failed: {message}"),
            Self::FunctionNotFound { name } => {
                write!(formatter, "render function not found: {name}")
            }
            Self::Exception { message } => write!(formatter, "javascript exception: {message}"),
            Self::TypeMismatch { message } => write!(formatter, "type mismatch: {message}"),
            Self::Timeout { millis } => write!(formatter, "render timed out after {millis} ms"),
            Self::MemoryLimit { limit } => {
                write!(formatter, "render exceeded memory limit of {limit} bytes")
            }
            Self::Pending => write!(formatter, "module evaluation did not settle synchronously"),
            Self::PoolExhausted { capacity } => {
                write!(
                    formatter,
                    "js isolate pool exhausted (capacity: {capacity})"
                )
            }
            Self::InvalidPool { message } => {
                write!(formatter, "invalid js isolate pool: {message}")
            }
            Self::Writer => write!(formatter, "render output writer failed"),
            Self::Engine { message } => write!(formatter, "javascript engine error: {message}"),
        }
    }
}

impl std::error::Error for JsError {}

pub(crate) struct Interrupt {
    deadline: Arc<Mutex<Option<Instant>>>,
    interrupted: Arc<AtomicBool>,
}

impl Interrupt {
    pub(crate) fn new() -> Self {
        Self {
            deadline: Arc::new(Mutex::new(None)),
            interrupted: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn install(&self, runtime: &Runtime) {
        let deadline = Arc::clone(&self.deadline);
        let interrupted = Arc::clone(&self.interrupted);
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let expired = deadline
                .lock()
                .map(|deadline| deadline.is_some_and(|deadline| Instant::now() >= deadline))
                .unwrap_or(true);
            if expired {
                interrupted.store(true, Ordering::SeqCst);
            }
            expired
        })));
    }

    pub(crate) fn begin(&self, timeout: Option<Duration>) {
        self.interrupted.store(false, Ordering::SeqCst);
        if let Ok(mut deadline) = self.deadline.lock() {
            *deadline = timeout.map(|timeout| Instant::now() + timeout);
        }
    }

    pub(crate) fn end(&self) {
        if let Ok(mut deadline) = self.deadline.lock() {
            *deadline = None;
        }
    }

    pub(crate) fn fired(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }
}

pub(crate) fn timeout_error(limits: &JsLimits) -> JsError {
    let millis = limits
        .timeout
        .map(|timeout| u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    JsError::Timeout { millis }
}

pub(crate) fn is_fatal<T>(result: &Result<T, JsError>) -> bool {
    matches!(
        result,
        Err(JsError::Timeout { .. })
            | Err(JsError::MemoryLimit { .. })
            | Err(JsError::Engine { .. })
    )
}

pub struct JsRenderer {
    runtime: Runtime,
    context: Context,
    limits: JsLimits,
    interrupt: Interrupt,
}

impl JsRenderer {
    pub fn new() -> Result<Self, JsError> {
        Self::with_limits(JsLimits::default())
    }

    pub fn with_limits(limits: JsLimits) -> Result<Self, JsError> {
        let runtime = Runtime::new().map_err(engine_error)?;
        runtime.set_memory_limit(limits.memory_bytes);
        runtime.set_max_stack_size(limits.stack_bytes.max(1));

        let interrupt = Interrupt::new();
        interrupt.install(&runtime);

        let context = Context::full(&runtime).map_err(engine_error)?;
        context
            .with(|ctx| ctx.eval::<(), _>(CONSOLE_SHIM))
            .map_err(engine_error)?;

        Ok(Self {
            runtime,
            context,
            limits,
            interrupt,
        })
    }

    pub fn limits(&self) -> JsLimits {
        self.limits
    }

    pub fn memory_usage(&self) -> usize {
        usize::try_from(self.runtime.memory_usage().malloc_size).unwrap_or(0)
    }

    pub fn render(
        &mut self,
        source: &str,
        function: &str,
        props_json: &str,
    ) -> Result<String, JsError> {
        if source.len() > self.limits.max_source_bytes {
            return Err(JsError::SourceLimitExceeded {
                limit: self.limits.max_source_bytes,
                size: source.len(),
            });
        }
        if props_json.len() > self.limits.max_props_bytes {
            return Err(JsError::PropsLimitExceeded {
                limit: self.limits.max_props_bytes,
                size: props_json.len(),
            });
        }
        serde_json::from_str::<serde_json::Value>(props_json).map_err(|error| {
            JsError::InvalidProps {
                message: error.to_string(),
            }
        })?;

        self.interrupt.begin(self.limits.timeout);
        let result = self
            .context
            .with(|ctx| render_in_context(&ctx, source, function, props_json, &self.limits));
        let timed_out = self.interrupt.fired();
        self.interrupt.end();

        match result {
            Err(_) if timed_out => Err(timeout_error(&self.limits)),
            Ok(_) if timed_out => Err(timeout_error(&self.limits)),
            other => other,
        }
    }
}

fn render_in_context(
    ctx: &Ctx<'_>,
    source: &str,
    function_name: &str,
    props_json: &str,
    limits: &JsLimits,
) -> Result<String, JsError> {
    ctx.eval::<Value, _>(source)
        .map_err(|error| map_error(ctx, limits, error, ErrorKind::Script))?;

    let global = ctx.globals();
    let target: Value = global
        .get(function_name)
        .map_err(|error| map_error(ctx, limits, error, ErrorKind::Runtime))?;
    let function: Function = target
        .into_function()
        .ok_or_else(|| JsError::FunctionNotFound {
            name: function_name.to_owned(),
        })?;

    let props = ctx
        .json_parse(props_json)
        .map_err(|error| map_error(ctx, limits, error, ErrorKind::Props))?;

    let output: String = function
        .call((props,))
        .map_err(|error| map_error(ctx, limits, error, ErrorKind::Runtime))?;

    if output.len() > limits.max_output_bytes {
        return Err(JsError::OutputLimitExceeded {
            limit: limits.max_output_bytes,
            size: output.len(),
        });
    }

    Ok(output)
}

#[derive(Clone, Copy)]
pub(crate) enum ErrorKind {
    Script,
    Runtime,
    Props,
}

pub(crate) fn map_error(
    ctx: &Ctx<'_>,
    limits: &JsLimits,
    error: EngineError,
    kind: ErrorKind,
) -> JsError {
    let fallback = error.to_string();
    let message = match error {
        EngineError::Exception => exception_message(ctx),
        EngineError::Allocation => {
            return JsError::MemoryLimit {
                limit: limits.memory_bytes,
            };
        }
        EngineError::FromJs { .. } | EngineError::IntoJs { .. } => {
            return JsError::TypeMismatch { message: fallback };
        }
        EngineError::WouldBlock => return JsError::Pending,
        _ => return JsError::Engine { message: fallback },
    };

    if message.to_ascii_lowercase().contains("out of memory") {
        return JsError::MemoryLimit {
            limit: limits.memory_bytes,
        };
    }

    match kind {
        ErrorKind::Script => JsError::Script { message },
        ErrorKind::Runtime => JsError::Exception { message },
        ErrorKind::Props => JsError::InvalidProps { message },
    }
}

fn exception_message(ctx: &Ctx<'_>) -> String {
    let value = ctx.catch();
    if let Some(object) = value.as_object() {
        return describe_object_exception(object);
    }
    if let Some(string) = value.as_string() {
        return string
            .to_string()
            .unwrap_or_else(|_| "uncaught exception".to_owned());
    }
    format!("uncaught {} value", value.type_name())
}

fn describe_object_exception(object: &Object<'_>) -> String {
    let name: Option<String> = object.get::<_, Option<String>>("name").ok().flatten();
    let message: Option<String> = object.get::<_, Option<String>>("message").ok().flatten();
    match (name, message) {
        (Some(name), Some(message)) if !message.is_empty() => format!("{name}: {message}"),
        (Some(name), _) => name,
        (_, Some(message)) => message,
        _ => "uncaught exception".to_owned(),
    }
}

pub(crate) fn engine_error(error: EngineError) -> JsError {
    JsError::Engine {
        message: error.to_string(),
    }
}
