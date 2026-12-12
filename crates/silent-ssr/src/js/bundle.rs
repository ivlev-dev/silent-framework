use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use rquickjs::loader::bundle::Bundle as BundleLoader;
use rquickjs::loader::{Compile, ImportAttributes, Loader, Resolver};
use rquickjs::{
    Context, Ctx, Error as EngineError, Function, Module, Object, Persistent,
    Result as EngineResult, Runtime, Value,
};
use serde::Serialize;

use super::{
    engine_error, is_fatal, map_error, timeout_error, ErrorKind, Interrupt, JsError, JsLimits,
    CONSOLE_SHIM,
};

const CHUNK_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatePolicy {
    Stateless,
    Stateful,
}

#[derive(Debug, Clone)]
pub(crate) enum BundleSource {
    Script(String),
    Module {
        entry: String,
        modules: BTreeMap<String, String>,
    },
}

#[derive(Clone)]
pub(crate) struct Blueprint {
    pub name: String,
    pub source: Arc<BundleSource>,
    pub limits: JsLimits,
    pub policy: StatePolicy,
    pub bytecode: Option<Arc<BytecodeSnapshot>>,
}

pub(crate) struct BytecodeSnapshot {
    modules: Vec<(String, Vec<u8>)>,
    static_data: &'static [(&'static str, &'static [u8])],
}

impl BytecodeSnapshot {
    fn new(modules: Vec<(String, Vec<u8>)>) -> Self {
        let static_data = leak_static(&modules);
        Self {
            modules,
            static_data,
        }
    }
}

fn leak_static(modules: &[(String, Vec<u8>)]) -> &'static [(&'static str, &'static [u8])] {
    let entries: Vec<(&'static str, &'static [u8])> = modules
        .iter()
        .map(|(name, bytes)| {
            let name: &'static str = Box::leak(name.clone().into_boxed_str());
            let bytes: &'static [u8] = Box::leak(bytes.clone().into_boxed_slice());
            (name, bytes)
        })
        .collect();
    Box::leak(entries.into_boxed_slice())
}

#[derive(Clone)]
struct MemoryLoader {
    modules: Arc<BTreeMap<String, String>>,
}

impl Resolver for MemoryLoader {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> EngineResult<String> {
        let path = resolve_module_path(base, name)
            .ok_or_else(|| EngineError::new_resolving(base, name))?;
        if self.modules.contains_key(&path) {
            Ok(path)
        } else {
            Err(EngineError::new_resolving(base, name))
        }
    }
}

impl Loader for MemoryLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> EngineResult<Module<'js>> {
        let source = self
            .modules
            .get(name)
            .ok_or_else(|| EngineError::new_loading(name))?;
        Module::declare(ctx.clone(), name.to_owned(), source.clone())
    }
}

impl Blueprint {
    pub(crate) fn fork(&self) -> JsBundle {
        JsBundle::new(self.clone())
    }

    fn create_runtime(
        &self,
        interrupt: &Interrupt,
        compile: Option<&Compile>,
    ) -> Result<Runtime, JsError> {
        let runtime = Runtime::new().map_err(engine_error)?;
        runtime.set_memory_limit(self.limits.memory_bytes);
        runtime.set_max_stack_size(self.limits.stack_bytes.max(1));
        interrupt.install(&runtime);

        if let BundleSource::Module { modules, .. } = self.source.as_ref() {
            match (compile, &self.bytecode) {
                (Some(compile), _) => {
                    let loader = MemoryLoader {
                        modules: Arc::new(modules.clone()),
                    };
                    runtime.set_loader(compile.resolver(loader.clone()), compile.loader(loader));
                }
                (None, Some(bytecode)) => {
                    let bundle = BundleLoader(bytecode.static_data);
                    runtime.set_loader(bundle, bundle);
                }
                (None, None) => {
                    let loader = MemoryLoader {
                        modules: Arc::new(modules.clone()),
                    };
                    runtime.set_loader(loader.clone(), loader);
                }
            }
        }

        Ok(runtime)
    }
}

