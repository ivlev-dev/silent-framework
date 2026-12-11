use std::fmt::Write as _;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use sha1::{Digest, Sha1};

use crate::error::{HandshakeRejection, HttpStatus, WsError};
use crate::extensions::Extensions;
#[cfg(feature = "permessage-deflate")]
use crate::extensions::{PerMessageDeflateConfig, MAX_WINDOW_BITS, MIN_WINDOW_BITS};

pub const WEBSOCKET_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub fn accept_key(client_key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(client_key.as_bytes());
    hasher.update(WEBSOCKET_GUID.as_bytes());
    STANDARD.encode(hasher.finalize())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    entries: Vec<(String, String)>,
}

impl Headers {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn get_all(&self, name: &str) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect()
    }

    pub fn tokens(&self, name: &str) -> Vec<&str> {
        self.get_all(name)
            .into_iter()
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.entries
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn push(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.entries.push((name.into(), value.into()));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionParameter {
    pub name: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionOffer {
    pub name: String,
    pub parameters: Vec<ExtensionParameter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeRequest {
    method: String,
    target: String,
    http_version: String,
    headers: Headers,
    key: String,
    subprotocols: Vec<String>,
    extensions: Vec<ExtensionOffer>,
}

impl HandshakeRequest {
    pub fn parse(input: &[u8]) -> Result<Self, WsError> {
        let head_end = find_head_end(input).ok_or(WsError::Incomplete)?;
        let head = input.get(..head_end).ok_or(WsError::Incomplete)?;
        let head = std::str::from_utf8(head)
            .map_err(|_| rejection(HttpStatus::BadRequest, "request head is not valid UTF-8"))?;

        let mut lines = head.split("\r\n");
        let request_line = lines
            .next()
            .ok_or_else(|| rejection(HttpStatus::BadRequest, "missing request line"))?;
        let mut parts = request_line.split_ascii_whitespace();
        let method = parts
            .next()
            .ok_or_else(|| rejection(HttpStatus::BadRequest, "missing request method"))?;
        let target = parts
            .next()
            .ok_or_else(|| rejection(HttpStatus::BadRequest, "missing request target"))?;
        let http_version = parts
            .next()
            .ok_or_else(|| rejection(HttpStatus::BadRequest, "missing HTTP version"))?;
        if parts.next().is_some() {
            return Err(rejection(HttpStatus::BadRequest, "malformed request line"));
        }
        if method != "GET" {
            return Err(rejection(
                HttpStatus::MethodNotAllowed,
                "websocket handshake requires GET",
            ));
        }
        if http_version != "HTTP/1.1" {
            return Err(rejection(
                HttpStatus::BadRequest,
                "websocket handshake requires HTTP/1.1",
            ));
        }

        let mut headers = Headers::default();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if line.starts_with(' ') || line.starts_with('\t') {
                return Err(rejection(
                    HttpStatus::BadRequest,
                    "obsolete header line folding is not supported",
                ));
            }
            let (name, value) = line
                .split_once(':')
                .ok_or_else(|| rejection(HttpStatus::BadRequest, "malformed header line"))?;
            if !is_token(name) {
                return Err(rejection(HttpStatus::BadRequest, "invalid header name"));
            }
            let value = value.trim_matches(|character| character == ' ' || character == '\t');
            if value
                .bytes()
                .any(|byte| byte == 0x7F || (byte < 0x20 && byte != b'\t'))
            {
                return Err(rejection(HttpStatus::BadRequest, "invalid header value"));
            }
            headers.push(name, value);
        }

        Self::validate(method, target, http_version, headers)
    }

    fn validate(
        method: &str,
        target: &str,
        http_version: &str,
        headers: Headers,
    ) -> Result<Self, WsError> {
        if !headers
            .tokens("upgrade")
            .iter()
            .any(|token| token.eq_ignore_ascii_case("websocket"))
        {
            return Err(rejection(
                HttpStatus::BadRequest,
                "missing Upgrade: websocket",
            ));
        }
        if !headers
            .tokens("connection")
            .iter()
            .any(|token| token.eq_ignore_ascii_case("upgrade"))
        {
            return Err(rejection(
                HttpStatus::BadRequest,
                "missing Connection: Upgrade",
            ));
        }

        let versions = headers.get_all("sec-websocket-version");
        if versions.len() != 1 {
            return Err(rejection(
                HttpStatus::BadRequest,
                "exactly one Sec-WebSocket-Version header is required",
            ));
        }
        if versions[0].trim() != "13" {
            return Err(rejection(
                HttpStatus::UpgradeRequired,
                "only websocket version 13 is supported",
            ));
        }

        let keys = headers.get_all("sec-websocket-key");
        if keys.len() != 1 {
            return Err(rejection(
                HttpStatus::BadRequest,
                "exactly one Sec-WebSocket-Key header is required",
            ));
        }
        let key = keys[0].trim().to_owned();
        let decoded = STANDARD
            .decode(&key)
            .map_err(|_| rejection(HttpStatus::BadRequest, "invalid Sec-WebSocket-Key"))?;
        if decoded.len() != 16 {
            return Err(rejection(
                HttpStatus::BadRequest,
                "Sec-WebSocket-Key must decode to 16 bytes",
            ));
        }

        let mut subprotocols = Vec::new();
        for token in headers.tokens("sec-websocket-protocol") {
            if !is_token(token) {
                return Err(rejection(
                    HttpStatus::BadRequest,
                    "invalid Sec-WebSocket-Protocol token",
                ));
            }
            subprotocols.push(token.to_owned());
        }

        let extensions = parse_extensions(&headers)?;

        Ok(Self {
            method: method.to_owned(),
            target: target.to_owned(),
            http_version: http_version.to_owned(),
            headers,
            key,
            subprotocols,
            extensions,
        })
    }

    pub fn method(&self) -> &str {
        &self.method
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn http_version(&self) -> &str {
        &self.http_version
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    pub fn sec_websocket_key(&self) -> &str {
        &self.key
    }

    pub fn subprotocols(&self) -> &[String] {
        &self.subprotocols
    }

    pub fn extensions(&self) -> &[ExtensionOffer] {
        &self.extensions
    }

    pub fn offers_permessage_deflate(&self) -> bool {
        self.extensions
            .iter()
            .any(|offer| offer.name.eq_ignore_ascii_case("permessage-deflate"))
    }

    pub fn accept(&self, options: &HandshakeOptions) -> Result<HandshakeResponse, WsError> {
        HandshakeResponse::accept(self, options)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandshakeOptions {
    pub subprotocols: Vec<String>,
    pub require_subprotocol: bool,
    pub extensions: Extensions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeResponse {
    status: HttpStatus,
    headers: Headers,
    extensions: Extensions,
}

impl HandshakeResponse {
    pub fn accept(request: &HandshakeRequest, options: &HandshakeOptions) -> Result<Self, WsError> {
        for subprotocol in &options.subprotocols {
            if !is_token(subprotocol) {
                return Err(WsError::InvalidConfig("invalid supported subprotocol name"));
            }
        }

        let selected = options
            .subprotocols
            .iter()
            .find(|supported| {
                request
                    .subprotocols
                    .iter()
                    .any(|offered| offered == *supported)
            })
            .cloned();

        if selected.is_none() && options.require_subprotocol {
            return Err(rejection(
                HttpStatus::BadRequest,
                "no mutually supported subprotocol",
            ));
        }

        #[cfg(feature = "permessage-deflate")]
        let (extensions, extension_header) = {
            let mut extensions = Extensions::default();
            let mut extension_header: Option<String> = None;
            if let Some(config) = options.extensions.permessage_deflate {
                config.validate()?;
                let negotiated = request
                    .extensions
                    .iter()
                    .filter(|offer| offer.name.eq_ignore_ascii_case("permessage-deflate"))
                    .find_map(|offer| negotiate_permessage_deflate(config, offer));
                if let Some(negotiated) = negotiated {
                    extensions.permessage_deflate = Some(negotiated);
                    extension_header = Some(permessage_deflate_response(negotiated));
                }
            }
            (extensions, extension_header)
        };
        #[cfg(not(feature = "permessage-deflate"))]
        let (extensions, extension_header): (Extensions, Option<String>) = {
            if options.extensions.permessage_deflate.is_some() {
                return Err(WsError::UnsupportedExtension);
            }
            (Extensions::default(), None)
        };

        let mut response = Self::new(HttpStatus::SwitchingProtocols);
        response.headers.push("Upgrade", "websocket");
        response.headers.push("Connection", "Upgrade");
        response
            .headers
            .push("Sec-WebSocket-Accept", accept_key(&request.key));
        if let Some(subprotocol) = selected {
            response.headers.push("Sec-WebSocket-Protocol", subprotocol);
        }
        if let Some(value) = extension_header {
            response.headers.push("Sec-WebSocket-Extensions", value);
        }
        response.extensions = extensions;
        Ok(response)
    }

    pub fn rejection(rejection: HandshakeRejection) -> Self {
        let mut response = Self::new(rejection.status);
        response.headers.push("Connection", "close");
        response.headers.push("Content-Length", "0");
        if rejection.status == HttpStatus::UpgradeRequired {
            response.headers.push("Sec-WebSocket-Version", "13");
        }
        response
    }

    fn new(status: HttpStatus) -> Self {
        Self {
            status,
            headers: Headers::default(),
            extensions: Extensions::default(),
        }
    }

    pub fn status(&self) -> HttpStatus {
        self.status
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    pub fn extensions(&self) -> &Extensions {
        &self.extensions
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut output = String::with_capacity(128);
        let _ = write!(
            output,
            "HTTP/1.1 {} {}\r\n",
            self.status.code(),
            self.status.reason()
        );
        for (name, value) in self.headers.iter() {
            let _ = write!(output, "{name}: {value}\r\n");
        }
        output.push_str("\r\n");
        output.into_bytes()
    }
}

fn rejection(status: HttpStatus, detail: &'static str) -> WsError {
    HandshakeRejection::new(status, detail).into()
}

fn find_head_end(input: &[u8]) -> Option<usize> {
    input.windows(4).position(|window| window == b"\r\n\r\n")
}

fn is_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(is_token_byte)
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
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
        )
}

#[cfg(feature = "permessage-deflate")]
#[derive(Debug, Default)]
struct PerMessageDeflateOffer {
    server_no_context_takeover: bool,
    client_no_context_takeover: bool,
    server_max_window_bits: Option<u8>,
    client_max_window_bits: Option<Option<u8>>,
}

#[cfg(feature = "permessage-deflate")]
impl PerMessageDeflateOffer {
    fn parse(offer: &ExtensionOffer) -> Option<Self> {
        let mut parsed = Self::default();
        for parameter in &offer.parameters {
            if parameter
                .name
                .eq_ignore_ascii_case("server_no_context_takeover")
            {
                if parameter.value.is_some() || parsed.server_no_context_takeover {
                    return None;
                }
                parsed.server_no_context_takeover = true;
            } else if parameter
                .name
                .eq_ignore_ascii_case("client_no_context_takeover")
            {
                if parameter.value.is_some() || parsed.client_no_context_takeover {
                    return None;
                }
                parsed.client_no_context_takeover = true;
            } else if parameter
                .name
                .eq_ignore_ascii_case("server_max_window_bits")
            {
                if parsed.server_max_window_bits.is_some() {
                    return None;
                }
                parsed.server_max_window_bits =
                    Some(parse_window_bits(parameter.value.as_deref()?)?);
            } else if parameter
                .name
                .eq_ignore_ascii_case("client_max_window_bits")
            {
                if parsed.client_max_window_bits.is_some() {
                    return None;
                }
                parsed.client_max_window_bits = Some(match parameter.value.as_deref() {
                    Some(value) => Some(parse_window_bits(value)?),
                    None => None,
                });
            } else {
                return None;
            }
        }
        Some(parsed)
    }
}

#[cfg(feature = "permessage-deflate")]
fn negotiate_permessage_deflate(
    config: PerMessageDeflateConfig,
    offer: &ExtensionOffer,
) -> Option<PerMessageDeflateConfig> {
    let offer = PerMessageDeflateOffer::parse(offer)?;
    let server_limit = offer.server_max_window_bits.unwrap_or(MAX_WINDOW_BITS);
    let server_bits = config.server_window_bits().min(server_limit);
    let include_server_bits =
        offer.server_max_window_bits.is_some() || config.server_max_window_bits.is_some();

    let (client_bits, include_client_bits) = match offer.client_max_window_bits {
        None => (MAX_WINDOW_BITS, false),
        Some(offered) => {
            let limit = offered.unwrap_or(MAX_WINDOW_BITS);
            (config.client_window_bits().min(limit), true)
        }
    };

    Some(PerMessageDeflateConfig {
        server_max_window_bits: include_server_bits.then_some(server_bits),
        client_max_window_bits: include_client_bits.then_some(client_bits),
        server_no_context_takeover: config.server_no_context_takeover
            || offer.server_no_context_takeover,
        client_no_context_takeover: config.client_no_context_takeover
            || offer.client_no_context_takeover,
    })
}

#[cfg(feature = "permessage-deflate")]
fn parse_window_bits(value: &str) -> Option<u8> {
    if value.is_empty()
        || value.len() > 2
        || value.starts_with('0')
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    value
        .parse::<u8>()
        .ok()
        .filter(|bits| (MIN_WINDOW_BITS..=MAX_WINDOW_BITS).contains(bits))
}

#[cfg(feature = "permessage-deflate")]
fn permessage_deflate_response(config: PerMessageDeflateConfig) -> String {
    let mut value = String::from("permessage-deflate");
    if let Some(bits) = config.server_max_window_bits {
        let _ = write!(value, "; server_max_window_bits={bits}");
    }
    if let Some(bits) = config.client_max_window_bits {
        let _ = write!(value, "; client_max_window_bits={bits}");
    }
    if config.server_no_context_takeover {
        value.push_str("; server_no_context_takeover");
    }
    if config.client_no_context_takeover {
        value.push_str("; client_no_context_takeover");
    }
    value
}

fn parse_extensions(headers: &Headers) -> Result<Vec<ExtensionOffer>, WsError> {
    let mut offers = Vec::new();
    for value in headers.get_all("sec-websocket-extensions") {
        for part in split_unquoted(value, b',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let mut sections = split_unquoted(part, b';').into_iter();
            let name = sections.next().unwrap_or_default().trim();
            if !is_token(name) {
                return Err(rejection(
                    HttpStatus::BadRequest,
                    "invalid websocket extension name",
                ));
            }
            let mut parameters = Vec::new();
            for parameter in sections {
                let parameter = parameter.trim();
                if parameter.is_empty() {
                    return Err(rejection(
                        HttpStatus::BadRequest,
                        "empty websocket extension parameter",
                    ));
                }
                let (name, value) = match parameter.split_once('=') {
                    Some((name, value)) => {
                        (name.trim(), Some(parse_parameter_value(value.trim())?))
                    }
                    None => (parameter, None),
                };
                if !is_token(name) {
                    return Err(rejection(
                        HttpStatus::BadRequest,
                        "invalid websocket extension parameter name",
                    ));
                }
                parameters.push(ExtensionParameter {
                    name: name.to_owned(),
                    value,
                });
            }
            offers.push(ExtensionOffer {
                name: name.to_owned(),
                parameters,
            });
        }
    }
    Ok(offers)
}

fn parse_parameter_value(value: &str) -> Result<String, WsError> {
    if let Some(inner) = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        if inner.contains('"') || inner.contains('\\') {
            return Err(rejection(
                HttpStatus::BadRequest,
                "unsupported websocket extension parameter quoting",
            ));
        }
        return Ok(inner.to_owned());
    }
    if is_token(value) {
        Ok(value.to_owned())
    } else {
        Err(rejection(
            HttpStatus::BadRequest,
            "invalid websocket extension parameter value",
        ))
    }
}

fn split_unquoted(value: &str, delimiter: u8) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (index, byte) in value.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            byte if byte == delimiter && !quoted => {
                parts.push(value.get(start..index).unwrap_or_default());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(value.get(start..).unwrap_or_default());
    parts
}
