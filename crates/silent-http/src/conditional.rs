use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::headers::Headers;
use crate::method::Method;
use crate::util::trim_ows;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ETag {
    weak: bool,
    tag: String,
}

impl ETag {
    pub fn strong(tag: impl Into<String>) -> Self {
        Self {
            weak: false,
            tag: tag.into(),
        }
    }

    pub fn weak(tag: impl Into<String>) -> Self {
        Self {
            weak: true,
            tag: tag.into(),
        }
    }

    pub fn parse(input: &str) -> Option<Self> {
        Self::parse_bytes(input.as_bytes())
    }

    pub fn parse_bytes(input: &[u8]) -> Option<Self> {
        let (weak, rest) = if let Some(rest) = input.strip_prefix(b"W/") {
            (true, rest)
        } else {
            (false, input)
        };
        if rest.len() < 2 || rest.first() != Some(&b'"') || rest.last() != Some(&b'"') {
            return None;
        }
        let opaque = &rest[1..rest.len() - 1];
        if !opaque.iter().all(|&byte| is_etag_byte(byte)) {
            return None;
        }
        let tag = std::str::from_utf8(opaque).ok()?.to_owned();
        Some(Self { weak, tag })
    }

    pub fn is_weak(&self) -> bool {
        self.weak
    }

    pub fn is_strong(&self) -> bool {
        !self.weak
    }

    pub fn opaque_tag(&self) -> &str {
        &self.tag
    }

    pub fn strong_eq(&self, other: &Self) -> bool {
        !self.weak && !other.weak && self.tag == other.tag
    }

    pub fn weak_eq(&self, other: &Self) -> bool {
        self.tag == other.tag
    }
}

fn is_etag_byte(byte: u8) -> bool {
    byte == 0x21 || (0x23..=0x7e).contains(&byte) || byte >= 0x80
}

impl fmt::Display for ETag {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.weak {
            formatter.write_str("W/")?;
        }
        write!(formatter, "\"{}\"", self.tag)
    }
}

impl FromStr for ETag {
    type Err = ();

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input).ok_or(())
    }
}

impl TryFrom<&str> for ETag {
    type Error = ();

    fn try_from(input: &str) -> Result<Self, Self::Error> {
        Self::parse(input).ok_or(())
    }
}

impl TryFrom<&[u8]> for ETag {
    type Error = ();

