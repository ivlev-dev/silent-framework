use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;

use crate::method::Method;
use crate::status::StatusCode;
use crate::util::{is_token, parse_decimal_u64, trim_ows};
use crate::Headers;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaxStale {
    Unlimited,
    Seconds(u64),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheControl {
    pub public: bool,
    pub private: bool,
    pub private_fields: Vec<String>,
    pub no_cache: bool,
    pub no_cache_fields: Vec<String>,
    pub no_store: bool,
    pub max_age: Option<u64>,
    pub s_maxage: Option<u64>,
    pub min_fresh: Option<u64>,
    pub max_stale: Option<MaxStale>,
    pub only_if_cached: bool,
    pub must_revalidate: bool,
    pub proxy_revalidate: bool,
    pub immutable: bool,
    pub stale_while_revalidate: Option<u64>,
    pub stale_if_error: Option<u64>,
}

enum ParsedValue<'a> {
    Absent,
    Token(&'a [u8]),
    Quoted(Vec<u8>),
    Invalid,
}

fn split_directives(raw: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    while index < raw.len() {
        let byte = raw[index];
        if in_quotes {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_quotes = false;
            }
        } else if byte == b'"' {
            in_quotes = true;
        } else if byte == b',' {
            out.push(&raw[start..index]);
            start = index + 1;
        }
        index += 1;
    }
    out.push(&raw[start..]);
    out
}

fn parse_quoted(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.first() != Some(&b'"') {
        return None;
    }
    let mut out = Vec::new();
    let mut index = 1usize;
    let mut closed = false;
    while index < raw.len() {
        let byte = raw[index];
        if byte == b'\\' {
            index += 1;
            if index >= raw.len() {
                return None;
            }
            out.push(raw[index]);
            index += 1;
        } else if byte == b'"' {
            index += 1;
            closed = true;
            break;
        } else {
            out.push(byte);
            index += 1;
        }
    }
    if !closed {
        return None;
    }
    if !trim_ows(&raw[index..]).is_empty() {
        return None;
    }
    Some(out)
}

fn parse_value(raw: &[u8]) -> ParsedValue<'_> {
    let trimmed = trim_ows(raw);
    if trimmed.is_empty() {
        return ParsedValue::Invalid;
    }
    if trimmed.first() == Some(&b'"') {
        return match parse_quoted(trimmed) {
            Some(bytes) => ParsedValue::Quoted(bytes),
            None => ParsedValue::Invalid,
        };
    }
    if is_token(trimmed) {
        ParsedValue::Token(trimmed)
    } else {
        ParsedValue::Invalid
    }
}

fn parse_delta(value: &ParsedValue<'_>) -> Option<u64> {
    match value {
        ParsedValue::Token(bytes) => parse_decimal_u64(bytes),
        _ => None,
    }
}

fn parse_field_list(bytes: &[u8]) -> Option<Vec<String>> {
    let mut fields = Vec::new();
    for part in bytes.split(|&byte| byte == b',') {
        let trimmed = trim_ows(part);
        if !is_token(trimmed) {
            return None;
        }
        fields.push(String::from_utf8_lossy(trimmed).to_ascii_lowercase());
    }
    if fields.is_empty() {
        return None;
    }
    Some(fields)
}

fn merge_min(slot: &mut Option<u64>, value: u64) {
    *slot = Some(match *slot {
        Some(existing) => existing.min(value),
        None => value,
    });
}

fn merge_max_stale(slot: &mut Option<MaxStale>, value: MaxStale) {
    *slot = Some(match (*slot, value) {
        (None, incoming) => incoming,
        (Some(MaxStale::Seconds(a)), MaxStale::Seconds(b)) => MaxStale::Seconds(a.min(b)),
        (Some(MaxStale::Seconds(a)), MaxStale::Unlimited) => MaxStale::Seconds(a),
        (Some(MaxStale::Unlimited), MaxStale::Seconds(b)) => MaxStale::Seconds(b),
        (Some(MaxStale::Unlimited), MaxStale::Unlimited) => MaxStale::Unlimited,
    });
}

