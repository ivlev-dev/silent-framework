use std::fmt;

use serde::Serialize;

use crate::js::{JsBundle, JsError, JsLimits, RenderChunk};
use crate::manifest::HydrationManifest;

mod project;

pub use project::{TsxProject, TsxProjectBuilder};

const ENTRY_MODULE: &str = "entry.tsx";
const HARNESS_MODULE: &str = "harness.tsx";
const RUNTIME_MODULE: &str = "@ivlev-dev/silent-core/jsx-runtime";
const CORE_MODULE: &str = "@ivlev-dev/silent-core";
const HARNESS_RENDER: &str = "__silentCall";
const HARNESS_HYDRATE: &str = "__silentHydrate";
const CORE_MODULE_SOURCE: &str = r#"export {
    For,
    Fragment,
    Index,
    Match,
    Show,
    Switch,
    __silentRender,
    __silentRenderMarked,
    attr,
    component,
    innerHtml,
    insert,
    on,
    prop,
    ref,
    setMarkers,
    spread,
    ssrRaw,
    ssrValue,
    style,
    templateHoles,
} from "@ivlev-dev/silent-core/jsx-runtime";
"#;

pub const SILENT_SSR_RUNTIME: &str = r##"
const INSERT_START = "<!--silent-insert-->";
const INSERT_END = "<!--silent-insert-end-->";
const TEMPLATE_PATTERN = /<!--silent-hole-(\d+)-->|data-silent-a-(\d+)=""|data-silent-text=""/g;
const SILENT_COMMENT_PATTERN = /<!--silent-[^>]*-->/g;
const SILENT_ATTR_PATTERN = /\sdata-silent-[A-Za-z0-9_.:-]+(?:="[^"]*"|='[^']*'|=[^\s>]+)?/g;
const UNSAFE_SCHEME = /^(?:javascript|vbscript|data:text\/html)/;
const ESCAPES = {
    "&": "&amp;",
    "<": "&lt;",
    ">": "&gt;",
    "\"": "&quot;",
    "'": "&#39;",
};
const URL_ATTRIBUTES = [
    "action",
    "formaction",
    "href",
    "poster",
    "src",
    "srcset",
    "xlink:href",
];
const FRAGMENT = Symbol.for("silent.fragment");
const MATCH_KEY = "__silentMatch";
let renderMarkers = false;