enum EntryRoot<'js> {
    Globals(Object<'js>),
    Namespace(Object<'js>),
}

impl<'js> EntryRoot<'js> {
    fn get(&self, name: &str) -> EngineResult<Value<'js>> {
        match self {
            Self::Globals(object) | Self::Namespace(object) => object.get(name),
        }
    }
}

enum StoredRoot {
    Globals(Persistent<Object<'static>>),
    Namespace(Persistent<Object<'static>>),
}

impl StoredRoot {
    fn from_entry<'js>(ctx: &Ctx<'js>, root: EntryRoot<'js>) -> Self {
        match root {
            EntryRoot::Globals(object) => Self::Globals(Persistent::save(ctx, object)),
            EntryRoot::Namespace(object) => Self::Namespace(Persistent::save(ctx, object)),
        }
    }

    fn get<'js>(
        &self,
        ctx: &Ctx<'js>,
        limits: &JsLimits,
        name: &str,
    ) -> Result<Value<'js>, JsError> {
        let object = match self {
            Self::Globals(persistent) | Self::Namespace(persistent) => {
                persistent.clone().restore(ctx).map_err(engine_error)?
            }
        };
        object
            .get(name)
            .map_err(|error| map_error(ctx, limits, error, ErrorKind::Runtime))
    }
}

struct WarmState {
    functions: BTreeMap<String, Persistent<Function<'static>>>,
    root: StoredRoot,
    context: Context,
    runtime: Runtime,
}

pub struct JsBundle {
    blueprint: Blueprint,
    interrupt: Interrupt,
    warm: Option<WarmState>,
    runtime: Option<Runtime>,
    poisoned: bool,
}

impl fmt::Debug for JsBundle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JsBundle")
            .field("name", &self.blueprint.name)
            .field("policy", &self.blueprint.policy)
            .field("limits", &self.blueprint.limits)
            .field("poisoned", &self.poisoned)
            .field("bytecode_modules", &self.precompiled_bytecode().len())
            .finish()
    }
}

impl JsBundle {
    pub fn from_source(
        name: impl Into<String>,
        source: impl Into<String>,
    ) -> Result<Self, JsError> {
        Self::from_source_with_limits(name, source, JsLimits::default())
    }

    pub fn from_source_with_limits(
        name: impl Into<String>,
        source: impl Into<String>,
        limits: JsLimits,
    ) -> Result<Self, JsError> {
        let name = name.into();
        if name.is_empty() {
            return Err(JsError::InvalidBundle {
                message: "bundle name is empty".to_owned(),
            });
        }
        let source = source.into();
        check_source(&limits, &source, &name)?;
        Ok(Self::new(Blueprint {
            name,
            source: Arc::new(BundleSource::Script(source)),
            limits,
            policy: StatePolicy::Stateless,
            bytecode: None,
        }))
    }

    pub fn from_module(
        name: impl Into<String>,
        source: impl Into<String>,
    ) -> Result<Self, JsError> {
        Self::from_module_with_limits(name, source, JsLimits::default())
    }

    pub fn from_module_with_limits(
        name: impl Into<String>,
        source: impl Into<String>,
        limits: JsLimits,
    ) -> Result<Self, JsError> {
        let entry = normalize_module_name(&name.into())?;
        let source = source.into();
        check_source(&limits, &source, &entry)?;

        let mut modules = BTreeMap::new();
        modules.insert(entry.clone(), source);

        Ok(Self::new(Blueprint {
            name: entry.clone(),
            source: Arc::new(BundleSource::Module { entry, modules }),
            limits,
            policy: StatePolicy::Stateless,
            bytecode: None,
        }))
    }

    fn new(blueprint: Blueprint) -> Self {
        Self {
            blueprint,
            interrupt: Interrupt::new(),
            runtime: None,
            warm: None,
            poisoned: false,
        }
    }

