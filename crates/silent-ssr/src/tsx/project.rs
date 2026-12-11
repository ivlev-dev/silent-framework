use std::collections::{BTreeMap, BTreeSet};

use crate::js::{JsBundle, JsLimits};

use super::{
    harness_source, transform_source, validate_component_export, TsxBundle, TsxError, TsxOptions,
    CORE_MODULE, CORE_MODULE_SOURCE, HARNESS_MODULE, RUNTIME_MODULE, SILENT_SSR_RUNTIME,
};

const DEFAULT_ENTRY: &str = "src/page.tsx";
const SCRIPT_EXTENSIONS: [&str; 4] = ["tsx", "ts", "jsx", "js"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsxProject {
    files: BTreeMap<String, String>,
    entry: String,
    options: TsxOptions,
    limits: JsLimits,
}

impl TsxProject {
    pub fn new() -> Self {
        Self {
            files: BTreeMap::new(),
            entry: DEFAULT_ENTRY.to_owned(),
            options: TsxOptions::new(),
            limits: JsLimits::default(),
        }
    }

    pub fn builder() -> TsxProjectBuilder {
        TsxProjectBuilder::new()
    }

    pub fn with_entry(mut self, entry: impl Into<String>) -> Self {
        self.entry = normalize_input_path(&entry.into());
        self
    }

    pub fn with_options(mut self, options: TsxOptions) -> Self {
        self.options = options;
        self
    }

    pub fn with_limits(mut self, limits: JsLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn add_source(&mut self, path: impl Into<String>, source: impl Into<String>) -> &mut Self {
        self.files
            .insert(normalize_input_path(&path.into()), source.into());
        self
    }

    pub fn with_file(mut self, path: impl Into<String>, source: impl Into<String>) -> Self {
        self.add_source(path, source);
        self
    }

    pub fn from_files<I, P, S>(files: I) -> Self
    where
        I: IntoIterator<Item = (P, S)>,
        P: Into<String>,
        S: Into<String>,
    {
        let mut project = Self::new();
        for (path, source) in files {
            project.add_source(path, source);
        }
        project
    }

    pub fn entry(&self) -> &str {
        &self.entry
    }

    pub fn options(&self) -> &TsxOptions {
        &self.options
    }

    pub fn limits(&self) -> JsLimits {
        self.limits
    }

    pub fn files(&self) -> impl Iterator<Item = (&str, &str)> {
        self.files
            .iter()
            .map(|(path, source)| (path.as_str(), source.as_str()))
    }

    pub fn compile(&self) -> Result<TsxBundle, TsxError> {
        validate_component_export(&self.options)?;
        let entry = normalize_input_path(&self.entry);
        if entry.is_empty() || entry == ".." || entry.starts_with("../") {
            return Err(TsxError::MissingModule(self.entry.clone()));
        }

        let mut compilation = Compilation {
            files: &self.files,
            options: &self.options,
            modules: BTreeMap::new(),
            stack: Vec::new(),
            done: BTreeSet::new(),
        };
        compilation.compile_module(&entry)?;

        let harness = harness_source(&entry)?;
        let mut bundle = JsBundle::from_module_with_limits(HARNESS_MODULE, harness, self.limits)?;
        for (path, code) in &compilation.modules {
            bundle = bundle.with_module(path.as_str(), code.as_str())?;
        }
        bundle = bundle.with_module(RUNTIME_MODULE, SILENT_SSR_RUNTIME)?;
        bundle = bundle.with_module(CORE_MODULE, CORE_MODULE_SOURCE)?;
        bundle.precompile()?;

        Ok(TsxBundle::from_parts(bundle, self.options.clone()))
    }
}

impl Default for TsxProject {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsxProjectBuilder {
    project: TsxProject,
}

impl TsxProjectBuilder {
    pub fn new() -> Self {
        Self {
            project: TsxProject::new(),
        }
    }

    pub fn with_entry(mut self, entry: impl Into<String>) -> Self {
        self.project.entry = normalize_input_path(&entry.into());
        self
    }

    pub fn with_options(mut self, options: TsxOptions) -> Self {
        self.project.options = options;
        self
    }

    pub fn with_limits(mut self, limits: JsLimits) -> Self {
        self.project.limits = limits;
        self
    }

    pub fn with_file(mut self, path: impl Into<String>, source: impl Into<String>) -> Self {
        self.project.add_source(path, source);
        self
    }

    pub fn add_source(&mut self, path: impl Into<String>, source: impl Into<String>) -> &mut Self {
        self.project.add_source(path, source);
        self
    }

    pub fn from_files<I, P, S>(mut self, files: I) -> Self
    where
        I: IntoIterator<Item = (P, S)>,
        P: Into<String>,
        S: Into<String>,
    {
        for (path, source) in files {
            self.project.add_source(path, source);
        }
        self
    }

    pub fn build(self) -> Result<TsxProject, TsxError> {
        if self.project.entry.is_empty() {
            return Err(TsxError::MissingModule(DEFAULT_ENTRY.to_owned()));
        }
        Ok(self.project)
    }
}

impl Default for TsxProjectBuilder {
    fn default() -> Self {
        Self::new()
    }
}

struct Compilation<'a> {
    files: &'a BTreeMap<String, String>,
    options: &'a TsxOptions,
    modules: BTreeMap<String, String>,
    stack: Vec<String>,
    done: BTreeSet<String>,
}

impl Compilation<'_> {
    fn compile_module(&mut self, path: &str) -> Result<(), TsxError> {
        if let Some(position) = self.stack.iter().position(|entry| entry == path) {
            let mut cycle = self.stack[position..].to_vec();
            cycle.push(path.to_owned());
            return Err(TsxError::Cycle(cycle));
        }
        if self.done.contains(path) {
            return Ok(());
        }
        let source = self
            .files
            .get(path)
            .ok_or_else(|| TsxError::MissingModule(path.to_owned()))?;
        let code = transform_source(source, path, self.options.ssr(), self.options.hydrate())?;

        self.stack.push(path.to_owned());
        let mut rewritten = String::with_capacity(code.len());
        let mut cursor = 0;
        for specifier in scan_specifiers(&code) {
            if !specifier.value.starts_with('.') {
                continue;
            }
            let target = resolve_specifier(self.files, path, &specifier.value)?;
            rewritten.push_str(&code[cursor..specifier.start]);
            rewritten.push_str(&target);
            cursor = specifier.end;
            self.compile_module(&target)?;
        }
        rewritten.push_str(&code[cursor..]);
        self.stack.pop();
        self.done.insert(path.to_owned());
        self.modules.insert(path.to_owned(), rewritten);
        Ok(())
    }
}

fn resolve_specifier(
    files: &BTreeMap<String, String>,
    importer: &str,
    specifier: &str,
) -> Result<String, TsxError> {
    let base = join_path(importer, specifier)?;
    if is_script_path(&base) && files.contains_key(&base) {
        return Ok(base);
    }
    for extension in SCRIPT_EXTENSIONS {
        let candidate = format!("{base}.{extension}");
        if files.contains_key(&candidate) {
            return Ok(candidate);
        }
    }
    for extension in SCRIPT_EXTENSIONS {
        let candidate = format!("{base}/index.{extension}");
        if files.contains_key(&candidate) {
            return Ok(candidate);
        }
    }
    Err(TsxError::MissingModule(base))
}

fn join_path(importer: &str, specifier: &str) -> Result<String, TsxError> {
    let mut segments: Vec<&str> = Vec::new();
    if let Some((directory, _)) = importer.rsplit_once('/') {
        for part in directory.split('/') {
            if !part.is_empty() && part != "." {
                segments.push(part);
            }
        }
    }
    for part in specifier.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(TsxError::MissingModule(specifier.to_owned()));
                }
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return Err(TsxError::MissingModule(specifier.to_owned()));
    }
    Ok(segments.join("/"))
}

