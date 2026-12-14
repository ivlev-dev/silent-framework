use std::time::Duration;

use crate::context::RequestContext;
use crate::handler::BoxFuture;
use crate::middleware::{Middleware, Next};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HstsConfig {
    pub max_age: Duration,
    pub include_subdomains: bool,
    pub preload: bool,
}

impl Default for HstsConfig {
    fn default() -> Self {
        Self {
            max_age: Duration::from_secs(31_536_000),
            include_subdomains: true,
            preload: false,
        }
    }
}

impl HstsConfig {
    pub fn new(max_age: Duration) -> Self {
        Self {
            max_age,
            ..Self::default()
        }
    }

    pub fn include_subdomains(mut self, value: bool) -> Self {
        self.include_subdomains = value;
        self
    }

    pub fn preload(mut self, value: bool) -> Self {
        self.preload = value;
        self
    }

    fn value(&self) -> String {
        let mut value = format!("max-age={}", self.max_age.as_secs());
        if self.include_subdomains {
            value.push_str("; includeSubDomains");
        }
        if self.preload {
            value.push_str("; preload");
        }
        value
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityHeadersConfig {
    pub content_security_policy: Option<String>,
    pub hsts: Option<HstsConfig>,
    pub frame_options: Option<String>,
    pub content_type_options: bool,
    pub referrer_policy: Option<String>,
    pub permissions_policy: Option<String>,
}

impl Default for SecurityHeadersConfig {
    fn default() -> Self {
        Self {
            content_security_policy: None,
            hsts: None,
            frame_options: Some("DENY".to_owned()),
            content_type_options: true,
            referrer_policy: Some("no-referrer".to_owned()),
            permissions_policy: None,
        }
    }
}

impl SecurityHeadersConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn content_security_policy(mut self, value: impl Into<String>) -> Self {
        self.content_security_policy = Some(value.into());
        self
    }

    pub fn hsts(mut self, config: HstsConfig) -> Self {
        self.hsts = Some(config);
        self
    }

    pub fn frame_options(mut self, value: impl Into<String>) -> Self {
        self.frame_options = Some(value.into());
        self
    }

    pub fn disable_frame_options(mut self) -> Self {
        self.frame_options = None;
        self
    }

    pub fn content_type_options(mut self, value: bool) -> Self {
        self.content_type_options = value;
        self
    }

    pub fn referrer_policy(mut self, value: impl Into<String>) -> Self {
        self.referrer_policy = Some(value.into());
        self
    }

    pub fn disable_referrer_policy(mut self) -> Self {
        self.referrer_policy = None;
        self
    }

    pub fn permissions_policy(mut self, value: impl Into<String>) -> Self {
        self.permissions_policy = Some(value.into());
        self
    }
}

#[derive(Debug, Clone)]
pub struct SecurityHeaders {
    config: SecurityHeadersConfig,
}

impl SecurityHeaders {
    pub fn new(config: SecurityHeadersConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &SecurityHeadersConfig {
        &self.config
    }
}

impl Default for SecurityHeaders {
    fn default() -> Self {
        Self::new(SecurityHeadersConfig::default())
    }
}

impl Middleware for SecurityHeaders {
    fn call(&self, ctx: RequestContext, next: Next) -> BoxFuture {
        let config = self.config.clone();
        Box::pin(async move {
            let mut response = next.run(ctx).await;
            if let Some(value) = &config.content_security_policy {
                set_if_absent(&mut response, "content-security-policy", value);
            }
            if let Some(hsts) = &config.hsts {
                set_if_absent(&mut response, "strict-transport-security", &hsts.value());
            }
            if let Some(value) = &config.frame_options {
                set_if_absent(&mut response, "x-frame-options", value);
            }
            if config.content_type_options {
                set_if_absent(&mut response, "x-content-type-options", "nosniff");
            }
            if let Some(value) = &config.referrer_policy {
                set_if_absent(&mut response, "referrer-policy", value);
            }
            if let Some(value) = &config.permissions_policy {
                set_if_absent(&mut response, "permissions-policy", value);
            }
            response
        })
    }
}

fn set_if_absent(response: &mut silent_httpd::Response, name: &str, value: &str) {
    if response.headers.get_str(name).is_none() {
        let _ = response.headers.insert_str(name, value);
    }
}
