use crate::depth::Depth;
use crate::error::{DavError, Result};
use crate::lock::{LockScope, LockType};
use crate::name::{PropertyName, DAV_NAMESPACE};
use crate::xml::{escape_attr, escape_text};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    code: u16,
    reason: String,
}

impl Status {
    pub fn new(code: u16, reason: impl Into<String>) -> Result<Self> {
        if !(100..=599).contains(&code) {
            return Err(DavError::InvalidStatus);
        }
        let reason = reason.into();
        if reason
            .chars()
            .any(|ch| ch == '\r' || ch == '\n' || ch == '\0')
        {
            return Err(DavError::InvalidStatus);
        }
        Ok(Self { code, reason })
    }

    pub fn ok() -> Self {
        Self::coded(200, "OK")
    }

    pub fn created() -> Self {
        Self::coded(201, "Created")
    }

    pub fn no_content() -> Self {
        Self::coded(204, "No Content")
    }

    pub fn bad_request() -> Self {
        Self::coded(400, "Bad Request")
    }

    pub fn forbidden() -> Self {
        Self::coded(403, "Forbidden")
    }

    pub fn not_found() -> Self {
        Self::coded(404, "Not Found")
    }

    pub fn conflict() -> Self {
        Self::coded(409, "Conflict")
    }

    pub fn precondition_failed() -> Self {
        Self::coded(412, "Precondition Failed")
    }

    pub fn locked() -> Self {
        Self::coded(423, "Locked")
    }

    pub fn failed_dependency() -> Self {
        Self::coded(424, "Failed Dependency")
    }

    pub fn method_not_allowed() -> Self {
        Self::coded(405, "Method Not Allowed")
    }

    pub fn multi_status() -> Self {
        Self::coded(207, "Multi-Status")
    }

    pub fn uri_too_long() -> Self {
        Self::coded(414, "URI Too Long")
    }

    pub fn insufficient_storage() -> Self {
        Self::coded(507, "Insufficient Storage")
    }

    pub fn bad_gateway() -> Self {
        Self::coded(502, "Bad Gateway")
    }

    pub fn from_code(code: u16) -> Option<Self> {
        let reason = match code {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            207 => "Multi-Status",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            412 => "Precondition Failed",
            414 => "URI Too Long",
            502 => "Bad Gateway",
            423 => "Locked",
            424 => "Failed Dependency",
            507 => "Insufficient Storage",
            _ => return None,
        };
        Some(Self::coded(code, reason))
    }

    fn coded(code: u16, reason: &'static str) -> Self {
        Self {
            code,
            reason: reason.to_string(),
        }
    }

