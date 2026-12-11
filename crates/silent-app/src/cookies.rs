use std::collections::BTreeMap;
use std::ops::Deref;

use silent_http::{HeaderValue, StatusCode};
use silent_httpd::Response;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::extract::FromRequest;
use crate::response::IntoResponse;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cookies {
    values: BTreeMap<String, String>,
}

impl Cookies {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.values
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn into_inner(self) -> BTreeMap<String, String> {
        self.values
    }
}

impl FromIterator<(String, String)> for Cookies {
    fn from_iter<I>(iter: I) -> Self
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let mut values = BTreeMap::new();
        for (name, value) in iter {
            values.entry(name).or_insert(value);
        }
        Self { values }
    }
}

impl From<BTreeMap<String, String>> for Cookies {
    fn from(values: BTreeMap<String, String>) -> Self {
        Self { values }
    }
}

impl FromRequest for Cookies {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        let mut values = BTreeMap::new();
        for header in ctx.request.head.headers.get_all_str("cookie") {
            let raw = header
                .to_str()
                .map_err(|_| AppError::bad_request("invalid cookie header encoding"))?;
            parse_cookie_header(raw, &mut values);
        }
        Ok(Self { values })
    }
}

fn parse_cookie_header(raw: &str, values: &mut BTreeMap<String, String>) {
    for pair in raw.split(';') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let value = unquote(value.trim());
        values.entry(name.to_owned()).or_insert(value);
    }
}

fn unquote(value: &str) -> String {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return value.to_owned();
    };
    let mut output = String::with_capacity(inner.len());
    let mut escaped = false;
    for character in inner.chars() {
        if escaped {
            output.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else {
            output.push(character);
        }
    }
    output
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

impl SameSite {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }
}

impl std::fmt::Display for SameSite {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetCookie {
    name: String,
    value: String,
    path: Option<String>,
    domain: Option<String>,
    max_age: Option<i64>,
    http_only: bool,
    secure: bool,
    same_site: Option<SameSite>,
}

impl SetCookie {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            ..Self::default()
        }
    }

    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Some(domain.into());
        self
    }

    pub fn max_age(mut self, seconds: i64) -> Self {
        self.max_age = Some(seconds);
        self
    }

    pub fn http_only(mut self) -> Self {
        self.http_only = true;
        self
    }

    pub fn secure(mut self) -> Self {
        self.secure = true;
        self
    }

    pub fn same_site(mut self, same_site: SameSite) -> Self {
        self.same_site = Some(same_site);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn to_header_value(&self) -> Result<HeaderValue, AppError> {
        let raw = self.build()?;
        HeaderValue::parse(raw.as_bytes())
            .map_err(|error| AppError::internal(format!("invalid Set-Cookie header: {error}")))
    }

    pub fn append_to(&self, response: &mut Response) -> Result<(), AppError> {
        let raw = self.build()?;
        response
            .headers
            .append_str("set-cookie", &raw)
            .map_err(|error| AppError::internal(format!("invalid Set-Cookie header: {error}")))
    }

    pub fn build(&self) -> Result<String, AppError> {
        if !is_token(&self.name) {
            return Err(AppError::internal(format!(
                "invalid cookie name `{}`",
                self.name
            )));
        }
        if !is_cookie_value(&self.value) {
            return Err(AppError::internal(format!(
                "invalid value for cookie `{}`",
                self.name
            )));
        }
        let mut output = format!("{}={}", self.name, self.value);
        if let Some(path) = &self.path {
            validate_attribute(path, "path")?;
            output.push_str("; Path=");
            output.push_str(path);
        }
        if let Some(domain) = &self.domain {
            validate_attribute(domain, "domain")?;
            output.push_str("; Domain=");
            output.push_str(domain);
        }
        if let Some(max_age) = self.max_age {
            output.push_str("; Max-Age=");
            output.push_str(&max_age.to_string());
        }
        if self.http_only {
            output.push_str("; HttpOnly");
        }
        if self.secure {
            output.push_str("; Secure");
        }
        if let Some(same_site) = self.same_site {
            output.push_str("; SameSite=");
            output.push_str(same_site.as_str());
        }
        Ok(output)
    }
}

impl IntoResponse for SetCookie {
    fn into_response(self) -> Response {
        let mut response = Response::empty(StatusCode::OK);
        match self.append_to(&mut response) {
            Ok(()) => response,
            Err(error) => error.into_response(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetCookies(Vec<SetCookie>);

impl SetCookies {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, cookie: SetCookie) {
        self.0.push(cookie);
    }

    pub fn into_inner(self) -> Vec<SetCookie> {
        self.0
    }

    pub fn iter(&self) -> std::slice::Iter<'_, SetCookie> {
        self.0.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl From<Vec<SetCookie>> for SetCookies {
    fn from(cookies: Vec<SetCookie>) -> Self {
        Self(cookies)
    }
}

impl FromIterator<SetCookie> for SetCookies {
    fn from_iter<I>(iter: I) -> Self
    where
        I: IntoIterator<Item = SetCookie>,
    {
        Self(iter.into_iter().collect())
    }
}

impl IntoIterator for SetCookies {
    type Item = SetCookie;
    type IntoIter = std::vec::IntoIter<SetCookie>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl Deref for SetCookies {
    type Target = [SetCookie];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl IntoResponse for SetCookies {
    fn into_response(self) -> Response {
        let mut response = Response::empty(StatusCode::OK);
        for cookie in &self.0 {
            if let Err(error) = cookie.append_to(&mut response) {
                return error.into_response();
            }
        }
        response
    }
}

fn is_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            matches!(
                byte,
                b'!'
                    | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
                    | b'0'..=b'9'
                    | b'A'..=b'Z'
                    | b'a'..=b'z'
            )
        })
}

fn is_cookie_value(value: &str) -> bool {
    value.bytes().all(|byte| {
        matches!(
            byte,
            0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e
        )
    })
}

fn validate_attribute(value: &str, name: &str) -> Result<(), AppError> {
    if value.is_empty()
        || value
            .bytes()
            .any(|byte| byte < 0x20 || byte == 0x7f || byte == b';' || byte == b',')
    {
        return Err(AppError::internal(format!(
            "invalid cookie {name} attribute"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_cookie_headers() {
        let mut values = BTreeMap::new();
        parse_cookie_header("a=1; b=two", &mut values);
        parse_cookie_header("c=\"quoted value\"; a=override", &mut values);
        assert_eq!(values.get("a").map(String::as_str), Some("1"));
        assert_eq!(values.get("b").map(String::as_str), Some("two"));
        assert_eq!(values.get("c").map(String::as_str), Some("quoted value"));
    }

    #[test]
    fn builds_cookie_with_attributes() {
        let cookie = SetCookie::new("session", "abc")
            .path("/")
            .domain("example.com")
            .max_age(3600)
            .http_only()
            .secure()
            .same_site(SameSite::Lax);
        let built = match cookie.build() {
            Ok(built) => built,
            Err(error) => format!("error: {error}"),
        };
        assert_eq!(
            built,
            "session=abc; Path=/; Domain=example.com; Max-Age=3600; HttpOnly; Secure; SameSite=Lax"
        );
    }

    #[test]
    fn rejects_invalid_cookie_value() {
        assert!(SetCookie::new("session", "a;b").build().is_err());
    }
}