    pub fn with_module(
        mut self,
        name: impl Into<String>,
        source: impl Into<String>,
    ) -> Result<Self, JsError> {
        let name = normalize_module_name(&name.into())?;
        let source = source.into();
        check_source(&self.blueprint.limits, &source, &name)?;

        let bundle_source = Arc::make_mut(&mut self.blueprint.source);
        let BundleSource::Module { modules, .. } = bundle_source else {
            return Err(JsError::InvalidBundle {
                message: "with_module requires a module bundle".to_owned(),
            });
        };
        if modules.contains_key(&name) {
            return Err(JsError::InvalidBundle {
                message: format!("duplicate module: {name}"),
            });
        }
        modules.insert(name, source);
        self.blueprint.bytecode = None;
        self.invalidate();
        Ok(self)
    }

    pub fn with_policy(mut self, policy: StatePolicy) -> Self {
        if self.blueprint.policy != policy {
            self.blueprint.policy = policy;
            self.invalidate();
        }
        self
    }

    pub fn with_limits(mut self, limits: JsLimits) -> Self {
        if self.blueprint.limits != limits {
            self.blueprint.limits = limits;
            self.invalidate();
        }
        self
    }

    pub fn name(&self) -> &str {
        &self.blueprint.name
    }

    pub fn limits(&self) -> JsLimits {
        self.blueprint.limits
    }

    pub fn policy(&self) -> StatePolicy {
        self.blueprint.policy
    }