    pub fn code(&self) -> u16 {
        self.code
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    fn line(&self) -> String {
        format!("HTTP/1.1 {} {}", self.code, self.reason)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropValue {
    Empty,
    Text(String),
    Xml(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DavProperty {
    name: PropertyName,
    value: PropValue,
}

impl DavProperty {
    pub fn new(name: PropertyName, value: PropValue) -> Self {
        Self { name, value }
    }

    pub fn empty(name: PropertyName) -> Self {
        Self {
            name,
            value: PropValue::Empty,
        }
    }

    pub fn text(name: PropertyName, value: impl Into<String>) -> Self {
        Self {
            name,
            value: PropValue::Text(value.into()),
        }
    }

    pub fn xml(name: PropertyName, value: impl Into<String>) -> Self {
        Self {
            name,
            value: PropValue::Xml(value.into()),
        }
    }

    pub fn lockdiscovery(discovery: &LockDiscovery) -> Result<Self> {
        Ok(Self::xml(
            PropertyName::dav("lockdiscovery")?,
            discovery.to_xml(),
        ))
    }

    pub fn name(&self) -> &PropertyName {
        &self.name
    }

    pub fn value(&self) -> &PropValue {
        &self.value
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropStat {
    pub status: Status,
    pub properties: Vec<DavProperty>,
}

impl PropStat {
    pub fn new(status: Status) -> Self {
        Self {
            status,
            properties: Vec::new(),
        }
    }

    pub fn with_property(mut self, property: DavProperty) -> Self {
        self.properties.push(property);
        self
    }

    pub fn add(&mut self, property: DavProperty) {
        self.properties.push(property);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiStatusResponse {
    pub href: String,
    pub propstats: Vec<PropStat>,
}

impl MultiStatusResponse {
    pub fn new(href: impl Into<String>) -> Result<Self> {
        let href = href.into();
        if href.is_empty() || href.chars().any(|ch| ch.is_control()) {
            return Err(DavError::InvalidHref);
        }
        Ok(Self {
            href,
            propstats: Vec::new(),
        })
    }

    pub fn with_propstat(mut self, propstat: PropStat) -> Self {
        self.propstats.push(propstat);
        self
    }

    pub fn add_propstat(&mut self, propstat: PropStat) {
        self.propstats.push(propstat);
    }

    pub fn add_property(&mut self, status: Status, property: DavProperty) {
        if let Some(propstat) = self
            .propstats
            .iter_mut()
            .find(|entry| entry.status == status)
        {
            propstat.properties.push(property);
            return;
        }
        self.propstats.push(PropStat {
            status,
            properties: vec![property],
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MultiStatus {
    pub responses: Vec<MultiStatusResponse>,
}

impl MultiStatus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_response(mut self, response: MultiStatusResponse) -> Self {
        self.responses.push(response);
        self
    }

    pub fn add(&mut self, response: MultiStatusResponse) {
        self.responses.push(response);
    }

    pub fn add_response(&mut self, response: MultiStatusResponse) {
        self.responses.push(response);
    }

    pub fn to_xml(&self) -> String {
        let mut out = String::from(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n",
        );
        let mut namespaces = Namespaces::new();
        for response in &self.responses {
            write_response(&mut out, &mut namespaces, response);
        }
        out.push_str("</D:multistatus>\n");
        out
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.to_xml().into_bytes()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveLock {
    pub scope: LockScope,
    pub lock_type: LockType,
    pub depth: Depth,
    pub owner: Option<String>,
    pub timeout: Option<String>,
    pub lock_token: String,
    pub lock_root: Option<String>,
}

impl ActiveLock {
    pub fn new(scope: LockScope, depth: Depth, lock_token: impl Into<String>) -> Result<Self> {
        let lock_token = lock_token.into();
        if lock_token.is_empty() || lock_token.chars().any(char::is_control) {
            return Err(DavError::InvalidHref);
        }
        Ok(Self {
            scope,
            lock_type: LockType::Write,
            depth,
            owner: None,
            timeout: None,
            lock_token,
            lock_root: None,
        })
    }

    pub fn with_owner(mut self, owner: impl Into<String>) -> Self {
        self.owner = Some(owner.into());
        self
    }

    pub fn with_timeout(mut self, timeout: impl Into<String>) -> Self {
        self.timeout = Some(timeout.into());
        self
    }

    pub fn with_root(mut self, root: impl Into<String>) -> Self {
        self.lock_root = Some(root.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LockDiscovery {
    pub locks: Vec<ActiveLock>,
}

impl LockDiscovery {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_lock(mut self, lock: ActiveLock) -> Self {
        self.locks.push(lock);
        self
    }

    pub fn add(&mut self, lock: ActiveLock) {
        self.locks.push(lock);
    }

    pub fn to_xml(&self) -> String {
        let mut out = String::from("<D:lockdiscovery>");
        for lock in &self.locks {
            out.push_str("<D:activelock>");
            out.push_str(&format!(
                "<D:locktype><D:{}/></D:locktype>",
                lock.lock_type.as_str()
            ));
            out.push_str(&format!(
                "<D:lockscope><D:{}/></D:lockscope>",
                lock.scope.as_str()
            ));
            out.push_str(&format!("<D:depth>{}</D:depth>", lock.depth.as_str()));
            if let Some(owner) = &lock.owner {
                out.push_str("<D:owner>");
                out.push_str(owner);
                out.push_str("</D:owner>");
            }
            if let Some(timeout) = &lock.timeout {
                out.push_str("<D:timeout>");
                escape_text(&mut out, timeout);
                out.push_str("</D:timeout>");
            }
            out.push_str("<D:locktoken><D:href>");
            escape_text(&mut out, &lock.lock_token);
            out.push_str("</D:href></D:locktoken>");
            if let Some(root) = &lock.lock_root {
                out.push_str("<D:lockroot><D:href>");
                escape_text(&mut out, root);
                out.push_str("</D:href></D:lockroot>");
            }
            out.push_str("</D:activelock>");
        }
        out.push_str("</D:lockdiscovery>");
        out
    }
}

struct Namespaces {
    entries: Vec<(String, String)>,
    next: usize,
}

impl Namespaces {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            next: 0,
        }
    }

    fn prefix(&mut self, namespace: &str) -> String {
        if namespace == DAV_NAMESPACE {
            return String::from("D");
        }
        if let Some((_, prefix)) = self.entries.iter().find(|(value, _)| value == namespace) {
            return prefix.clone();
        }
        self.next += 1;
        let prefix = format!("ns{}", self.next);
        self.entries.push((namespace.to_string(), prefix.clone()));
        prefix
    }
}

fn write_response(out: &mut String, namespaces: &mut Namespaces, response: &MultiStatusResponse) {
    out.push_str("  <D:response>\n    <D:href>");
    escape_text(out, &response.href);
    out.push_str("</D:href>\n");
    for propstat in &response.propstats {
        write_propstat(out, namespaces, propstat);
    }
    out.push_str("  </D:response>\n");
}

fn write_propstat(out: &mut String, namespaces: &mut Namespaces, propstat: &PropStat) {
    out.push_str("    <D:propstat>\n      <D:prop>\n");
    for property in &propstat.properties {
        write_property(out, namespaces, property);
    }
    out.push_str("      </D:prop>\n      <D:status>");
    escape_text(out, &propstat.status.line());
    out.push_str("</D:status>\n    </D:propstat>\n");
}

fn write_property(out: &mut String, namespaces: &mut Namespaces, property: &DavProperty) {
    let Some(namespace) = property.name.namespace() else {
        write_element(out, None, None, property.name.local(), &property.value);
        return;
    };
    let prefix = namespaces.prefix(namespace);
    write_element(
        out,
        Some(&prefix),
        Some(namespace),
        property.name.local(),
        &property.value,
    );
}

fn write_element(
    out: &mut String,
    prefix: Option<&str>,
    namespace: Option<&str>,
    local: &str,
    value: &PropValue,
) {
    let qualifier = prefix.map(|value| format!("{value}:")).unwrap_or_default();
    out.push_str("        <");
    out.push_str(&qualifier);
    out.push_str(local);
    if let (Some(prefix), Some(namespace)) = (prefix, namespace) {
        if prefix != "D" {
            out.push_str(" xmlns:");
            out.push_str(prefix);
            out.push_str("=\"");
            escape_attr(out, namespace);
            out.push('"');
        }
    }
    match value {
        PropValue::Empty => {
            out.push_str("/>\n");
        }
        PropValue::Text(text) => {
            out.push('>');
            escape_text(out, text);
            out.push_str(&format!("</{qualifier}{local}>\n"));
        }
        PropValue::Xml(xml) => {
            out.push('>');
            out.push_str(xml);
            out.push_str(&format!("</{qualifier}{local}>\n"));
        }
    }
}
