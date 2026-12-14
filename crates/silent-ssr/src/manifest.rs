use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::escape::escape_html_into;
use crate::hydration::{escape_json_for_script_into, hydration_script_with_nonce};

pub const DEFAULT_STATE_GLOBAL: &str = "__SILENT_STATE__";
pub const MAX_URL_BYTES: usize = 2048;
pub const MAX_MODULES: usize = 256;
pub const MAX_PRELOAD: usize = 256;
pub const MAX_STYLES: usize = 256;
pub const MAX_STATE_GLOBAL_BYTES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HydrationError {
    EmptyEntry,
    EmptyUrl { field: &'static str },
    InvalidUrl { url: String, reason: &'static str },
    UrlTooLong { url: String, limit: usize },
    TooManyUrls { field: &'static str, limit: usize },
    InvalidStateGlobal { value: String, reason: &'static str },
    InvalidBase { reason: &'static str },
    MissingEntry { key: String },
    InvalidManifest { reason: String },
    Json(String),
    Serialization(String),
    Io(String),
}

impl fmt::Display for HydrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyEntry => formatter.write_str("hydration manifest entry is empty"),
            Self::EmptyUrl { field } => {
                write!(formatter, "hydration manifest {field} url is empty")
            }
            Self::InvalidUrl { url, reason } => {
                write!(
                    formatter,
                    "hydration manifest url is not allowed: {reason}: {url}"
                )
            }
            Self::UrlTooLong { url, limit } => {
                write!(
                    formatter,
                    "hydration manifest url exceeded {limit} bytes (size: {}): {url}",
                    url.len()
                )
            }
            Self::TooManyUrls { field, limit } => {
                write!(
                    formatter,
                    "hydration manifest {field} exceeded {limit} entries"
                )
            }
            Self::InvalidStateGlobal { value, reason } => {
                write!(
                    formatter,
                    "hydration manifest state global is not a valid identifier: {reason}: {value}"
                )
            }
            Self::InvalidBase { reason } => {
                write!(formatter, "hydration manifest base is not valid: {reason}")
            }
            Self::MissingEntry { key } => {
                write!(formatter, "vite manifest has no entry for key: {key}")
            }
            Self::InvalidManifest { reason } => {
                write!(formatter, "invalid vite manifest: {reason}")
            }
            Self::Json(message) => write!(formatter, "invalid hydration manifest json: {message}"),
            Self::Serialization(message) => {
                write!(
                    formatter,
                    "hydration manifest serialization failed: {message}"
                )
            }
            Self::Io(message) => write!(formatter, "hydration manifest io error: {message}"),
        }
    }
}

impl std::error::Error for HydrationError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HydrationManifest {
    entry: String,
    modules: Vec<String>,
    preload: Vec<String>,
    styles: Vec<String>,
    state_global: String,
    base: Option<String>,
}

impl HydrationManifest {
    pub fn new(entry: impl Into<String>) -> Result<Self, HydrationError> {
        let entry = entry.into();
        if entry.trim().is_empty() {
            return Err(HydrationError::EmptyEntry);
        }
        validate_url(&entry, None, "entry")?;
        Ok(Self {
            entry,
            modules: Vec::new(),
            preload: Vec::new(),
            styles: Vec::new(),
            state_global: DEFAULT_STATE_GLOBAL.to_owned(),
            base: None,
        })
    }

    pub fn with_module(mut self, module: impl Into<String>) -> Result<Self, HydrationError> {
        if self.modules.len() >= MAX_MODULES {
            return Err(HydrationError::TooManyUrls {
                field: "module",
                limit: MAX_MODULES,
            });
        }
        let module = module.into();
        validate_url(&module, self.base.as_deref(), "module")?;
        self.modules.push(module);
        Ok(self)
    }

    pub fn with_preload(mut self, preload: impl Into<String>) -> Result<Self, HydrationError> {
        if self.preload.len() >= MAX_PRELOAD {
            return Err(HydrationError::TooManyUrls {
                field: "preload",
                limit: MAX_PRELOAD,
            });
        }
        let preload = preload.into();
        validate_url(&preload, self.base.as_deref(), "preload")?;
        self.preload.push(preload);
        Ok(self)
    }

    pub fn with_style(mut self, style: impl Into<String>) -> Result<Self, HydrationError> {
        if self.styles.len() >= MAX_STYLES {
            return Err(HydrationError::TooManyUrls {
                field: "style",
                limit: MAX_STYLES,
            });
        }
        let style = style.into();
        validate_url(&style, self.base.as_deref(), "style")?;
        self.styles.push(style);
        Ok(self)
    }

    pub fn with_base(mut self, base: impl Into<String>) -> Result<Self, HydrationError> {
        let base = normalize_base(&base.into())?;
        validate_url(&self.entry, Some(&base), "entry")?;
        for module in &self.modules {
            validate_url(module, Some(&base), "module")?;
        }
        for preload in &self.preload {
            validate_url(preload, Some(&base), "preload")?;
        }
        for style in &self.styles {
            validate_url(style, Some(&base), "style")?;
        }
        self.base = Some(base);
        Ok(self)
    }

    pub fn with_state_global(
        mut self,
        state_global: impl Into<String>,
    ) -> Result<Self, HydrationError> {
        let state_global = state_global.into();
        validate_state_global(&state_global)?;
        self.state_global = state_global;
        Ok(self)
    }

    pub fn from_json(json: &str) -> Result<Self, HydrationError> {
        let raw: ManifestJson =
            serde_json::from_str(json).map_err(|error| HydrationError::Json(error.to_string()))?;
        let mut manifest = Self::new(raw.entry)?;
        if let Some(base) = raw.base {
            manifest = manifest.with_base(base)?;
        }
        if let Some(state_global) = raw.state_global {
            manifest = manifest.with_state_global(state_global)?;
        }
        for module in raw.modules {
            manifest = manifest.with_module(module)?;
        }
        for preload in raw.preload {
            manifest = manifest.with_preload(preload)?;
        }
        for style in raw.styles {
            manifest = manifest.with_style(style)?;
        }
        Ok(manifest)
    }

    pub fn to_json(&self) -> Result<String, HydrationError> {
        serde_json::to_string(self)
            .map_err(|error| HydrationError::Serialization(error.to_string()))
    }

    /// Builds a manifest from a Vite `manifest.json`.
    ///
    /// `entry_key` is matched against chunk keys, then `src`, then `name`; when it does not
    /// match, the first chunk with `isEntry` is used. `base` is an optional relative prefix
    /// such as `/` or `/app/`, normalized without duplicate slashes. Every asset URL is
    /// rooted at `/` (or `base`) and validated with the same rules as [`HydrationManifest::new`].
    ///
    /// Static import chunks become `preload` entries, entry and imported CSS become `styles`.
    /// `dynamicImports` are intentionally ignored: they belong to lazy routes and must not be
    /// preloaded for the initial render, so `modules` stays empty.
    pub fn from_vite(
        manifest_json: &str,
        entry_key: &str,
        base: Option<&str>,
    ) -> Result<Self, HydrationError> {
        let chunks: BTreeMap<String, ViteChunk> = serde_json::from_str(manifest_json)
            .map_err(|error| HydrationError::Json(error.to_string()))?;
        let base = normalize_vite_base(base)?;
        let entry_key = select_vite_entry(&chunks, entry_key)?;
        let entry_chunk = chunks
            .get(entry_key)
            .ok_or_else(|| HydrationError::InvalidManifest {
                reason: format!("entry chunk is missing: {entry_key}"),
            })?;
        let entry = vite_asset_url(base.as_deref(), &entry_chunk.file, "entry")?;

        let mut manifest = Self::new(entry)?;
        if let Some(base) = &base {
            manifest = manifest.with_base(base)?;
        }

        let mut seen_urls = HashSet::from([manifest.entry().to_owned()]);
        for css in &entry_chunk.css {
            let url = vite_asset_url(base.as_deref(), css, "style")?;
            if seen_urls.insert(url.clone()) {
                manifest = manifest.with_style(url)?;
            }
        }

        let mut seen_keys: HashSet<&str> = HashSet::from([entry_key]);
        let mut queue: Vec<&str> = Vec::new();
        for import in &entry_chunk.imports {
            if seen_keys.insert(import.as_str()) {
                queue.push(import.as_str());
            }
        }

        let mut next = 0;
        while next < queue.len() {
            let key = queue[next];
            next += 1;
            let chunk = chunks
                .get(key)
                .ok_or_else(|| HydrationError::InvalidManifest {
                    reason: format!("imports reference an unknown chunk: {key}"),
                })?;
            let url = vite_asset_url(base.as_deref(), &chunk.file, "preload")?;
            if seen_urls.insert(url.clone()) {
                manifest = manifest.with_preload(url)?;
            }
            for css in &chunk.css {
                let url = vite_asset_url(base.as_deref(), css, "style")?;
                if seen_urls.insert(url.clone()) {
                    manifest = manifest.with_style(url)?;
                }
            }
            for import in &chunk.imports {
                if seen_keys.insert(import.as_str()) {
                    queue.push(import.as_str());
                }
            }
        }

        Ok(manifest)
    }

    /// Reads a Vite `manifest.json` from disk and delegates to [`HydrationManifest::from_vite`].
    pub fn from_vite_file(
        path: impl AsRef<Path>,
        entry_key: &str,
        base: Option<&str>,
    ) -> Result<Self, HydrationError> {
        let json =
            std::fs::read_to_string(path).map_err(|error| HydrationError::Io(error.to_string()))?;
        Self::from_vite(&json, entry_key, base)
    }

    pub fn entry(&self) -> &str {
        &self.entry
    }

    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    pub fn preload(&self) -> &[String] {
        &self.preload
    }

    pub fn styles(&self) -> &[String] {
        &self.styles
    }

    pub fn state_global(&self) -> &str {
        &self.state_global
    }

    pub fn base(&self) -> Option<&str> {
        self.base.as_deref()
    }

    pub fn resource_tags(&self) -> String {
        let mut output = String::new();
        let entry = resolve_url(&self.entry, self.base.as_deref());
        let mut seen = Vec::new();
        for url in self.preload.iter().chain(self.modules.iter()) {
            let Some(resolved) = resolve_url(url, self.base.as_deref()) else {
                continue;
            };
            if entry.as_deref() == Some(resolved.as_str()) {
                continue;
            }
            if seen.iter().any(|seen: &String| seen == &resolved) {
                continue;
            }
            seen.push(resolved.clone());
            output.push_str("<link rel=\"modulepreload\" href=\"");
            escape_html_into(&mut output, &resolved);
            output.push_str("\">");
        }
        for style in &self.styles {
            let Some(resolved) = resolve_url(style, self.base.as_deref()) else {
                continue;
            };
            if seen.iter().any(|seen: &String| seen == &resolved) {
                continue;
            }
            seen.push(resolved.clone());
            output.push_str("<link rel=\"stylesheet\" href=\"");
            escape_html_into(&mut output, &resolved);
            output.push_str("\">");
        }
        if let Some(entry) = entry {
            output.push_str("<script type=\"module\" src=\"");
            escape_html_into(&mut output, &entry);
            output.push_str("\"></script>");
        }
        output
    }

    pub fn state_script(&self, state_json: &str, nonce: Option<&str>) -> String {
        if self.state_global == DEFAULT_STATE_GLOBAL {
            return hydration_script_with_nonce(state_json, nonce);
        }
        let mut output = String::with_capacity(state_json.len() + self.state_global.len() + 32);
        output.push_str("<script");
        if let Some(nonce) = nonce.filter(|nonce| !nonce.is_empty()) {
            output.push_str(" nonce=\"");
            escape_html_into(&mut output, nonce);
            output.push('"');
        }
        output.push_str(">globalThis.");
        output.push_str(&self.state_global);
        output.push('=');
        escape_json_for_script_into(state_json, &mut output);
        output.push_str(";</script>");
        output
    }

    pub fn script_tags(&self, state_json: &str, nonce: Option<&str>) -> String {
        let mut output = self.resource_tags();
        output.push_str(&self.state_script(state_json, nonce));
        output
    }
}

#[derive(Deserialize)]
struct ManifestJson {
    entry: String,
    #[serde(default)]
    modules: Vec<String>,
    #[serde(default)]
    preload: Vec<String>,
    #[serde(default)]
    styles: Vec<String>,
    #[serde(default)]
    state_global: Option<String>,
    #[serde(default)]
    base: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViteChunk {
    file: String,
    #[serde(default)]
    src: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    is_entry: bool,
    #[serde(default)]
    imports: Vec<String>,
    #[serde(default)]
    css: Vec<String>,
}

fn select_vite_entry<'a>(
    chunks: &'a BTreeMap<String, ViteChunk>,
    entry_key: &str,
) -> Result<&'a str, HydrationError> {
    let by_key = chunks.get_key_value(entry_key).map(|(key, _)| key.as_str());
    if let Some(key) = by_key {
        return Ok(key);
    }

    if !entry_key.is_empty() {
        let by_src = chunks
            .iter()
            .find(|(_, chunk)| chunk.src.as_deref() == Some(entry_key))
            .map(|(key, _)| key.as_str());
        if let Some(key) = by_src {
            return Ok(key);
        }

        let by_name = chunks
            .iter()
            .find(|(_, chunk)| chunk.name.as_deref() == Some(entry_key))
            .map(|(key, _)| key.as_str());
        if let Some(key) = by_name {
            return Ok(key);
        }
    }

    let by_entry = chunks
        .iter()
        .find(|(_, chunk)| chunk.is_entry)
        .map(|(key, _)| key.as_str());
    if let Some(key) = by_entry {
        return Ok(key);
    }

    Err(HydrationError::MissingEntry {
        key: entry_key.to_owned(),
    })
}

fn normalize_vite_base(base: Option<&str>) -> Result<Option<String>, HydrationError> {
    let Some(base) = base else {
        return Ok(None);
    };
    let base = base.trim();
    if base.is_empty() {
        return Ok(None);
    }
    if base
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(HydrationError::InvalidBase {
            reason: "base contains whitespace or control characters",
        });
    }
    if base.len() > MAX_URL_BYTES {
        return Err(HydrationError::UrlTooLong {
            url: base.to_owned(),
            limit: MAX_URL_BYTES,
        });
    }
    if split_scheme(base).is_some() || base.starts_with("//") {
        return Err(HydrationError::InvalidBase {
            reason: "base must be a relative path",
        });
    }
    if base.contains(['?', '#', '\\']) {
        return Err(HydrationError::InvalidBase {
            reason: "base must not contain a query, fragment or backslash",
        });
    }
    let mut segments = Vec::new();
    for part in base.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(HydrationError::InvalidBase {
                    reason: "base escapes the root",
                })
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return Ok(None);
    }
    let normalized = format!("/{}", segments.join("/"));
    normalize_base(&normalized)?;
    Ok(Some(normalized))
}