fn is_script_path(path: &str) -> bool {
    SCRIPT_EXTENSIONS
        .iter()
        .any(|extension| path.ends_with(&format!(".{extension}")))
}

fn normalize_input_path(path: &str) -> String {
    let replaced = path.trim().replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    let mut escaped = 0;
    for part in replaced.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    escaped += 1;
                }
            }
            other => segments.push(other),
        }
    }
    let mut normalized = "../".repeat(escaped);
    normalized.push_str(&segments.join("/"));
    normalized
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Specifier {
    start: usize,
    end: usize,
    value: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    None,
    From,
    Import,
    Call,
}

fn scan_specifiers(code: &str) -> Vec<Specifier> {
    let bytes = code.as_bytes();
    let mut specifiers = Vec::new();
    let mut pending = Pending::None;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index = skip_line(bytes, index + 2);
                pending = Pending::None;
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index = skip_block(bytes, index + 2);
                pending = Pending::None;
            }
            b'\'' | b'"' => {
                let quote = byte;
                let start = index + 1;
                let mut cursor = start;
                let mut closed = None;
                while cursor < bytes.len() {
                    let current = bytes[cursor];
                    if current == b'\\' {
                        cursor += 2;
                        continue;
                    }
                    if current == quote {
                        closed = Some(cursor);
                        break;
                    }
                    if current == b'\n' {
                        break;
                    }
                    cursor += 1;
                }
                match closed {
                    Some(end) => {
                        if matches!(pending, Pending::From | Pending::Import | Pending::Call) {
                            if let Ok(value) = std::str::from_utf8(&bytes[start..end]) {
                                specifiers.push(Specifier {
                                    start,
                                    end,
                                    value: value.to_owned(),
                                });
                            }
                        }
                        index = end + 1;
                        pending = Pending::None;
                    }
                    None => {
                        index += 1;
                        pending = Pending::None;
                    }
                }
            }
            b'`' => {
                index = skip_template(bytes, index + 1);
                pending = Pending::None;
            }
            byte if is_identifier_start(byte) => {
                let start = index;
                index += 1;
                while index < bytes.len() && is_identifier_continue(bytes[index]) {
                    index += 1;
                }
                pending = match &code[start..index] {
                    "from" => Pending::From,
                    "import" => Pending::Import,
                    "require" => Pending::Call,
                    _ => Pending::None,
                };
            }
            byte if byte.is_ascii_whitespace() => {
                index += 1;
            }
            b'(' => {
                pending = if pending == Pending::Import {
                    Pending::Call
                } else {
                    Pending::None
                };
                index += 1;
            }
            _ => {
                pending = Pending::None;
                index += 1;
            }
        }
    }
    specifiers
}

fn skip_line(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && bytes[index] != b'\n' {
        index += 1;
    }
    index
}

fn skip_block(bytes: &[u8], mut index: usize) -> usize {
    while index + 1 < bytes.len() {
        if bytes[index] == b'*' && bytes[index + 1] == b'/' {
            return index + 2;
        }
        index += 1;
    }
    bytes.len()
}

fn skip_template(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'`' => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn is_identifier_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}