function escapeText(value) {
    return String(value).replace(/[&<>"']/g, (character) => ESCAPES[character]);
}

function isTextValue(value) {
    if (value === null || value === undefined) {
        return true;
    }
    const type = typeof value;
    return type === "string" || type === "number" || type === "bigint" || type === "boolean";
}

function serializeText(value) {
    if (typeof value === "string") {
        return escapeText(value);
    }
    if (value === null || value === undefined || typeof value === "boolean") {
        return "";
    }
    return String(value);
}

function isRaw(value) {
    return value !== null
        && typeof value === "object"
        && typeof value.__silentRaw === "string";
}

function serializeValue(value) {
    if (value === null || value === undefined) {
        return "";
    }
    const type = typeof value;
    if (type === "string") {
        return escapeText(value);
    }
    if (type === "number" || type === "bigint") {
        return String(value);
    }
    if (type === "boolean") {
        return "";
    }
    if (type === "function") {
        return serializeValue(value());
    }
    if (Array.isArray(value)) {
        let out = "";
        for (let index = 0; index < value.length; index += 1) {
            out += serializeValue(value[index]);
        }
        return out;
    }
    if (typeof value === "object") {
        if (typeof value.__silentRaw === "string") {
            return value.__silentRaw;
        }
        if (typeof value.render === "function") {
            return serializeValue(value.render());
        }
    }
    return escapeText(String(value));
}

function ssrRaw(text) {
    const html = text === null || text === undefined ? "" : String(text);
    const node = { __silentRaw: html };
    node.node = node;
    return node;
}

function ssrValue(value, bare) {
    if (bare === true && isTextValue(value)) {
        return serializeText(value);
    }
    if (isRaw(value)) {
        return bare === true ? value.__silentRaw : INSERT_START + value.__silentRaw + INSERT_END;
    }
    if (isTextValue(value)) {
        return INSERT_START + serializeText(value) + INSERT_END;
    }
    return INSERT_START + serializeValue(value) + INSERT_END;
}

function hyphenateStyleName(name) {
    return String(name)
        .replace(/[A-Z]/g, (character) => "-" + character.toLowerCase())
        .replace(/^ms-/, "-ms-");
}

function normalizeStyle(value) {
    if (value === null || value === undefined || value === false) {
        return "";
    }
    if (typeof value === "string") {
        return value;
    }
    if (Array.isArray(value)) {
        const parts = [];
        for (let index = 0; index < value.length; index += 1) {
            const part = normalizeStyle(value[index]);
            if (part !== "") {
                parts.push(part);
            }
        }
        return parts.join(" ");
    }
    if (typeof value !== "object") {
        return String(value);
    }
    let out = "";
    for (const name of Object.keys(value)) {
        const raw = value[name];
        if (raw === null || raw === undefined || raw === false || raw === "") {
            continue;
        }
        const text = String(raw);
        if (text.includes("<") || text.includes("expression(")) {
            continue;
        }
        out += hyphenateStyleName(name) + ": " + text + "; ";
    }
    return out.trim();
}

function normalizeClass(value) {
    if (value === null || value === undefined || value === false) {
        return "";
    }
    if (typeof value === "string" || typeof value === "number") {
        return String(value);
    }
    if (Array.isArray(value)) {
        const parts = [];
        for (let index = 0; index < value.length; index += 1) {
            const part = normalizeClass(value[index]);
            if (part !== "") {
                parts.push(part);
            }
        }
        return parts.join(" ");
    }
    if (typeof value === "object") {
        let out = "";
        for (const name of Object.keys(value)) {
            if (value[name]) {
                out += out === "" ? name : " " + name;
            }
        }
        return out;
    }
    return String(value);
}

function isSafeAttributeName(name) {
    return typeof name === "string"
        && /^[A-Za-z_:][-A-Za-z0-9_:.]*$/.test(name)
        && !/^on/i.test(name);
}

function sanitizeUrl(name, value) {
    const attribute = String(name).toLowerCase();
    let url = false;
    for (let index = 0; index < URL_ATTRIBUTES.length; index += 1) {
        if (URL_ATTRIBUTES[index] === attribute) {
            url = true;
            break;
        }
    }
    if (!url) {
        return value;
    }
    const compact = String(value).replace(/[\u0000-\u0020]+/g, "").toLowerCase();
    return UNSAFE_SCHEME.test(compact) ? "" : value;
}

function parseTemplate(html) {
    const parts = [];
    const owners = new Map();
    const markers = renderMarkers;
    let holes = 0;
    let attrs = 0;
    let contents = 0;
    let last = 0;
    TEMPLATE_PATTERN.lastIndex = 0;
    let match = TEMPLATE_PATTERN.exec(html);
    while (match !== null) {
        if (match[1] !== undefined) {
            const text = html.slice(last, match.index);
            if (text !== "") {
                parts.push({ text });
            }
            const index = Number(match[1]);
            holes = Math.max(holes, index + 1);
            parts.push({ hole: index });
            last = TEMPLATE_PATTERN.lastIndex;
        } else if (match[2] !== undefined) {
            const stop = markers ? TEMPLATE_PATTERN.lastIndex : match.index;
            let text = html.slice(last, stop);
            if (!markers && text.length > 0 && /\s$/.test(text)) {
                text = text.slice(0, text.length - 1);
            }
            if (text !== "") {
                parts.push({ text });
            }
            const index = Number(match[2]);
            attrs = Math.max(attrs, index + 1);
            parts.push({ attr: index });
            last = TEMPLATE_PATTERN.lastIndex;
        } else {
            const tagStart = html.lastIndexOf("<", match.index);
            const tagEnd = html.indexOf(">", TEMPLATE_PATTERN.lastIndex);
            if (tagEnd === -1) {
                const text = html.slice(match.index, TEMPLATE_PATTERN.lastIndex);
                if (text !== "") {
                    parts.push({ text });
                }
                last = TEMPLATE_PATTERN.lastIndex;
            } else {
                const tag = markers
                    ? html.slice(last, tagEnd + 1)
                    : html.slice(last, match.index) + html.slice(TEMPLATE_PATTERN.lastIndex, tagEnd + 1);
                if (tag !== "") {
                    parts.push({ text: tag });
                }
                const index = contents;
                contents += 1;
                parts.push({ content: index });
                const ownerTag = tagStart === -1 ? "" : html.slice(tagStart, tagEnd + 1);
                const owner = /data-silent-a-(\d+)/.exec(ownerTag);
                if (owner !== null) {
                    owners.set(Number(owner[1]), index);
                }
                last = tagEnd + 1;
                TEMPLATE_PATTERN.lastIndex = last;
            }
        }
        match = TEMPLATE_PATTERN.exec(html);
    }
    if (last < html.length) {
        parts.push({ text: html.slice(last) });
    }
    return { parts, owners, holes, attrs, markers };
}

function renderTemplate(parsed, state) {
    let out = "";
    for (let index = 0; index < parsed.parts.length; index += 1) {
        const part = parsed.parts[index];
        if (part.text !== undefined) {
            out += part.text;
        } else if (part.hole !== undefined) {
            const value = state.holes.get(part.hole);
            if (value !== undefined) {
                out += value;
            }
            if (parsed.markers) {
                out += "<!--silent-hole-" + part.hole + "-->";
            }
        } else if (part.attr !== undefined) {
            const value = state.attrs.get(part.attr);
            if (value !== undefined) {
                for (let entry = 0; entry < value.length; entry += 1) {
                    out += value[entry].text;
                }
            }
        } else if (part.content !== undefined) {
            const value = state.contents.get(part.content);
            if (value !== undefined) {
                out += value;
            }
        }
    }
    return out;
}

function setAttribute(parsed, state, index, name, rawValue) {
    const value = typeof rawValue === "function" ? rawValue() : rawValue;
    if (name === "innerHTML") {
        const content = parsed.owners.get(index);
        if (content === undefined) {
            throw new Error("innerHTML поддерживается только внутри элемента");
        }
        state.contents.set(content, value === null || value === undefined ? "" : String(value));
        state.attrs.delete(index);
        return;
    }
    if (name === "textContent") {
        const content = parsed.owners.get(index);
        if (content === undefined) {
            throw new Error("textContent поддерживается только внутри элемента");
        }
        state.contents.set(content, serializeText(value));
        state.attrs.delete(index);
        return;
    }
    const attribute = name === "className" ? "class" : name;
    if (value === null || value === undefined || value === false) {
        writeAttribute(state, index, attribute, "");
        return;
    }
    if (!isSafeAttributeName(attribute)) {
        writeAttribute(state, index, attribute, "");
        return;
    }
    if (attribute === "style") {
        const text = normalizeStyle(value);
        writeAttribute(
            state,
            index,
            attribute,
            text === "" ? "" : " style=\"" + escapeText(text) + "\"",
        );
        return;
    }
    if (attribute === "class") {
        const text = normalizeClass(value);
        writeAttribute(
            state,
            index,
            attribute,
            text === "" ? "" : " class=\"" + escapeText(text) + "\"",
        );
        return;
    }
    if (value === true) {
        writeAttribute(state, index, attribute, " " + attribute + "=\"\"");
        return;
    }
    const text = sanitizeUrl(attribute, String(value));
    writeAttribute(
        state,
        index,
        attribute,
        " " + attribute + "=\"" + escapeText(text) + "\"",
    );
}

function writeAttribute(state, index, name, text) {
    let entries = state.attrs.get(index);
    if (entries === undefined) {
        entries = [];
    }
    const next = [];
    for (let entry = 0; entry < entries.length; entry += 1) {
        if (entries[entry].name !== name) {
            next.push(entries[entry]);
        }
    }
    if (text !== "") {
        next.push({ name, text });
    }
    if (next.length === 0) {
        state.attrs.delete(index);
    } else {
        state.attrs.set(index, next);
    }
}

function createTemplate(html) {
    const parsed = parseTemplate(html);
    const state = {
        holes: new Map(),
        attrs: new Map(),
        contents: new Map(),
        cache: null,
    };
    const invalidate = () => {
        state.cache = null;
    };
    const node = {};
    Object.defineProperty(node, "__silentRaw", {
        enumerable: true,
        get() {
            if (state.cache === null) {
                state.cache = renderTemplate(parsed, state);
            }
            return state.cache;
        },
    });
    node.node = node;
    const holes = [];
    for (let index = 0; index < parsed.holes; index += 1) {
        const hole = {
            index,
            parentNode: undefined,
            set(value) {
                state.holes.set(index, serializeValue(value));
                invalidate();
            },
            setValue(value) {
                hole.set(value);
            },
        };
        holes.push(hole);
    }
    const attrs = [];
    for (let index = 0; index < parsed.attrs; index += 1) {
        const target = {
            index,
            set(name, value) {
                setAttribute(parsed, state, index, name, value);
                invalidate();
            },
        };
        attrs.push(target);
    }
    return { node, holes, attrs };
}

function templateHoles(html) {
    const source = String(html);
    return function () {
        return createTemplate(source);
    };
}

function insert(parent, accessor, marker) {
    const value = typeof accessor === "function" ? accessor() : accessor;
    if (marker !== null && marker !== undefined && typeof marker.set === "function") {
        marker.set(value);
        return;
    }
    throw new Error("insert() требует шаблонную дырку");
}

function attr(target, name, accessor) {
    target.set(name, accessor);
}

function prop(target, name, accessor) {
    target.set(name, accessor);
}

function style(target, accessor) {
    target.set("style", accessor);
}

function innerHtml(target, accessor) {
    target.set("innerHTML", accessor);
}

function spread(target, accessor) {
    const value = typeof accessor === "function" ? accessor() : accessor;
    if (value === null || value === undefined) {
        return;
    }
    for (const name of Object.keys(value)) {
        if (name === "children" || name === "key" || name === "ref") {
            continue;
        }
        if (/^on/i.test(name)) {
            continue;
        }
        target.set(name === "className" ? "class" : name, value[name]);
    }
}

function on() {}

function ref() {}

function resolveValue(value) {
    let current = value;
    while (typeof current === "function") {
        current = current();
    }
    return current;
}

function truthy(value) {
    return value !== null && value !== undefined && value !== false && value !== 0 && value !== "";
}

function listItems(value) {
    const resolved = resolveValue(value);
    if (resolved === null || resolved === undefined) {
        return [];
    }
    if (Array.isArray(resolved)) {
        return resolved;
    }
    if (typeof resolved === "object" && typeof resolved[Symbol.iterator] === "function") {
        return Array.from(resolved);
    }
    return [];
}

function For(props) {
    const items = listItems(props.each);
    if (items.length === 0) {
        if ("fallback" in props) {
            return ssrRaw(serializeValue(resolveValue(props.fallback)));
        }
        return ssrRaw("");
    }
    let out = "";
    for (let position = 0; position < items.length; position += 1) {
        const index = () => position;
        out += serializeValue(props.children(items[position], index));
    }
    return ssrRaw(out);
}

function Index(props) {
    const items = listItems(props.each);
    if (items.length === 0) {
        if ("fallback" in props) {
            return ssrRaw(serializeValue(resolveValue(props.fallback)));
        }
        return ssrRaw("");
    }
    let out = "";
    for (let position = 0; position < items.length; position += 1) {
        const item = items[position];
        const index = () => position;
        out += serializeValue(props.children(() => item, index));
    }
    return ssrRaw(out);
}

function Show(props) {
    const active = truthy(resolveValue(props.when));
    const value = active ? props.children : props.fallback;
    return ssrRaw(serializeValue(resolveValue(value)));
}

function Match(props) {
    return { [MATCH_KEY]: true, when: props.when, children: props.children };
}

function Switch(props) {
    const children = resolveValue(props.children);
    const branches = Array.isArray(children) ? children : [children];
    for (let position = 0; position < branches.length; position += 1) {
        const branch = branches[position];
        if (branch !== null && typeof branch === "object" && branch[MATCH_KEY] === true) {
            if (truthy(resolveValue(branch.when))) {
                return ssrRaw(serializeValue(resolveValue(branch.children)));
            }
        }
    }
    if ("fallback" in props) {
        return ssrRaw(serializeValue(resolveValue(props.fallback)));
    }
    return ssrRaw("");
}

function component(target, props) {
    if (target === FRAGMENT) {
        return ssrRaw(serializeValue(props.children));
    }
    if (typeof target === "function") {
        const value = target(props);
        if (value !== null && typeof value === "object" && value[MATCH_KEY] === true) {
            return value;
        }
        return ssrRaw(serializeValue(value));
    }
    if (target !== null && typeof target === "object" && typeof target.render === "function") {
        return ssrRaw(serializeValue(target.render(props)));
    }
    throw new Error("TSX-компонент не является функцией");
}

function stripMarkers(html) {
    return html
        .replace(SILENT_COMMENT_PATTERN, "")
        .replace(SILENT_ATTR_PATTERN, "");
}

function setMarkers(enabled) {
    renderMarkers = enabled === true;
}

function __silentRender(value) {
    return stripMarkers(serializeValue(value));
}

function __silentRenderMarked(value) {
    return serializeValue(value);
}

export {
    For,
    FRAGMENT as Fragment,
    Index,
    Match,
    Show,
    Switch,
    __silentRender,
    __silentRenderMarked,
    attr,
    component,
    innerHtml,
    insert,
    on,
    prop,
    ref,
    setMarkers,
    spread,
    ssrRaw,
    ssrValue,
    style,
    templateHoles,
};
"##;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsxOptions {
    filename: String,
    ssr: bool,
    hydrate: bool,
    markers: bool,
    component_export: String,
}

impl TsxOptions {
    pub fn new() -> Self {
        Self {
            filename: "component.tsx".to_owned(),
            ssr: true,
            hydrate: false,
            markers: false,
            component_export: "render".to_owned(),
        }
    }

    pub fn with_filename(mut self, filename: impl Into<String>) -> Self {
        self.filename = filename.into();
        self
    }

    pub fn with_hydrate(mut self, hydrate: bool) -> Self {
        self.hydrate = hydrate;
        self
    }

    pub fn with_ssr(mut self, ssr: bool) -> Self {
        self.ssr = ssr;
        self
    }

    pub fn with_markers(mut self, markers: bool) -> Self {
        self.markers = markers;
        self
    }

    pub fn with_component_export(mut self, component_export: impl Into<String>) -> Self {
        self.component_export = component_export.into();
        self
    }

    pub fn filename(&self) -> &str {
        &self.filename
    }

    pub fn ssr(&self) -> bool {
        self.ssr
    }

    pub fn hydrate(&self) -> bool {
        self.hydrate
    }

    pub fn markers(&self) -> bool {
        self.markers
    }

    pub fn component_export(&self) -> &str {
        &self.component_export
    }
}

impl Default for TsxOptions {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub enum TsxError {
    Transform(String),
    Code(String),
    Js(JsError),
    MissingModule(String),
    Cycle(Vec<String>),
    State(String),
    NoCode,
}

impl fmt::Display for TsxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transform(message) => write!(formatter, "tsx transform failed: {message}"),
            Self::Code(message) => {
                write!(formatter, "tsx compiler produced invalid code: {message}")
            }
            Self::Js(error) => write!(formatter, "tsx render failed: {error}"),
            Self::MissingModule(path) => write!(formatter, "tsx module not found: {path}"),
            Self::Cycle(paths) => write!(formatter, "tsx import cycle: {}", paths.join(" -> ")),
            Self::State(message) => {
                write!(
                    formatter,
                    "tsx hydration state is not valid json: {message}"
                )
            }
            Self::NoCode => formatter.write_str("tsx compiler produced no code"),
        }
    }
}