fn vite_asset_url(
    base: Option<&str>,
    file: &str,
    field: &'static str,
) -> Result<String, HydrationError> {
    let file = file.trim();
    if file.is_empty() {
        return Err(HydrationError::EmptyUrl { field });
    }
    validate_url(file, None, field)?;
    if split_scheme(file).is_some() || file.starts_with('/') {
        return Err(HydrationError::InvalidUrl {
            url: file.to_owned(),
            reason: "vite asset paths must be relative",
        });
    }

    let mut path = String::with_capacity(file.len() + base.map_or(1, str::len) + 1);
    if let Some(base) = base {
        path.push_str(base);
    }
    path.push('/');
    let mut first = true;
    for part in file.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(HydrationError::InvalidUrl {
                    url: file.to_owned(),
                    reason: "path escapes the root",
                })
            }
            other => {
                if !first {
                    path.push('/');
                }
                path.push_str(other);
                first = false;
            }
        }
    }
    validate_url(&path, None, field)?;
    Ok(path)
}

fn validate_url(
    value: &str,
    base: Option<&str>,
    field: &'static str,
) -> Result<(), HydrationError> {
    if value.trim().is_empty() {
        return Err(HydrationError::EmptyUrl { field });
    }
    if value.len() > MAX_URL_BYTES {
        return Err(HydrationError::UrlTooLong {
            url: value.to_owned(),
            limit: MAX_URL_BYTES,
        });
    }
    validate_url_characters(value)?;

    if let Some((scheme, rest)) = split_scheme(value) {
        if !scheme.eq_ignore_ascii_case("https") {
            return Err(HydrationError::InvalidUrl {
                url: value.to_owned(),
                reason: "only https absolute urls are allowed",
            });
        }
        let host = rest
            .strip_prefix("//")
            .and_then(|rest| rest.split(['/', '?', '#']).next());
        if host.is_none_or(str::is_empty) {
            return Err(HydrationError::InvalidUrl {
                url: value.to_owned(),
                reason: "https url has no host",
            });
        }
        return Ok(());
    }

    if value.starts_with("//") {
        return Err(HydrationError::InvalidUrl {
            url: value.to_owned(),
            reason: "protocol-relative urls are not allowed",
        });
    }

    relative_segments(value, base, field).map(|_| ())
}