fn push_unique(list: &mut Vec<String>, name: String) {
    if !list.iter().any(|existing| existing == &name) {
        list.push(name);
    }
}

impl CacheControl {
    pub fn parse(input: &str) -> Self {
        Self::parse_bytes(input.as_bytes())
    }

    pub fn parse_bytes(raw: &[u8]) -> Self {
        let mut cc = Self::default();
        for part in split_directives(raw) {
            let trimmed = trim_ows(part);
            if trimmed.is_empty() {
                continue;
            }
            let (name_bytes, value) = match trimmed.iter().position(|&byte| byte == b'=') {
                Some(position) => (
                    trim_ows(&trimmed[..position]),
                    parse_value(&trimmed[position + 1..]),
                ),
                None => (trimmed, ParsedValue::Absent),
            };
            if !is_token(name_bytes) {
                continue;
            }
            let name = String::from_utf8_lossy(name_bytes).to_ascii_lowercase();
            match name.as_str() {
                "public" => {
                    if matches!(value, ParsedValue::Absent) {
                        cc.public = true;
                    }
                }
                "private" => {
                    cc.private = true;
                    match value {
                        ParsedValue::Absent => {}
                        ParsedValue::Quoted(bytes) => {
                            if let Some(fields) = parse_field_list(&bytes) {
                                for field in fields {
                                    push_unique(&mut cc.private_fields, field);
                                }
                            }
                        }
                        ParsedValue::Token(bytes) => {
                            if is_token(bytes) {
                                push_unique(
                                    &mut cc.private_fields,
                                    String::from_utf8_lossy(bytes).to_ascii_lowercase(),
                                );
                            }
                        }
                        ParsedValue::Invalid => {}
                    }
                }
                "no-cache" => {
                    cc.no_cache = true;
                    match value {
                        ParsedValue::Absent => {}
                        ParsedValue::Quoted(bytes) => {
                            if let Some(fields) = parse_field_list(&bytes) {
                                for field in fields {
                                    push_unique(&mut cc.no_cache_fields, field);
                                }
                            }
                        }
                        ParsedValue::Token(bytes) => {
                            if is_token(bytes) {
                                push_unique(
                                    &mut cc.no_cache_fields,
                                    String::from_utf8_lossy(bytes).to_ascii_lowercase(),
                                );
                            }
                        }
                        ParsedValue::Invalid => {}
                    }
                }
                "no-store" => {
                    if matches!(value, ParsedValue::Absent) {
                        cc.no_store = true;
                    }
                }
                "max-age" => {
                    if let Some(seconds) = parse_delta(&value) {
                        merge_min(&mut cc.max_age, seconds);
                    }
                }
                "s-maxage" => {
                    if let Some(seconds) = parse_delta(&value) {
                        merge_min(&mut cc.s_maxage, seconds);
                    }
                }
                "min-fresh" => {
                    if let Some(seconds) = parse_delta(&value) {
                        merge_min(&mut cc.min_fresh, seconds);
                    }
                }
                "max-stale" => match value {
                    ParsedValue::Absent => merge_max_stale(&mut cc.max_stale, MaxStale::Unlimited),
                    other => {
                        if let Some(seconds) = parse_delta(&other) {
                            merge_max_stale(&mut cc.max_stale, MaxStale::Seconds(seconds));
                        }
                    }
                },
                "only-if-cached" => {
                    if matches!(value, ParsedValue::Absent) {
                        cc.only_if_cached = true;
                    }
                }
                "must-revalidate" => {
                    if matches!(value, ParsedValue::Absent) {
                        cc.must_revalidate = true;
                    }
                }
                "proxy-revalidate" => {
                    if matches!(value, ParsedValue::Absent) {
                        cc.proxy_revalidate = true;
                    }
                }
                "immutable" => {
                    if matches!(value, ParsedValue::Absent) {
                        cc.immutable = true;
                    }
                }
                "stale-while-revalidate" => {
                    if let Some(seconds) = parse_delta(&value) {
                        merge_min(&mut cc.stale_while_revalidate, seconds);
                    }
                }
                "stale-if-error" => {
                    if let Some(seconds) = parse_delta(&value) {
                        merge_min(&mut cc.stale_if_error, seconds);
                    }
                }
                _ => {}
            }
        }
        cc
    }