    pub fn is_module(&self) -> bool {
        matches!(self.blueprint.source.as_ref(), BundleSource::Module { .. })
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    pub fn precompiled_bytecode(&self) -> &[(String, Vec<u8>)] {
        self.blueprint
            .bytecode
            .as_ref()
            .map(|bytecode| bytecode.modules.as_slice())
            .unwrap_or(&[])
    }

    pub fn memory_usage(&self) -> usize {
        self.runtime
            .as_ref()
            .or_else(|| self.warm.as_ref().map(|warm| &warm.runtime))
            .map(|runtime| usize::try_from(runtime.memory_usage().malloc_size).unwrap_or(0))
            .unwrap_or(0)
    }

    pub fn precompile(&mut self) -> Result<(), JsError> {
        let result = self.precompile_inner();
        if is_fatal(&result) {
            self.poisoned = true;
            self.invalidate();
        }
        result
    }

    fn precompile_inner(&mut self) -> Result<(), JsError> {
        self.invalidate();
        self.poisoned = false;
        let blueprint = self.blueprint.clone();
        let limits = blueprint.limits;

        match blueprint.source.as_ref() {
            BundleSource::Script(source) => {
                let runtime = blueprint.create_runtime(&self.interrupt, None)?;
                self.interrupt.begin(limits.timeout);
                let result = (|| -> Result<(), JsError> {
                    let context = Context::full(&runtime).map_err(engine_error)?;
                    context.with(|ctx| {
                        ctx.eval::<(), _>(CONSOLE_SHIM)
                            .map_err(|error| map_error(&ctx, &limits, error, ErrorKind::Script))?;
                        ctx.eval::<Value, _>(source.as_str())
                            .map(|_| ())
                            .map_err(|error| map_error(&ctx, &limits, error, ErrorKind::Script))
                    })
                })();
                let fired = self.interrupt.fired();
                self.interrupt.end();
                if fired {
                    return Err(timeout_error(&limits));
                }
                result?;
                if blueprint.policy == StatePolicy::Stateless {
                    self.runtime = Some(runtime);
                }
            }
            BundleSource::Module { .. } => {
                let modules = compile_modules(&blueprint, &self.interrupt)?;
                if !modules.is_empty() {
                    self.blueprint.bytecode = Some(Arc::new(BytecodeSnapshot::new(modules)));
                }
            }
        }

        if blueprint.policy == StatePolicy::Stateful {
            self.warm = Some(build_warm(&self.blueprint, &self.interrupt)?);
        }

        Ok(())
    }

    pub fn render(&mut self, function: &str, props_json: &str) -> Result<String, JsError> {
        self.poisoned = false;
        let result = self.render_inner(function, props_json);
        if is_fatal(&result) {
            self.poisoned = true;
            self.invalidate();
        }
        result
    }

    pub fn render_typed<T: Serialize + ?Sized>(
        &mut self,
        function: &str,
        props: &T,
    ) -> Result<String, JsError> {
        let props_json = serde_json::to_string(props).map_err(|error| JsError::InvalidProps {
            message: error.to_string(),
        })?;
        self.render(function, &props_json)
    }

    pub fn render_to_writer<W: fmt::Write + ?Sized>(
        &mut self,
        function: &str,
        props_json: &str,
        writer: &mut W,
    ) -> Result<(), JsError> {
        let html = self.render(function, props_json)?;
        writer.write_str(&html).map_err(|_| JsError::Writer)
    }

    pub fn render_to_chunks<F>(
        &mut self,
        function: &str,
        props_json: &str,
        mut on_chunk: F,
    ) -> Result<(), JsError>
    where
        F: FnMut(RenderChunk<'_>) -> Result<(), JsError>,
    {
        let html = self.render(function, props_json)?;
        if html.is_empty() {
            return on_chunk(RenderChunk {
                html: "",
                last: true,
            });
        }
        let mut start = 0;
        while start < html.len() {
            let mut end = (start + CHUNK_BYTES).min(html.len());
            while end > start && !html.is_char_boundary(end) {
                end -= 1;
            }
            let last = end == html.len();
            on_chunk(RenderChunk {
                html: &html[start..end],
                last,
            })?;
            start = end;
        }
        Ok(())
    }

    fn render_inner(&mut self, function: &str, props_json: &str) -> Result<String, JsError> {
        let limits = self.blueprint.limits;
        if props_json.len() > limits.max_props_bytes {
            return Err(JsError::PropsLimitExceeded {
                limit: limits.max_props_bytes,
                size: props_json.len(),
            });
        }
        serde_json::from_str::<serde_json::Value>(props_json).map_err(|error| {
            JsError::InvalidProps {
                message: error.to_string(),
            }
        })?;

        match self.blueprint.policy {
            StatePolicy::Stateless => self.render_stateless(function, props_json),
            StatePolicy::Stateful => self.render_stateful(function, props_json),
        }
    }

    fn render_stateless(&mut self, function: &str, props_json: &str) -> Result<String, JsError> {
        let blueprint = self.blueprint.clone();
        let runtime = match self.runtime.take() {
            Some(runtime) => runtime,
            None => blueprint.create_runtime(&self.interrupt, None)?,
        };
        let result = render_fresh(&blueprint, &runtime, &self.interrupt, function, props_json);
        if !is_fatal(&result) {
            self.runtime = Some(runtime);
        }
        result
    }

    fn render_stateful(&mut self, function: &str, props_json: &str) -> Result<String, JsError> {
        let blueprint = self.blueprint.clone();
        let mut warm = match self.warm.take() {
            Some(warm) => warm,
            None => build_warm(&blueprint, &self.interrupt)?,
        };
        let result = warm.render(&blueprint, &self.interrupt, function, props_json);
        if !is_fatal(&result) {
            self.warm = Some(warm);
        }
        result
    }

    fn invalidate(&mut self) {
        self.warm = None;
        self.runtime = None;
    }

    pub(crate) fn blueprint(&self) -> &Blueprint {
        &self.blueprint
    }

    pub(crate) fn fork(&self) -> Self {
        Self::new(self.blueprint.clone())
    }
}

impl WarmState {
    fn render(
        &mut self,
        blueprint: &Blueprint,
        interrupt: &Interrupt,
        function: &str,
        props_json: &str,
    ) -> Result<String, JsError> {
        let limits = blueprint.limits;
        interrupt.begin(limits.timeout);
        let result = {
            let Self {
                context,
                root,
                functions,
                ..
            } = self;
            context.with(|ctx| {
                let target: Function = match functions.get(function) {
                    Some(persistent) => persistent.clone().restore(&ctx).map_err(engine_error)?,
                    None => {
                        let value = root.get(&ctx, &limits, function)?;
                        let value =
                            value
                                .into_function()
                                .ok_or_else(|| JsError::FunctionNotFound {
                                    name: function.to_owned(),
                                })?;
                        functions
                            .insert(function.to_owned(), Persistent::save(&ctx, value.clone()));
                        value
                    }
                };
                let props = ctx
                    .json_parse(props_json)
                    .map_err(|error| map_error(&ctx, &limits, error, ErrorKind::Props))?;
                let output: String = target
                    .call((props,))
                    .map_err(|error| map_error(&ctx, &limits, error, ErrorKind::Runtime))?;
                check_output(output, &limits)
            })
        };
        let fired = interrupt.fired();
        interrupt.end();
        if fired {
            Err(timeout_error(&limits))
        } else {
            result
        }
    }
}

fn build_warm(blueprint: &Blueprint, interrupt: &Interrupt) -> Result<WarmState, JsError> {
    let limits = blueprint.limits;
    let runtime = blueprint.create_runtime(interrupt, None)?;
    interrupt.begin(limits.timeout);
    let result = (|| -> Result<WarmState, JsError> {
        let context = Context::full(&runtime).map_err(engine_error)?;
        let root = context.with(|ctx| {
            ctx.eval::<(), _>(CONSOLE_SHIM)
                .map_err(|error| map_error(&ctx, &limits, error, ErrorKind::Script))?;
            let root = evaluate_entry(&ctx, blueprint)?;
            Ok::<StoredRoot, JsError>(StoredRoot::from_entry(&ctx, root))
        })?;
        Ok(WarmState {
            runtime,
            context,
            root,
            functions: BTreeMap::new(),
        })
    })();
    let fired = interrupt.fired();
    interrupt.end();
    if fired {
        return Err(timeout_error(&limits));
    }
    result
}

fn render_fresh(
    blueprint: &Blueprint,
    runtime: &Runtime,
    interrupt: &Interrupt,
    function: &str,
    props_json: &str,
) -> Result<String, JsError> {
    let limits = blueprint.limits;
    interrupt.begin(limits.timeout);
    let result = (|| -> Result<String, JsError> {
        let context = Context::full(runtime).map_err(engine_error)?;
        context.with(|ctx| {
            ctx.eval::<(), _>(CONSOLE_SHIM)
                .map_err(|error| map_error(&ctx, &limits, error, ErrorKind::Script))?;
            let root = evaluate_entry(&ctx, blueprint)?;
            call_render(&ctx, &root, function, props_json, &limits)
        })
    })();
    let fired = interrupt.fired();
    interrupt.end();
    if fired {
        Err(timeout_error(&limits))
    } else {
        result
    }
}

fn compile_modules(
    blueprint: &Blueprint,
    interrupt: &Interrupt,
) -> Result<Vec<(String, Vec<u8>)>, JsError> {
    let limits = blueprint.limits;
    let compile = Compile::new();
    let runtime = blueprint.create_runtime(interrupt, Some(&compile))?;

    interrupt.begin(limits.timeout);
    let result = (|| -> Result<(), JsError> {
        let context = Context::full(&runtime).map_err(engine_error)?;
        context.with(|ctx| {
            ctx.eval::<(), _>(CONSOLE_SHIM)
                .map_err(|error| map_error(&ctx, &limits, error, ErrorKind::Script))?;
            evaluate_entry(&ctx, blueprint).map(|_| ())
        })
    })();
    let fired = interrupt.fired();
    interrupt.end();
    if fired {
        return Err(timeout_error(&limits));
    }
    result?;

    let bytecodes = compile.bytecodes();
    let mut modules = Vec::new();
    for (name, bytes) in &bytecodes {
        modules.push((name.to_owned(), bytes.to_vec()));
    }
    Ok(modules)
}

fn evaluate_entry<'js>(ctx: &Ctx<'js>, blueprint: &Blueprint) -> Result<EntryRoot<'js>, JsError> {
    let limits = &blueprint.limits;
    match blueprint.source.as_ref() {
        BundleSource::Script(source) => {
            ctx.eval::<Value, _>(source.as_str())
                .map_err(|error| map_error(ctx, limits, error, ErrorKind::Script))?;
            Ok(EntryRoot::Globals(ctx.globals()))
        }
        BundleSource::Module { entry, modules } => {
            let source = modules.get(entry).ok_or_else(|| JsError::InvalidBundle {
                message: format!("missing entry module: {entry}"),
            })?;
            let module = Module::declare(ctx.clone(), entry.as_str(), source.as_str())
                .map_err(|error| map_error(ctx, limits, error, ErrorKind::Script))?;
            let (module, promise) = module
                .eval()
                .map_err(|error| map_error(ctx, limits, error, ErrorKind::Script))?;
            promise
                .finish::<()>()
                .map_err(|error| map_error(ctx, limits, error, ErrorKind::Script))?;
            let namespace = module
                .namespace()
                .map_err(|error| map_error(ctx, limits, error, ErrorKind::Script))?;
            Ok(EntryRoot::Namespace(namespace))
        }
    }
}