fn validate_url_characters(value: &str) -> Result<(), HydrationError> {
    if let Some(character) = value
        .chars()
        .find(|character| character.is_control() || character.is_whitespace())
    {
        return Err(HydrationError::InvalidUrl {
            url: value.to_owned(),
            reason: if character == ' ' {
                "whitespace is not allowed"
            } else {
                "control characters are not allowed"
            },
        });
    }
    if value.contains('\\') {
        return Err(HydrationError::InvalidUrl {
            url: value.to_owned(),
            reason: "backslashes are not allowed",
        });
    }
    Ok(())
}

fn split_scheme(value: &str) -> Option<(&str, &str)> {
    let colon = value.find(':')?;
    let before_delimiter = value
        .find(['/', '?', '#'])
        .is_none_or(|delimiter| colon < delimiter);
    if !before_delimiter {
        return None;
    }
    Some((&value[..colon], &value[colon + 1..]))
}

fn split_path_suffix(value: &str) -> (&str, &str) {
    let index = value.find(['?', '#']).unwrap_or(value.len());
    value.split_at(index)
}

fn normalize_base(base: &str) -> Result<String, HydrationError> {
    if base.trim().is_empty() {
        return Err(HydrationError::InvalidBase {
            reason: "base is empty",
        });
    }
    if base
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(HydrationError::InvalidBase {
            reason: "base contains whitespace or control characters",
        });
    }
    if base.len() > MAX_URL_BYTES {
        return Err(HydrationError::UrlTooLong {
            url: base.to_owned(),
            limit: MAX_URL_BYTES,
        });
    }
    if split_scheme(base).is_some() || base.starts_with("//") {
        return Err(HydrationError::InvalidBase {
            reason: "base must be a relative path",
        });
    }
    if base.contains(['?', '#', '\\']) {
        return Err(HydrationError::InvalidBase {
            reason: "base must not contain a query, fragment or backslash",
        });
    }
    let (prefix, segments) =
        relative_segments(base, None, "base").map_err(|error| match error {
            HydrationError::InvalidUrl { reason, .. } => HydrationError::InvalidBase { reason },
            HydrationError::EmptyUrl { .. } => HydrationError::InvalidBase {
                reason: "base is empty",
            },
            other => other,
        })?;
    let mut output = String::with_capacity(base.len());
    output.push_str(prefix);
    output.push_str(&segments.join("/"));
    Ok(output)
}