    pub fn from_headers(headers: &Headers) -> Self {
        let mut combined = Vec::new();
        for value in headers.get_all_str("cache-control") {
            if !combined.is_empty() {
                combined.push(b',');
            }
            combined.extend_from_slice(value.as_bytes());
        }
        Self::parse_bytes(&combined)
    }
}

impl FromStr for CacheControl {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self::parse(s))
    }
}

fn from_unix_secs(secs: i64) -> SystemTime {
    if secs >= 0 {
        UNIX_EPOCH + Duration::from_secs(secs as u64)
    } else {
        UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs())
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month_index = if month > 2 {
        (month - 3) as i64
    } else {
        (month + 9) as i64
    };
    let doy = (153 * month_index + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_month(token: &str) -> Option<u32> {
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_u32_strict(token: &str, min_len: usize) -> Option<u32> {
    if token.len() < min_len || !token.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    token.parse::<u32>().ok()
}

fn parse_hms(token: &str) -> Option<(u32, u32, u32)> {
    let mut parts = token.split(':');
    let hour = parse_u32_strict(parts.next()?, 2)?;
    let minute = parse_u32_strict(parts.next()?, 2)?;
    let second = parse_u32_strict(parts.next()?, 2)?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some((hour, minute, second.min(59)))
}

fn build_http_date(year: i64, month: u32, day: u32, hms: (u32, u32, u32)) -> Option<SystemTime> {
    if !(1..=days_in_month(year, month)).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + i64::from(hms.0) * 3_600 + i64::from(hms.1) * 60 + i64::from(hms.2);
    Some(from_unix_secs(secs))
}

pub fn parse_http_date(raw: &str) -> Option<SystemTime> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((_, rest)) = trimmed.split_once(',') {
        let rest = rest.trim();
        if rest.contains('-') {
            let mut parts = rest.split_whitespace();
            let date = parts.next()?;
            let time = parts.next()?;
            let zone = parts.next()?;
            if parts.next().is_some() || !zone.eq_ignore_ascii_case("GMT") {
                return None;
            }
            let mut date_parts = date.split('-');
            let day = parse_u32_strict(date_parts.next()?, 1)?;
            let month = parse_month(date_parts.next()?)?;
            let short_year = parse_u32_strict(date_parts.next()?, 2)?;
            if date_parts.next().is_some() || short_year > 99 {
                return None;
            }
            let year = if short_year >= 70 {
                1900 + i64::from(short_year)
            } else {
                2000 + i64::from(short_year)
            };
            let hms = parse_hms(time)?;
            build_http_date(year, month, day, hms)
        } else {
            let mut parts = rest.split_whitespace();
            let day = parse_u32_strict(parts.next()?, 1)?;
            let month = parse_month(parts.next()?)?;
            let year_token = parts.next()?;
            if year_token.len() != 4 || !year_token.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let year = year_token.parse::<i64>().ok()?;
            let time = parts.next()?;
            let zone = parts.next()?;
            if parts.next().is_some() || !zone.eq_ignore_ascii_case("GMT") {
                return None;
            }
            let hms = parse_hms(time)?;
            build_http_date(year, month, day, hms)
        }
    } else {
        let mut parts = trimmed.split_whitespace();
        let _weekday = parts.next()?;
        let month = parse_month(parts.next()?)?;
        let day = parse_u32_strict(parts.next()?, 1)?;
        let hms = parse_hms(parts.next()?)?;
        let year_token = parts.next()?;
        if parts.next().is_some()
            || year_token.len() != 4
            || !year_token.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let year = year_token.parse::<i64>().ok()?;
        build_http_date(year, month, day, hms)
    }
}

fn header_date(headers: &Headers, name: &str) -> Option<SystemTime> {
    let value = headers.get_str(name)?;
    let text = std::str::from_utf8(value.as_bytes()).ok()?;
    parse_http_date(text)
}

fn header_seconds(headers: &Headers, name: &str) -> Option<u64> {
    for value in headers.get_all_str(name) {
        let trimmed = trim_ows(value.as_bytes());
        if let Some(seconds) = parse_decimal_u64(trimmed) {
            return Some(seconds);
        }
    }
    None
}

pub fn freshness_lifetime(
    response_headers: &Headers,
    shared: bool,
    now: SystemTime,
    date_override: Option<SystemTime>,
) -> Duration {
    let cc = CacheControl::from_headers(response_headers);
    if cc.no_store || cc.no_cache {
        return Duration::ZERO;
    }
    if shared {
        if let Some(seconds) = cc.s_maxage {
            return Duration::from_secs(seconds);
        }
    }
    if let Some(seconds) = cc.max_age {
        return Duration::from_secs(seconds);
    }
    let Some(expires) = header_date(response_headers, "expires") else {
        return Duration::ZERO;
    };
    let date = date_override
        .or_else(|| header_date(response_headers, "date"))
        .unwrap_or(now);
    expires.duration_since(date).unwrap_or(Duration::ZERO)
}

pub fn current_age(
    response_headers: &Headers,
    request_time: SystemTime,
    response_time: SystemTime,
    now: SystemTime,
) -> Duration {
    let date = header_date(response_headers, "date").unwrap_or(response_time);
    let apparent_age = response_time.duration_since(date).unwrap_or(Duration::ZERO);
    let age_value = Duration::from_secs(header_seconds(response_headers, "age").unwrap_or(0));
    let response_delay = response_time
        .duration_since(request_time)
        .unwrap_or(Duration::ZERO);
    let corrected_age_value = age_value.saturating_add(response_delay);
    let corrected_initial_age = apparent_age.max(corrected_age_value);
    let resident_time = now.duration_since(response_time).unwrap_or(Duration::ZERO);
    corrected_initial_age.saturating_add(resident_time)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vary {
    pub star: bool,
    pub fields: Vec<String>,
}

pub fn parse_vary(headers: &Headers) -> Vary {
    let mut vary = Vary::default();
    for value in headers.get_all_str("vary") {
        for part in value.as_bytes().split(|&byte| byte == b',') {
            let trimmed = trim_ows(part);
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == b"*" {
                vary.star = true;
                continue;
            }
            if let Ok(name) = std::str::from_utf8(trimmed) {
                let lower = name.to_ascii_lowercase();
                if !vary.fields.iter().any(|existing| existing == &lower) {
                    vary.fields.push(lower);
                }
            }
        }
    }
    vary
}

fn normalized_header_value(headers: &Headers, name: &str) -> Option<Vec<u8>> {
    let mut present = false;
    let mut parts: Vec<Vec<u8>> = Vec::new();
    for value in headers.get_all_str(name) {
        present = true;
        for segment in value.as_bytes().split(|&byte| byte == b',') {
            parts.push(trim_ows(segment).to_vec());
        }
    }
    if !present {
        return None;
    }
    let mut out = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            out.extend_from_slice(b", ");
        }
        out.extend_from_slice(part);
    }
    Some(out)
}

pub fn vary_matches(
    response_headers: &Headers,
    stored_request_headers: &Headers,
    current_request_headers: &Headers,
) -> bool {
    let vary = parse_vary(response_headers);
    if vary.star {
        return false;
    }
    for field in &vary.fields {
        let stored = normalized_header_value(stored_request_headers, field);
        let current = normalized_header_value(current_request_headers, field);
        if stored != current {
            return false;
        }
    }
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub method: Method,
    pub target: String,
}

impl CacheKey {
    pub fn new(method: Method, target: String) -> Self {
        Self { method, target }
    }
}

#[derive(Clone, Debug)]
pub struct CacheEntry {
    pub status: StatusCode,
    pub headers: Headers,
    pub body: Bytes,
    pub stored_at: SystemTime,
    pub request_time: SystemTime,
    pub response_time: SystemTime,
    pub request_headers: Headers,
}

impl CacheEntry {
    pub fn new(
        status: StatusCode,
        headers: Headers,
        body: Bytes,
        request_time: SystemTime,
        response_time: SystemTime,
    ) -> Self {
        Self {
            status,
            headers,
            body,
            stored_at: response_time,
            request_time,
            response_time,
            request_headers: Headers::new(),
        }
    }

    pub fn size(&self) -> usize {
        self.body
            .len()
            .saturating_add(self.headers.total_bytes())
            .saturating_add(self.request_headers.total_bytes())
    }

    pub fn has_validator(&self) -> bool {
        self.headers.contains_str("etag") || self.headers.contains_str("last-modified")
    }
}

pub fn is_fresh(
    entry: &CacheEntry,
    request_headers: &Headers,
    shared: bool,
    now: SystemTime,
) -> bool {
    let response_cc = CacheControl::from_headers(&entry.headers);
    if response_cc.no_store || response_cc.no_cache {
        return false;
    }
    let request_cc = CacheControl::from_headers(request_headers);
    let mut lifetime = freshness_lifetime(&entry.headers, shared, entry.response_time, None);
    if let Some(max_age) = request_cc.max_age {
        lifetime = lifetime.min(Duration::from_secs(max_age));
    }
    let age = current_age(&entry.headers, entry.request_time, entry.response_time, now);
    let fresh = age < lifetime;
    if let Some(min_fresh) = request_cc.min_fresh {
        if !fresh {
            return false;
        }
        let required = age.saturating_add(Duration::from_secs(min_fresh));
        return required <= lifetime;
    }
    if fresh {
        return true;
    }
    let Some(max_stale) = request_cc.max_stale else {
        return false;
    };
    if response_cc.must_revalidate {
        return false;
    }
    if shared && response_cc.proxy_revalidate {
        return false;
    }
    let stale_by = age.saturating_sub(lifetime);
    match max_stale {
        MaxStale::Unlimited => true,
        MaxStale::Seconds(seconds) => stale_by <= Duration::from_secs(seconds),
    }
}

pub fn is_cacheable_method(method: &Method) -> bool {
    matches!(method, Method::Get | Method::Head)
}

pub fn is_default_cacheable_status(status: StatusCode) -> bool {
    matches!(
        status.as_u16(),
        200 | 203 | 204 | 206 | 300 | 301 | 404 | 405 | 410 | 414 | 501
    )
}

pub trait CacheStore {
    fn get(&mut self, key: &CacheKey) -> Option<CacheEntry>;

    fn put(&mut self, key: CacheKey, entry: CacheEntry);

    fn remove(&mut self, key: &CacheKey);

    fn invalidate_uri(&mut self, target: &str) {
        self.remove(&CacheKey::new(Method::Get, target.to_owned()));
        self.remove(&CacheKey::new(Method::Head, target.to_owned()));
        self.remove(&CacheKey::new(Method::Post, target.to_owned()));
    }
}

#[derive(Clone, Debug)]
struct MemorySlot {
    key: CacheKey,
    entry: CacheEntry,
    last_used: u64,
}

#[derive(Clone, Debug)]
pub struct MemoryCacheStore {
    slots: Vec<MemorySlot>,
    max_entries: usize,
    max_entry_bytes: usize,
    clock: u64,
}

impl MemoryCacheStore {
    pub fn new(max_entries: usize, max_entry_bytes: usize) -> Self {
        Self {
            slots: Vec::new(),
            max_entries,
            max_entry_bytes,
            clock: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }

    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn max_entry_bytes(&self) -> usize {
        self.max_entry_bytes
    }

    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn evict(&mut self) {
        while self.slots.len() > self.max_entries && !self.slots.is_empty() {
            let mut victim = 0usize;
            for index in 1..self.slots.len() {
                if self.slots[index].last_used < self.slots[victim].last_used {
                    victim = index;
                }
            }
            self.slots.remove(victim);
        }
    }
}

impl Default for MemoryCacheStore {
    fn default() -> Self {
        Self::new(1024, 1 << 20)
    }
}

impl CacheStore for MemoryCacheStore {
    fn get(&mut self, key: &CacheKey) -> Option<CacheEntry> {
        let last_used = self.clock.wrapping_add(1);
        let position = self.slots.iter().position(|slot| &slot.key == key)?;
        self.clock = last_used;
        let slot = &mut self.slots[position];
        slot.last_used = last_used;
        Some(slot.entry.clone())
    }

    fn put(&mut self, key: CacheKey, entry: CacheEntry) {
        if self.max_entries == 0 || entry.size() > self.max_entry_bytes {
            return;
        }
        let last_used = self.tick();
        if let Some(slot) = self.slots.iter_mut().find(|slot| slot.key == key) {
            slot.entry = entry;
            slot.last_used = last_used;
            return;
        }
        self.slots.push(MemorySlot {
            key,
            entry,
            last_used,
        });
        self.evict();
    }

    fn remove(&mut self, key: &CacheKey) {
        self.slots.retain(|slot| &slot.key != key);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheConfig {
    pub shared: bool,
    pub max_entry_bytes: usize,
    pub max_entries: usize,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            shared: false,
            max_entry_bytes: 1 << 20,
            max_entries: 1024,
        }
    }
}

#[derive(Clone, Debug)]
pub enum LookupResult {
    Fresh(CacheEntry),
    Revalidate(CacheEntry),
    Miss,
    OnlyIfCachedMiss,
    MethodNotCacheable,
}

pub struct HttpCache<S: CacheStore> {
    store: S,
    config: CacheConfig,
}

impl<S: CacheStore> HttpCache<S> {
    pub fn new(store: S, config: CacheConfig) -> Self {
        Self { store, config }
    }

    pub fn store_ref(&self) -> &S {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }

    pub fn into_store(self) -> S {
        self.store
    }

    pub fn config(&self) -> &CacheConfig {
        &self.config
    }

    fn lookup_entry(&mut self, method: &Method, target: &str) -> (Option<CacheEntry>, CacheKey) {
        let direct_key = CacheKey::new(method.clone(), target.to_owned());
        if let Some(entry) = self.store.get(&direct_key) {
            return (Some(entry), direct_key);
        }
        if *method == Method::Head {
            let get_key = CacheKey::new(Method::Get, target.to_owned());
            if let Some(mut entry) = self.store.get(&get_key) {
                entry.body = Bytes::new();
                return (Some(entry), get_key);
            }
        }
        (None, direct_key)
    }

    pub fn lookup(
        &mut self,
        method: &Method,
        target: &str,
        request_headers: &Headers,
        now: SystemTime,
    ) -> LookupResult {
        if !matches!(method, Method::Get | Method::Head | Method::Post) {
            return LookupResult::MethodNotCacheable;
        }
        let request_cc = CacheControl::from_headers(request_headers);
        let (entry, _) = self.lookup_entry(method, target);
        let Some(entry) = entry else {
            return if request_cc.only_if_cached {
                LookupResult::OnlyIfCachedMiss
            } else {
                LookupResult::Miss
            };
        };
        let vary = parse_vary(&entry.headers);
        if vary.star || !vary_matches(&entry.headers, &entry.request_headers, request_headers) {
            return if request_cc.only_if_cached {
                LookupResult::OnlyIfCachedMiss
            } else {
                LookupResult::Miss
            };
        }
        let serve_fresh = !request_cc.no_cache
            && !request_cc.no_store
            && is_fresh(&entry, request_headers, self.config.shared, now);
        if serve_fresh {
            return LookupResult::Fresh(entry);
        }
        if request_cc.only_if_cached {
            return LookupResult::OnlyIfCachedMiss;
        }
        LookupResult::Revalidate(entry)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn store(
        &mut self,
        method: &Method,
        target: &str,
        request_headers: &Headers,
        status: StatusCode,
        response_headers: &Headers,
        body: Bytes,
        request_time: SystemTime,
        response_time: SystemTime,
    ) -> bool {
        if !matches!(method, Method::Get | Method::Head | Method::Post) {
            return false;
        }
        let request_cc = CacheControl::from_headers(request_headers);
        if request_cc.no_store {
            return false;
        }
        let response_cc = CacheControl::from_headers(response_headers);
        if response_cc.no_store {
            return false;
        }
        if self.config.shared && response_cc.private {
            return false;
        }
        if self.config.shared
            && request_headers.contains_str("authorization")
            && !(response_cc.public
                || response_cc.s_maxage.is_some()
                || response_cc.must_revalidate)
        {
            return false;
        }
        let vary = parse_vary(response_headers);
        if vary.star {
            return false;
        }
        let explicit_freshness = response_cc.max_age.is_some()
            || (self.config.shared && response_cc.s_maxage.is_some())
            || response_headers.contains_str("expires");
        if *method == Method::Post && !explicit_freshness {
            return false;
        }
        if !is_default_cacheable_status(status) && !(explicit_freshness || response_cc.public) {
            return false;
        }
        let mut saved_headers = Headers::new();
        if !vary.fields.is_empty() {
            for (name, value) in request_headers.iter() {
                if vary
                    .fields
                    .iter()
                    .any(|field| name.eq_ignore_ascii_case(field))
                {
                    saved_headers.append(name.clone(), value.clone());
                }
            }
        }
        let entry = CacheEntry {
            status,
            headers: response_headers.clone(),
            body,
            stored_at: response_time,
            request_time,
            response_time,
            request_headers: saved_headers,
        };
        if entry.size() > self.config.max_entry_bytes {
            return false;
        }
        self.store
            .put(CacheKey::new(method.clone(), target.to_owned()), entry);
        true
    }

    pub fn update_on_not_modified(
        &mut self,
        method: &Method,
        target: &str,
        request_headers: &Headers,
        response_headers: &Headers,
        response_time: SystemTime,
    ) -> Option<CacheEntry> {
        if !matches!(method, Method::Get | Method::Head | Method::Post) {
            return None;
        }
        let (entry, key) = self.lookup_entry(method, target);
        let mut entry = entry?;
        for (name, value) in response_headers.iter() {
            if matches!(
                name.as_str(),
                "content-length" | "transfer-encoding" | "connection"
            ) {
                continue;
            }
            entry.headers.insert(name.clone(), value.clone());
        }
        let vary = parse_vary(&entry.headers);
        if vary.star {
            self.store.remove(&key);
            return None;
        }
        let mut saved_headers = Headers::new();
        if !vary.fields.is_empty() {
            for (name, value) in request_headers.iter() {
                if vary
                    .fields
                    .iter()
                    .any(|field| name.eq_ignore_ascii_case(field))
                {
                    saved_headers.append(name.clone(), value.clone());
                }
            }
        }
        entry.request_headers = saved_headers;
        entry.stored_at = response_time;
        entry.request_time = response_time;
        entry.response_time = response_time;
        if entry.size() > self.config.max_entry_bytes {
            self.store.remove(&key);
            return None;
        }
        let result = entry.clone();
        self.store.put(key, entry);
        Some(result)
    }

    pub fn invalidate(
        &mut self,
        method: &Method,
        target: &str,
        response_headers: Option<&Headers>,
    ) -> bool {
        if method.is_safe() {
            return false;
        }
        let mut targets = vec![target.to_owned()];
        if let Some(headers) = response_headers {
            for name in ["location", "content-location"] {
                for value in headers.get_all_str(name) {
                    if let Ok(text) = std::str::from_utf8(value.as_bytes()) {
                        targets.push(extract_target(text));
                    }
                }
            }
        }
        for uri in &targets {
            self.store.invalidate_uri(uri);
        }
        true
    }
}

fn extract_target(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    if without_fragment.starts_with('/') {
        return without_fragment.to_owned();
    }
    if let Some(scheme_end) = without_fragment.find("://") {
        let rest = &without_fragment[scheme_end + 3..];
        return match rest.find('/') {
            Some(index) => rest[index..].to_owned(),
            None => "/".to_owned(),
        };
    }
    without_fragment.to_owned()
}