    fn try_from(input: &[u8]) -> Result<Self, Self::Error> {
        Self::parse_bytes(input).ok_or(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HttpDate {
    timestamp: i64,
}

const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const DAY_NAMES_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

const DAY_NAMES_FULL: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

fn month_from_name(name: &str) -> Option<u32> {
    MONTH_NAMES
        .iter()
        .position(|&month| month.eq_ignore_ascii_case(name))
        .map(|index| index as u32 + 1)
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

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = (i64::from(month) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

fn weekday_from_days(days: i64) -> usize {
    (days + 4).rem_euclid(7) as usize
}

fn current_utc_year() -> i64 {
    let timestamp = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(error) => -(error.duration().as_secs() as i64),
    };
    let (year, _, _) = civil_from_days(timestamp.div_euclid(86_400));
    year
}

fn parse_fixed_digits(bytes: &[u8], start: usize, len: usize) -> Option<u32> {
    if start + len > bytes.len() {
        return None;
    }
    let mut value = 0u32;
    for &byte in &bytes[start..start + len] {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

fn parse_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }
    parse_fixed_digits(bytes, 0, bytes.len())
}

fn parse_time(token: &str) -> Option<(u32, u32, u32)> {
    let bytes = token.as_bytes();
    if bytes.len() != 8 || bytes[2] != b':' || bytes[5] != b':' {
        return None;
    }
    let hour = parse_fixed_digits(bytes, 0, 2)?;
    let minute = parse_fixed_digits(bytes, 3, 2)?;
    let second = parse_fixed_digits(bytes, 6, 2)?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    if second == 60 && !(hour == 23 && minute == 59) {
        return None;
    }
    Some((hour, minute, second))
}

fn build_date(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    weekday: Option<usize>,
) -> Option<HttpDate> {
    if !(0..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    if day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if let Some(weekday) = weekday {
        if weekday_from_days(days) != weekday {
            return None;
        }
    }
    let timestamp = if second == 60 {
        days.checked_add(1)?.checked_mul(86_400)?
    } else {
        days.checked_mul(86_400)?
            .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))?
    };
    Some(HttpDate { timestamp })
}

impl HttpDate {
    pub fn from_unix_timestamp(timestamp: i64) -> Option<Self> {
        let (year, _, _) = civil_from_days(timestamp.div_euclid(86_400));
        if (0..=9999).contains(&year) {
            Some(Self { timestamp })
        } else {
            None
        }
    }

    pub fn as_unix_timestamp(&self) -> i64 {
        self.timestamp
    }

    pub fn parse(input: &str) -> Option<Self> {
        Self::parse_bytes(input.as_bytes())
    }

    pub fn parse_with_reference_year(input: &str, reference_year: i64) -> Option<Self> {
        Self::parse_bytes_with_reference_year(input.as_bytes(), reference_year)
    }

    pub fn parse_bytes(input: &[u8]) -> Option<Self> {
        Self::parse_bytes_with_reference_year(input, current_utc_year())
    }

    fn parse_bytes_with_reference_year(input: &[u8], reference_year: i64) -> Option<Self> {
        let text = std::str::from_utf8(input).ok()?.trim();
        let tokens: Vec<&str> = text.split_ascii_whitespace().collect();
        match tokens.as_slice() {
            [weekday, day, month, year, time, zone] if tokens.len() == 6 => {
                let weekday_name = weekday.strip_suffix(',')?;
                let weekday = DAY_NAMES_SHORT
                    .iter()
                    .position(|&name| name.eq_ignore_ascii_case(weekday_name))?;
                if !zone.eq_ignore_ascii_case("GMT") {
                    return None;
                }
                let day = parse_digits(day.as_bytes())?;
                let month = month_from_name(month)?;
                if year.len() != 4 {
                    return None;
                }
                let year = i64::from(parse_fixed_digits(year.as_bytes(), 0, 4)?);
                let (hour, minute, second) = parse_time(time)?;
                build_date(year, month, day, hour, minute, second, Some(weekday))
            }
            [weekday, date, time, zone] if tokens.len() == 4 => {
                let weekday_name = weekday.strip_suffix(',')?;
                let weekday = DAY_NAMES_FULL
                    .iter()
                    .position(|&name| name.eq_ignore_ascii_case(weekday_name))?;
                if !zone.eq_ignore_ascii_case("GMT") {
                    return None;
                }
                let mut parts = date.split('-');
                let day = parse_digits(parts.next()?.as_bytes())?;
                let month = month_from_name(parts.next()?)?;
                let year_text = parts.next()?;
                if parts.next().is_some() || year_text.len() != 2 {
                    return None;
                }
                let short_year = i64::from(parse_digits(year_text.as_bytes())?);
                let mut year = reference_year.div_euclid(100) * 100 + short_year;
                if year > reference_year + 50 {
                    year -= 100;
                }
                let (hour, minute, second) = parse_time(time)?;
                build_date(year, month, day, hour, minute, second, Some(weekday))
            }
            [weekday, month, day, time, year] if tokens.len() == 5 => {
                let weekday = DAY_NAMES_SHORT
                    .iter()
                    .position(|&name| name.eq_ignore_ascii_case(weekday))?;
                let month = month_from_name(month)?;
                let day = parse_digits(day.as_bytes())?;
                let year_bytes = year.as_bytes();
                if year_bytes.len() != 4 {
                    return None;
                }
                let year = i64::from(parse_fixed_digits(year_bytes, 0, 4)?);
                let (hour, minute, second) = parse_time(time)?;
                build_date(year, month, day, hour, minute, second, Some(weekday))
            }
            _ => None,
        }
    }

    pub fn parts(&self) -> (i64, u32, u32, u32, u32, u32) {
        let days = self.timestamp.div_euclid(86_400);
        let seconds = self.timestamp.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        let hour = (seconds / 3600) as u32;
        let minute = ((seconds % 3600) / 60) as u32;
        let second = (seconds % 60) as u32;
        (year, month, day, hour, minute, second)
    }
}

impl fmt::Display for HttpDate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day, hour, minute, second) = self.parts();
        let weekday = weekday_from_days(self.timestamp.div_euclid(86_400));
        write!(
            formatter,
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
            DAY_NAMES_SHORT[weekday],
            day,
            MONTH_NAMES[(month - 1) as usize],
            year,
            hour,
            minute,
            second
        )
    }
}

impl FromStr for HttpDate {
    type Err = ();

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input).ok_or(())
    }
}

impl TryFrom<&str> for HttpDate {
    type Error = ();