fn call_render<'js>(
    ctx: &Ctx<'js>,
    root: &EntryRoot<'js>,
    function: &str,
    props_json: &str,
    limits: &JsLimits,
) -> Result<String, JsError> {
    let value = root
        .get(function)
        .map_err(|error| map_error(ctx, limits, error, ErrorKind::Runtime))?;
    let target: Function = value
        .into_function()
        .ok_or_else(|| JsError::FunctionNotFound {
            name: function.to_owned(),
        })?;
    let props = ctx
        .json_parse(props_json)
        .map_err(|error| map_error(ctx, limits, error, ErrorKind::Props))?;
    let output: String = target
        .call((props,))
        .map_err(|error| map_error(ctx, limits, error, ErrorKind::Runtime))?;
    check_output(output, limits)
}

fn check_output(output: String, limits: &JsLimits) -> Result<String, JsError> {
    if output.len() > limits.max_output_bytes {
        return Err(JsError::OutputLimitExceeded {
            limit: limits.max_output_bytes,
            size: output.len(),
        });
    }
    Ok(output)
}

fn check_source(limits: &JsLimits, source: &str, name: &str) -> Result<(), JsError> {
    if source.len() > limits.max_source_bytes {
        return Err(JsError::SourceLimitExceeded {
            limit: limits.max_source_bytes,
            size: source.len(),
        });
    }
    if source.trim().is_empty() {
        return Err(JsError::InvalidBundle {
            message: format!("empty source for {name}"),
        });
    }
    Ok(())
}

