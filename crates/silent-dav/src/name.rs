use std::fmt;

use crate::error::{DavError, Result};

pub const DAV_NAMESPACE: &str = "DAV:";

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PropertyName {
    namespace: Option<String>,
    local: String,
}

impl PropertyName {
    pub fn new(namespace: Option<&str>, local: &str) -> Result<Self> {
        if !is_ncname(local) {
            return Err(DavError::InvalidLocalName);
        }
        let namespace = namespace
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        Ok(Self {
            namespace,
            local: local.to_string(),
        })
    }

    pub fn dav(local: &str) -> Result<Self> {
        Self::new(Some(DAV_NAMESPACE), local)
    }

    pub fn unqualified(local: &str) -> Result<Self> {
        Self::new(None, local)
    }

    pub fn namespace(&self) -> Option<&str> {
        self.namespace.as_deref()
    }

    pub fn local(&self) -> &str {
        &self.local
    }

    pub fn is_dav(&self) -> bool {
        self.namespace.as_deref() == Some(DAV_NAMESPACE)
    }

    pub fn is_dav_named(&self, local: &str) -> bool {
        self.is_dav() && self.local == local
    }
}

impl fmt::Display for PropertyName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.namespace {
            Some(namespace) => write!(f, "{{{namespace}}}{}", self.local),
            None => f.write_str(&self.local),
        }
    }
}

fn is_ncname(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if is_name_start(first) => chars.all(is_name_char),
        _ => false,
    }
}

fn is_name_start(value: char) -> bool {
    value == '_' || value.is_alphabetic()
}

fn is_name_char(value: char) -> bool {
    is_name_start(value) || value.is_ascii_digit() || matches!(value, '-' | '.' | '\u{B7}')
}