    fn try_from(input: &str) -> Result<Self, Self::Error> {
        Self::parse(input).ok_or(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PreconditionResult {
    Proceed,
    NotModified,
    PreconditionFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IfRangeResult {
    Match,
    NoMatch,
    Absent,
}

struct EntityTagList {
    wildcard: bool,
    tags: Vec<ETag>,
}

impl EntityTagList {
    fn matches_strong(&self, resource_etag: Option<&ETag>, exists: bool) -> bool {
        if self.wildcard {
            return exists;
        }
        let Some(resource_etag) = resource_etag else {
            return false;
        };
        self.tags
            .iter()
            .any(|candidate| candidate.strong_eq(resource_etag))
    }

    fn matches_weak(&self, resource_etag: Option<&ETag>, exists: bool) -> bool {
        if self.wildcard {
            return exists;
        }
        let Some(resource_etag) = resource_etag else {
            return false;
        };
        self.tags
            .iter()
            .any(|candidate| candidate.weak_eq(resource_etag))
    }
}

fn parse_etag_list_value(value: &[u8], list: &mut EntityTagList) {
    let trimmed = trim_ows(value);
    if trimmed == b"*" {
        list.wildcard = true;
        return;
    }
    if trimmed.is_empty() {
        return;
    }
    let mut index = 0;
    while index < value.len() {
        while index < value.len() && (value[index] == b' ' || value[index] == b'\t') {
            index += 1;
        }
        if index >= value.len() {
            break;
        }
        let start = index;
        let mut in_quotes = false;
        while index < value.len() {
            match value[index] {
                b'"' => in_quotes = !in_quotes,
                b',' if !in_quotes => break,
                _ => {}
            }
            index += 1;
        }
        let part = trim_ows(&value[start..index]);
        if part == b"*" {
            list.wildcard = true;
        } else if let Some(etag) = ETag::parse_bytes(part) {
            list.tags.push(etag);
        }
        if index < value.len() && value[index] == b',' {
            index += 1;
        }
    }
}

fn parse_etag_list_head(headers: &Headers, name: &str) -> Option<EntityTagList> {
    let mut found = false;
    let mut list = EntityTagList {
        wildcard: false,
        tags: Vec::new(),
    };
    for value in headers.get_all_str(name) {
        found = true;
        parse_etag_list_value(value.as_bytes(), &mut list);
    }
    if !found || (list.wildcard && !list.tags.is_empty()) {
        None
    } else {
        Some(list)
    }
}

fn parse_single_date(headers: &Headers, name: &str) -> Option<HttpDate> {
    if headers.count_str(name) != 1 {
        return None;
    }
    let value = headers.get_str(name)?;
    HttpDate::parse_bytes(value.as_bytes())
}

fn is_get_or_head(method: &Method) -> bool {
    matches!(method, Method::Get | Method::Head)
}

pub fn evaluate_preconditions(
    headers: &Headers,
    method: &Method,
    resource_etag: Option<&ETag>,
    last_modified: Option<HttpDate>,
    exists: bool,
    _now: HttpDate,
) -> PreconditionResult {
    if matches!(method, Method::Connect | Method::Options | Method::Trace) {
        return PreconditionResult::Proceed;
    }

    let if_match = parse_etag_list_head(headers, "if-match");
    if let Some(ref list) = if_match {
        if !list.matches_strong(resource_etag, exists) {
            return PreconditionResult::PreconditionFailed;
        }
    }

    if if_match.is_none() && headers.contains_str("if-unmodified-since") {
        if let Some(condition_date) = parse_single_date(headers, "if-unmodified-since") {
            if let Some(last_modified) = last_modified {
                if last_modified > condition_date {
                    return PreconditionResult::PreconditionFailed;
                }
            }
        }
    }

    let if_none_match = parse_etag_list_head(headers, "if-none-match");
    if let Some(ref list) = if_none_match {
        if list.matches_weak(resource_etag, exists) {
            return if is_get_or_head(method) {
                PreconditionResult::NotModified
            } else {
                PreconditionResult::PreconditionFailed
            };
        }
    }

    if if_none_match.is_none()
        && is_get_or_head(method)
        && headers.contains_str("if-modified-since")
    {
        if let Some(condition_date) = parse_single_date(headers, "if-modified-since") {
            if let Some(last_modified) = last_modified {
                if last_modified <= condition_date {
                    return PreconditionResult::NotModified;
                }
            }
        }
    }

    PreconditionResult::Proceed
}

pub fn evaluate_if_range(
    headers: &Headers,
    resource_etag: Option<&ETag>,
    last_modified: Option<HttpDate>,
) -> IfRangeResult {
    evaluate_if_range_with_date_strength(headers, resource_etag, last_modified, true)
}

pub fn evaluate_if_range_with_date_strength(
    headers: &Headers,
    resource_etag: Option<&ETag>,
    last_modified: Option<HttpDate>,
    date_is_strong: bool,
) -> IfRangeResult {
    let if_range_count = headers.count_str("if-range");
    if if_range_count == 0 || !headers.contains_str("range") {
        return IfRangeResult::Absent;
    }
    if if_range_count > 1 {
        return IfRangeResult::NoMatch;
    }
    let Some(value) = headers.get_str("if-range") else {
        return IfRangeResult::Absent;
    };
    let bytes = trim_ows(value.as_bytes());
    if bytes.is_empty() {
        return IfRangeResult::NoMatch;
    }
    if bytes.starts_with(b"\"") || bytes.starts_with(b"W/") {
        let Some(etag) = ETag::parse_bytes(bytes) else {
            return IfRangeResult::NoMatch;
        };
        if etag.is_weak() {
            return IfRangeResult::NoMatch;
        }
        return match resource_etag {
            Some(resource) if etag.strong_eq(resource) => IfRangeResult::Match,
            _ => IfRangeResult::NoMatch,
        };
    }
    if !date_is_strong {
        return IfRangeResult::NoMatch;
    }
    let Some(date) = HttpDate::parse_bytes(bytes) else {
        return IfRangeResult::NoMatch;
    };
    match last_modified {
        Some(resource_date) if resource_date == date => IfRangeResult::Match,
        _ => IfRangeResult::NoMatch,
    }
}