impl std::error::Error for TsxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Js(error) => Some(error),
            Self::Transform(_)
            | Self::Code(_)
            | Self::MissingModule(_)
            | Self::Cycle(_)
            | Self::State(_)
            | Self::NoCode => None,
        }
    }
}

impl From<JsError> for TsxError {
    fn from(error: JsError) -> Self {
        Self::Js(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPage {
    html: String,
    hydration_script: String,
    state_json: String,
    manifest: Option<HydrationManifest>,
}

impl RenderedPage {
    pub fn html(&self) -> &str {
        &self.html
    }

    pub fn hydration_script(&self) -> &str {
        &self.hydration_script
    }

    pub fn state_json(&self) -> &str {
        &self.state_json
    }

    pub fn manifest(&self) -> Option<&HydrationManifest> {
        self.manifest.as_ref()
    }

    pub fn with_manifest(mut self, manifest: HydrationManifest) -> Self {
        self.manifest = Some(manifest);
        self
    }

    pub fn resource_tags(&self) -> String {
        self.manifest
            .as_ref()
            .map(HydrationManifest::resource_tags)
            .unwrap_or_default()
    }

    pub fn html_with_resource_tags(&self) -> String {
        let tags = self.resource_tags();
        if tags.is_empty() {
            return self.html.clone();
        }
        insert_before_body_close(&self.html, &tags)
    }

    pub fn state_script(&self, nonce: Option<&str>) -> String {
        match &self.manifest {
            Some(manifest) => manifest.state_script(&self.state_json, nonce),
            None => crate::hydration::hydration_script_with_nonce(&self.state_json, nonce),
        }
    }

    pub fn script_tags(&self, nonce: Option<&str>) -> String {
        match &self.manifest {
            Some(manifest) => manifest.script_tags(&self.state_json, nonce),
            None => self.state_script(nonce),
        }
    }

    pub fn into_html(self) -> String {
        let mut output = String::with_capacity(self.html.len() + self.hydration_script.len());
        output.push_str(&self.html);
        output.push_str(&self.hydration_script);
        output
    }

    pub fn into_html_with_manifest(self) -> String {
        self.into_html_with_manifest_and_nonce(None)
    }

    pub fn into_html_with_manifest_and_nonce(self, nonce: Option<&str>) -> String {
        let state_script = self.state_script(nonce);
        let mut output = self.html_with_resource_tags();
        output.push_str(&state_script);
        output
    }

    pub fn into_parts(self) -> (String, String) {
        (self.html, self.hydration_script)
    }
}

fn insert_before_body_close(html: &str, tags: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let Some(index) = lower.rfind("</body>") else {
        let mut output = String::with_capacity(html.len() + tags.len());
        output.push_str(html);
        output.push_str(tags);
        return output;
    };
    let mut output = String::with_capacity(html.len() + tags.len());
    output.push_str(&html[..index]);
    output.push_str(tags);
    output.push_str(&html[index..]);
    output
}

#[derive(Debug)]
pub struct TsxBundle {
    bundle: JsBundle,
    options: TsxOptions,
}

impl TsxBundle {
    pub fn options(&self) -> &TsxOptions {
        &self.options
    }

    pub fn limits(&self) -> JsLimits {
        self.bundle.limits()
    }

    pub fn is_poisoned(&self) -> bool {
        self.bundle.is_poisoned()
    }

    pub fn render(&mut self, function: &str, props_json: &str) -> Result<String, TsxError> {
        if self.options.markers() {
            self.render_hydratable(function, props_json)
        } else {
            self.render_payload(function, props_json, HARNESS_RENDER)
        }
    }

    pub fn render_hydratable(
        &mut self,
        function: &str,
        props_json: &str,
    ) -> Result<String, TsxError> {
        self.render_payload(function, props_json, HARNESS_HYDRATE)
    }

    pub fn render_page(
        &mut self,
        function: &str,
        props_json: &str,
        state_json: &str,
    ) -> Result<RenderedPage, TsxError> {
        let html = self.render_hydratable(function, props_json)?;
        let state: serde_json::Value =
            serde_json::from_str(state_json).map_err(|error| TsxError::State(error.to_string()))?;
        let state =
            serde_json::to_string(&state).map_err(|error| TsxError::State(error.to_string()))?;
        Ok(RenderedPage {
            html,
            hydration_script: crate::hydration::hydration_script(&state),
            state_json: state,
            manifest: None,
        })
    }

    pub fn render_typed<T: Serialize + ?Sized>(
        &mut self,
        function: &str,
        props: &T,
    ) -> Result<String, TsxError> {
        let props_json = serde_json::to_string(props).map_err(|error| {
            TsxError::Js(JsError::InvalidProps {
                message: error.to_string(),
            })
        })?;
        self.render(function, &props_json)
    }

    pub fn render_export(&mut self, props_json: &str) -> Result<String, TsxError> {
        let export = self.options.component_export.clone();
        self.render(&export, props_json)
    }

    pub fn render_export_typed<T: Serialize + ?Sized>(
        &mut self,
        props: &T,
    ) -> Result<String, TsxError> {
        let export = self.options.component_export.clone();
        self.render_typed(&export, props)
    }

    pub fn render_to_writer<W: fmt::Write + ?Sized>(
        &mut self,
        function: &str,
        props_json: &str,
        writer: &mut W,
    ) -> Result<(), TsxError> {
        let harness = self.harness();
        let payload = Self::payload(function, props_json)?;
        self.bundle
            .render_to_writer(harness, &payload, writer)
            .map_err(TsxError::Js)
    }

    pub fn render_to_chunks<F>(
        &mut self,
        function: &str,
        props_json: &str,
        on_chunk: F,
    ) -> Result<(), TsxError>
    where
        F: FnMut(RenderChunk<'_>) -> Result<(), JsError>,
    {
        let harness = self.harness();
        let payload = Self::payload(function, props_json)?;
        self.bundle
            .render_to_chunks(harness, &payload, on_chunk)
            .map_err(TsxError::Js)
    }

    pub(super) fn from_parts(bundle: JsBundle, options: TsxOptions) -> Self {
        Self { bundle, options }
    }

    fn harness(&self) -> &'static str {
        if self.options.markers() {
            HARNESS_HYDRATE
        } else {
            HARNESS_RENDER
        }
    }

    fn render_payload(
        &mut self,
        function: &str,
        props_json: &str,
        harness: &str,
    ) -> Result<String, TsxError> {
        let payload = Self::payload(function, props_json)?;
        self.bundle.render(harness, &payload).map_err(TsxError::Js)
    }

    fn payload(function: &str, props_json: &str) -> Result<String, TsxError> {
        if function.trim().is_empty() {
            return Err(TsxError::Code("render function name is empty".to_owned()));
        }
        let props: serde_json::Value = serde_json::from_str(props_json).map_err(|error| {
            TsxError::Js(JsError::InvalidProps {
                message: error.to_string(),
            })
        })?;
        let payload = serde_json::json!({ "name": function, "props": props });
        serde_json::to_string(&payload).map_err(|error| {
            TsxError::Js(JsError::InvalidProps {
                message: error.to_string(),
            })
        })
    }
}

#[derive(Debug, Clone)]
pub struct TsxRenderer {
    limits: JsLimits,
    options: TsxOptions,
}

impl TsxRenderer {
    pub fn new() -> Self {
        Self::with_limits(JsLimits::default())
    }

    pub fn with_limits(limits: JsLimits) -> Self {
        Self {
            limits,
            options: TsxOptions::new(),
        }
    }

    pub fn with_options(options: TsxOptions) -> Self {
        Self {
            limits: JsLimits::default(),
            options,
        }
    }

    pub fn with_limits_and_options(limits: JsLimits, options: TsxOptions) -> Self {
        Self { limits, options }
    }

    pub fn limits(&self) -> JsLimits {
        self.limits
    }

    pub fn options(&self) -> &TsxOptions {
        &self.options
    }

    pub fn compile(&self, source: &str) -> Result<TsxBundle, TsxError> {
        self.compile_with(source, &self.options)
    }

    pub fn compile_with(&self, source: &str, options: &TsxOptions) -> Result<TsxBundle, TsxError> {
        validate_component_export(options)?;
        let code = transform_source(source, options.filename(), options.ssr(), options.hydrate())?;
        let harness = harness_source(ENTRY_MODULE)?;
        let mut bundle = JsBundle::from_module_with_limits(HARNESS_MODULE, harness, self.limits)
            .and_then(|bundle| bundle.with_module(ENTRY_MODULE, code))
            .and_then(|bundle| bundle.with_module(RUNTIME_MODULE, SILENT_SSR_RUNTIME))
            .and_then(|bundle| bundle.with_module(CORE_MODULE, CORE_MODULE_SOURCE))?;
        bundle.precompile()?;

        Ok(TsxBundle::from_parts(bundle, options.clone()))
    }
}

impl Default for TsxRenderer {
    fn default() -> Self {
        Self::new()
    }
}

fn is_valid_export(name: &str) -> bool {
    let mut characters = name.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    characters
        .all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '$')
}

fn validate_component_export(options: &TsxOptions) -> Result<(), TsxError> {
    let export = options.component_export.trim();
    if export.is_empty() {
        return Err(TsxError::Code("component export name is empty".to_owned()));
    }
    if !is_valid_export(export) {
        return Err(TsxError::Code(format!(
            "component export must be an identifier: {export}"
        )));
    }
    Ok(())
}

fn transform_source(
    source: &str,
    filename: &str,
    ssr: bool,
    hydrate: bool,
) -> Result<String, TsxError> {
    let options_json = ssr_options_json(ssr, hydrate);
    let index_json = serde_json::to_string(&silent_transform::Index::default())
        .map_err(|error| TsxError::Code(error.to_string()))?;
    let transformed = silent_transform::transform(source, filename, &options_json, &index_json)
        .map_err(|message| TsxError::Transform(format!("{filename}: {message}")))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&transformed).map_err(|error| TsxError::Code(error.to_string()))?;
    let code = parsed
        .get("code")
        .and_then(serde_json::Value::as_str)
        .ok_or(TsxError::NoCode)?;
    if code.trim().is_empty() {
        return Err(TsxError::Transform(format!(
            "{filename}: compiler produced no code"
        )));
    }
    Ok(code.to_owned())
}

fn ssr_options_json(ssr: bool, hydrate: bool) -> String {
    serde_json::json!({
        "ssr": ssr,
        "hydrate": hydrate,
        "mvvm": "allow",
        "di": "allow",
    })
    .to_string()
}

fn harness_source(entry: &str) -> Result<String, TsxError> {
    let entry = serde_json::to_string(entry)
        .map_err(|error| TsxError::Code(format!("invalid entry module: {error}")))?;
    Ok(format!(
        r#"
import * as __silentEntry from {entry};
import {{ __silentRender, __silentRenderMarked, setMarkers }} from "{RUNTIME_MODULE}";

function __silentInvoke(target, props) {{
    if (typeof target !== "function") {{
        throw new TypeError("TSX module does not export a render function");
    }}
    return target(props);
}}

function __silentRequest(payload) {{
    return payload === null || payload === undefined ? {{}} : payload;
}}

export function {HARNESS_RENDER}(payload) {{
    const request = __silentRequest(payload);
    return __silentRender(__silentInvoke(__silentEntry[request.name], request.props));
}}

export function {HARNESS_HYDRATE}(payload) {{
    const request = __silentRequest(payload);
    setMarkers(true);
    try {{
        return __silentRenderMarked(__silentInvoke(__silentEntry[request.name], request.props));
    }} finally {{
        setMarkers(false);
    }}
}}
"#
    ))
}
