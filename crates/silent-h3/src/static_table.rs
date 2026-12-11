use crate::error::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticEntry {
    pub name: &'static str,
    pub value: &'static str,
}

pub const STATIC_TABLE: [StaticEntry; 99] = [
    StaticEntry {
        name: ":authority",
        value: "",
    },
    StaticEntry {
        name: ":path",
        value: "/",
    },
    StaticEntry {
        name: "age",
        value: "0",
    },
    StaticEntry {
        name: "content-disposition",
        value: "",
    },
    StaticEntry {
        name: "content-length",
        value: "0",
    },
    StaticEntry {
        name: "cookie",
        value: "",
    },
    StaticEntry {
        name: "date",
        value: "",
    },
    StaticEntry {
        name: "etag",
        value: "",
    },
    StaticEntry {
        name: "if-modified-since",
        value: "",
    },
    StaticEntry {
        name: "if-none-match",
        value: "",
    },
    StaticEntry {
        name: "last-modified",
        value: "",
    },
    StaticEntry {
        name: "link",
        value: "",
    },
    StaticEntry {
        name: "location",
        value: "",
    },
    StaticEntry {
        name: "referer",
        value: "",
    },
    StaticEntry {
        name: "set-cookie",
        value: "",
    },
    StaticEntry {
        name: ":method",
        value: "CONNECT",
    },
    StaticEntry {
        name: ":method",
        value: "DELETE",
    },
    StaticEntry {
        name: ":method",
        value: "GET",
    },
    StaticEntry {
        name: ":method",
        value: "HEAD",
    },
    StaticEntry {
        name: ":method",
        value: "OPTIONS",
    },
    StaticEntry {
        name: ":method",
        value: "POST",
    },
    StaticEntry {
        name: ":method",
        value: "PUT",
    },
    StaticEntry {
        name: ":scheme",
        value: "http",
    },
    StaticEntry {
        name: ":scheme",
        value: "https",
    },
    StaticEntry {
        name: ":status",
        value: "103",
    },
    StaticEntry {
        name: ":status",
        value: "200",
    },
    StaticEntry {
        name: ":status",
        value: "304",
    },
    StaticEntry {
        name: ":status",
        value: "404",
    },
    StaticEntry {
        name: ":status",
        value: "503",
    },
    StaticEntry {
        name: "accept",
        value: "*/*",
    },
    StaticEntry {
        name: "accept",
        value: "application/dns-message",
    },
    StaticEntry {
        name: "accept-encoding",
        value: "gzip, deflate, br",
    },
    StaticEntry {
        name: "accept-ranges",
        value: "bytes",
    },
    StaticEntry {
        name: "access-control-allow-headers",
        value: "cache-control",
    },
    StaticEntry {
        name: "access-control-allow-headers",
        value: "content-type",
    },
    StaticEntry {
        name: "access-control-allow-origin",
        value: "*",
    },
    StaticEntry {
        name: "cache-control",
        value: "max-age=0",
    },
    StaticEntry {
        name: "cache-control",
        value: "max-age=2592000",
    },
    StaticEntry {
        name: "cache-control",
        value: "max-age=604800",
    },
    StaticEntry {
        name: "cache-control",
        value: "no-cache",
    },
    StaticEntry {
        name: "cache-control",
        value: "no-store",
    },
    StaticEntry {
        name: "cache-control",
        value: "public, max-age=31536000",
    },
    StaticEntry {
        name: "content-encoding",
        value: "br",
    },
    StaticEntry {
        name: "content-encoding",
        value: "gzip",
    },
    StaticEntry {
        name: "content-type",
        value: "application/dns-message",
    },
    StaticEntry {
        name: "content-type",
        value: "application/javascript",
    },
    StaticEntry {
        name: "content-type",
        value: "application/json",
    },
    StaticEntry {
        name: "content-type",
        value: "application/x-www-form-urlencoded",
    },
    StaticEntry {
        name: "content-type",
        value: "image/gif",
    },
    StaticEntry {
        name: "content-type",
        value: "image/jpeg",
    },
    StaticEntry {
        name: "content-type",
        value: "image/png",
    },
    StaticEntry {
        name: "content-type",
        value: "text/css",
    },
    StaticEntry {
        name: "content-type",
        value: "text/html;charset=utf-8",
    },
    StaticEntry {
        name: "content-type",
        value: "text/plain",
    },
    StaticEntry {
        name: "content-type",
        value: "text/plain;charset=utf-8",
    },
    StaticEntry {
        name: "range",
        value: "bytes=0-",
    },
    StaticEntry {
        name: "strict-transport-security",
        value: "max-age=31536000",
    },
    StaticEntry {
        name: "strict-transport-security",
        value: "max-age=31536000;includesubdomains",
    },
    StaticEntry {
        name: "strict-transport-security",
        value: "max-age=31536000;includesubdomains;preload",
    },
    StaticEntry {
        name: "vary",
        value: "accept-encoding",
    },
    StaticEntry {
        name: "vary",
        value: "origin",
    },
    StaticEntry {
        name: "x-content-type-options",
        value: "nosniff",
    },
    StaticEntry {
        name: "x-xss-protection",
        value: "1; mode=block",
    },
    StaticEntry {
        name: ":status",
        value: "100",
    },
    StaticEntry {
        name: ":status",
        value: "204",
    },
    StaticEntry {
        name: ":status",
        value: "206",
    },
    StaticEntry {
        name: ":status",
        value: "302",
    },
    StaticEntry {
        name: ":status",
        value: "400",
    },
    StaticEntry {
        name: ":status",
        value: "403",
    },
    StaticEntry {
        name: ":status",
        value: "421",
    },
    StaticEntry {
        name: ":status",
        value: "425",
    },
    StaticEntry {
        name: ":status",
        value: "500",
    },
    StaticEntry {
        name: "accept-language",
        value: "",
    },
    StaticEntry {
        name: "access-control-allow-credentials",
        value: "FALSE",
    },
    StaticEntry {
        name: "access-control-allow-credentials",
        value: "TRUE",
    },
    StaticEntry {
        name: "access-control-allow-headers",
        value: "*",
    },
    StaticEntry {
        name: "access-control-allow-methods",
        value: "get",
    },
    StaticEntry {
        name: "access-control-allow-methods",
        value: "get, post, options",
    },
    StaticEntry {
        name: "access-control-allow-methods",
        value: "options",
    },
    StaticEntry {
        name: "access-control-expose-headers",
        value: "content-length",
    },
    StaticEntry {
        name: "access-control-request-headers",
        value: "content-type",
    },
    StaticEntry {
        name: "access-control-request-method",
        value: "get",
    },
    StaticEntry {
        name: "access-control-request-method",
        value: "post",
    },
    StaticEntry {
        name: "alt-svc",
        value: "clear",
    },
    StaticEntry {
        name: "authorization",
        value: "",
    },
    StaticEntry {
        name: "content-security-policy",
        value: "script-src 'none';object-src 'none';base-uri 'none'",
    },
    StaticEntry {
        name: "early-data",
        value: "1",
    },
    StaticEntry {
        name: "expect-ct",
        value: "",
    },
    StaticEntry {
        name: "forwarded",
        value: "",
    },
    StaticEntry {
        name: "if-range",
        value: "",
    },
    StaticEntry {
        name: "origin",
        value: "",
    },
    StaticEntry {
        name: "purpose",
        value: "prefetch",
    },
    StaticEntry {
        name: "server",
        value: "",
    },
    StaticEntry {
        name: "timing-allow-origin",
        value: "*",
    },
    StaticEntry {
        name: "upgrade-insecure-requests",
        value: "1",
    },
    StaticEntry {
        name: "user-agent",
        value: "",
    },
    StaticEntry {
        name: "x-forwarded-for",
        value: "",
    },
    StaticEntry {
        name: "x-frame-options",
        value: "deny",
    },
    StaticEntry {
        name: "x-frame-options",
        value: "sameorigin",
    },
];

pub fn get(index: u64) -> Result<&'static StaticEntry> {
    let Ok(index) = usize::try_from(index) else {
        return Err(Error::StaticIndexOutOfRange(u64::MAX));
    };
    STATIC_TABLE
        .get(index)
        .ok_or(Error::StaticIndexOutOfRange(index as u64))
}

pub fn find_exact(name: &[u8], value: &[u8]) -> Option<usize> {
    STATIC_TABLE
        .iter()
        .position(|entry| entry.name.as_bytes() == name && entry.value.as_bytes() == value)
}

pub fn find_name(name: &[u8]) -> Option<usize> {
    STATIC_TABLE
        .iter()
        .position(|entry| entry.name.as_bytes() == name)
}