fn normalize_module_name(name: &str) -> Result<String, JsError> {
    if name.is_empty() {
        return Err(JsError::InvalidBundle {
            message: "module name is empty".to_owned(),
        });
    }
    if name.starts_with('/') || name.contains("://") || name.starts_with("node:") {
        return Err(JsError::InvalidBundle {
            message: format!("module name must be relative: {name}"),
        });
    }
    let mut segments: Vec<&str> = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(JsError::InvalidBundle {
                        message: format!("module name escapes bundle root: {name}"),
                    });
                }
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return Err(JsError::InvalidBundle {
            message: format!("module name is empty: {name}"),
        });
    }
    Ok(segments.join("/"))
}

fn resolve_module_path(base: &str, name: &str) -> Option<String> {
    if name.starts_with('/') || name.contains("://") || name.starts_with("node:") {
        return None;
    }
    if !name.starts_with('.') {
        return Some(name.to_owned());
    }

    let mut segments: Vec<&str> = Vec::new();
    if let Some((directory, _)) = base.rsplit_once('/') {
        for part in directory.split('/') {
            if !part.is_empty() {
                segments.push(part);
            }
        }
    }
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        None
    } else {
        Some(segments.join("/"))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RenderChunk<'a> {
    html: &'a str,
    last: bool,
}

impl<'a> RenderChunk<'a> {
    pub(crate) fn new(html: &'a str, last: bool) -> Self {
        Self { html, last }
    }

    pub fn html(&self) -> &'a str {
        self.html
    }

    pub fn is_last(&self) -> bool {
        self.last
    }

    pub fn len(&self) -> usize {
        self.html.len()
    }

    pub fn is_empty(&self) -> bool {
        self.html.is_empty()
    }
}