fn resolve_url(value: &str, base: Option<&str>) -> Option<String> {
    if let Some((scheme, _)) = split_scheme(value) {
        if scheme.eq_ignore_ascii_case("https") {
            return Some(value.to_owned());
        }
        return None;
    }
    let (prefix, segments) = relative_segments(value, base, "url").ok()?;
    let (_, suffix) = split_path_suffix(value);
    let mut output = String::with_capacity(value.len());
    output.push_str(prefix);
    output.push_str(&segments.join("/"));
    output.push_str(suffix);
    Some(output)
}

fn relative_segments(
    value: &str,
    base: Option<&str>,
    field: &'static str,
) -> Result<(&'static str, Vec<String>), HydrationError> {
    let (path, _) = split_path_suffix(value);
    if path.is_empty() {
        return Err(HydrationError::EmptyUrl { field });
    }

    let absolute = path.starts_with('/');
    let mut prefix = if absolute {
        "/"
    } else if path.starts_with("./") || path == "." {
        "./"
    } else {
        ""
    };

    let mut segments: Vec<String> = Vec::new();
    let mut base_depth = 0usize;
    if !absolute {
        if let Some(base) = base {
            let (base_prefix, base_segments) = relative_segments(base, None, "base")?;
            prefix = base_prefix;
            base_depth = base_segments.len();
            segments = base_segments;
        }
    }

    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if segments.is_empty() {
                    return Err(HydrationError::InvalidUrl {
                        url: value.to_owned(),
                        reason: "path escapes the root",
                    });
                }
                if base_depth > 0 && segments.len() <= base_depth {
                    return Err(HydrationError::InvalidUrl {
                        url: value.to_owned(),
                        reason: "path escapes the base",
                    });
                }
                segments.pop();
            }
            other => segments.push(other.to_owned()),
        }
    }

    if segments.is_empty() {
        return Err(HydrationError::EmptyUrl { field });
    }

    Ok((prefix, segments))
}

fn validate_state_global(value: &str) -> Result<(), HydrationError> {
    if value.is_empty() {
        return Err(HydrationError::InvalidStateGlobal {
            value: value.to_owned(),
            reason: "the identifier is empty",
        });
    }
    if value.len() > MAX_STATE_GLOBAL_BYTES {
        return Err(HydrationError::InvalidStateGlobal {
            value: value.to_owned(),
            reason: "the identifier is too long",
        });
    }
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return Err(HydrationError::InvalidStateGlobal {
            value: value.to_owned(),
            reason: "the identifier is empty",
        });
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return Err(HydrationError::InvalidStateGlobal {
            value: value.to_owned(),
            reason: "the identifier must start with a letter, underscore or dollar sign",
        });
    }
    if let Some(character) = characters.find(|character| {
        !(character.is_ascii_alphanumeric() || *character == '_' || *character == '$')
    }) {
        return Err(HydrationError::InvalidStateGlobal {
            value: value.to_owned(),
            reason: if character.is_control() {
                "the identifier contains control characters"
            } else {
                "the identifier contains an unsupported character"
            },
        });
    }
    Ok(())
}
