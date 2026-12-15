use std::fmt;

use crate::status::StatusCode;

pub const NOT_ACCEPTABLE_STATUS: StatusCode = StatusCode::NOT_ACCEPTABLE;

pub const fn not_acceptable_status() -> StatusCode {
    StatusCode::NOT_ACCEPTABLE
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaType {
    pub type_: String,
    pub subtype: String,
    pub params: Vec<(String, String)>,
}

impl MediaType {
    pub fn parse(input: &str) -> Option<Self> {
        let parsed = parse_media_element(input, false, false)?;
        Some(Self {
            type_: parsed.type_,
            subtype: parsed.subtype,
            params: parsed.params,
        })
    }

    pub fn type_(&self) -> &str {
        &self.type_
    }

    pub fn subtype(&self) -> &str {
        &self.subtype
    }

    pub fn params(&self) -> &[(String, String)] {
        &self.params
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Display for MediaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_media_type(f, &self.type_, &self.subtype, &self.params)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRange {
    pub type_: String,
    pub subtype: String,
    pub params: Vec<(String, String)>,
    pub q: u16,
}

impl MediaRange {
    pub fn parse(input: &str) -> Option<Self> {
        let parsed = parse_media_element(input, true, true)?;
        Some(Self {
            type_: parsed.type_,
            subtype: parsed.subtype,
            params: parsed.params,
            q: parsed.q,
        })
    }

    pub fn type_(&self) -> &str {
        &self.type_
    }

    pub fn subtype(&self) -> &str {
        &self.subtype
    }

    pub fn params(&self) -> &[(String, String)] {
        &self.params
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn quality(&self) -> f32 {
        self.q as f32 / 1000.0
    }

    pub fn is_any(&self) -> bool {
        self.type_ == "*" && self.subtype == "*"
    }

    pub fn is_type_wildcard(&self) -> bool {
        self.type_ != "*" && self.subtype == "*"
    }
}

impl fmt::Display for MediaRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_media_type(f, &self.type_, &self.subtype, &self.params)?;
        if self.q != 1000 {
            write!(f, ";q={}", format_q(self.q))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Accept {
    pub ranges: Vec<MediaRange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegotiatedMediaType {
    pub media_type: String,
    pub q: u16,
}

impl Accept {
    pub fn parse(input: &str) -> Self {
        let ranges = split_list(input)
            .into_iter()
            .filter_map(MediaRange::parse)
            .collect();
        Self { ranges }
    }

    pub fn parse_bytes(input: &[u8]) -> Self {
        let text = String::from_utf8_lossy(input);
        Self::parse(&text)
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn negotiate(&self, supported: &[&str]) -> Option<NegotiatedMediaType> {
        if supported.is_empty() {
            return None;
        }
        if self.ranges.is_empty() {
            return Some(NegotiatedMediaType {
                media_type: supported[0].to_string(),
                q: 1000,
            });
        }

        let mut best: Option<(u16, u8, usize, usize, usize, String)> = None;

        for (supported_index, candidate) in supported.iter().enumerate() {
            let media = match MediaType::parse(candidate) {
                Some(media) => media,
                None => continue,
            };
            let mut dominant: Option<(u8, usize, usize, u16)> = None;

            for (range_index, range) in self.ranges.iter().enumerate() {
                let (base, param_count) = match match_media_range(range, &media) {
                    Some(specificity) => specificity,
                    None => continue,
                };
                let replace = match dominant {
                    None => true,
                    Some((best_base, best_params, best_index, _)) => {
                        (base, param_count) > (best_base, best_params)
                            || ((base, param_count) == (best_base, best_params)
                                && range_index < best_index)
                    }
                };
                if replace {
                    dominant = Some((base, param_count, range_index, range.q));
                }
            }

            let (base, param_count, range_index, q) = match dominant {
                Some(value) => value,
                None => continue,
            };
            if q == 0 {
                continue;
            }

            let replace = match &best {
                None => true,
                Some((best_q, best_base, best_params, best_range, best_supported, _)) => {
                    (q, base, param_count) > (*best_q, *best_base, *best_params)
                        || ((q, base, param_count) == (*best_q, *best_base, *best_params)
                            && (range_index, supported_index) < (*best_range, *best_supported))
                }
            };
            if replace {
                best = Some((
                    q,
                    base,
                    param_count,
                    range_index,
                    supported_index,
                    candidate.to_string(),
                ));
            }
        }

        best.map(|(q, _, _, _, _, media_type)| NegotiatedMediaType { media_type, q })
    }

    pub fn negotiate_media_type(&self, supported: &[&str]) -> Option<String> {
        self.negotiate(supported).map(|result| result.media_type)
    }
}

impl fmt::Display for Accept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, range) in self.ranges.iter().enumerate() {
            if index > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{range}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodingRange {
    pub coding: String,
    pub q: u16,
}

impl EncodingRange {
    pub fn parse(input: &str) -> Option<Self> {
        let (coding, q) = parse_weighted_token(input, is_valid_encoding)?;
        Some(Self {
            coding: coding.to_ascii_lowercase(),
            q,
        })
    }

    pub fn quality(&self) -> f32 {
        self.q as f32 / 1000.0
    }
}

impl fmt::Display for EncodingRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.coding)?;
        if self.q != 1000 {
            write!(f, ";q={}", format_q(self.q))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcceptEncoding {
    pub ranges: Vec<EncodingRange>,
}

impl AcceptEncoding {
    pub fn parse(input: &str) -> Self {
        let ranges = split_list(input)
            .into_iter()
            .filter_map(EncodingRange::parse)
            .collect();
        Self { ranges }
    }

    pub fn parse_bytes(input: &[u8]) -> Self {
        let text = String::from_utf8_lossy(input);
        Self::parse(&text)
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn negotiate(&self, supported: &[&str]) -> Option<String> {
        if supported.is_empty() {
            return None;
        }
        if self.ranges.is_empty() {
            return supported
                .iter()
                .find(|coding| coding.eq_ignore_ascii_case("identity"))
                .map(|coding| coding.to_string());
        }

        let mut best: Option<(u16, bool, usize, usize, String)> = None;

        for (supported_index, candidate) in supported.iter().enumerate() {
            let lower = candidate.to_ascii_lowercase();
            let selected = self
                .ranges
                .iter()
                .enumerate()
                .find(|(_, range)| range.coding != "*" && range.coding.eq_ignore_ascii_case(&lower))
                .map(|(index, range)| (range.q, true, index))
                .or_else(|| {
                    self.ranges
                        .iter()
                        .enumerate()
                        .find(|(_, range)| range.coding == "*")
                        .map(|(index, range)| (range.q, false, index))
                })
                .or_else(|| {
                    if lower == "identity" {
                        Some((1000, false, usize::MAX))
                    } else {
                        None
                    }
                });

            let (q, exact, range_index) = match selected {
                Some(value) => value,
                None => continue,
            };
            if q == 0 {
                continue;
            }

            let replace = match &best {
                None => true,
                Some((best_q, best_exact, best_range, best_supported, _)) => {
                    (q, exact) > (*best_q, *best_exact)
                        || ((q, exact) == (*best_q, *best_exact)
                            && (range_index, supported_index) < (*best_range, *best_supported))
                }
            };
            if replace {
                best = Some((
                    q,
                    exact,
                    range_index,
                    supported_index,
                    candidate.to_string(),
                ));
            }
        }

        best.map(|(_, _, _, _, coding)| coding)
    }
}

impl fmt::Display for AcceptEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, range) in self.ranges.iter().enumerate() {
            if index > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{range}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageRange {
    pub tag: String,
    pub q: u16,
}

impl LanguageRange {
    pub fn parse(input: &str) -> Option<Self> {
        let (tag, q) = parse_weighted_token(input, is_valid_language_range)?;
        Some(Self {
            tag: tag.to_ascii_lowercase(),
            q,
        })
    }

    pub fn quality(&self) -> f32 {
        self.q as f32 / 1000.0
    }

    pub fn is_any(&self) -> bool {
        self.tag == "*"
    }
}

impl fmt::Display for LanguageRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.tag)?;
        if self.q != 1000 {
            write!(f, ";q={}", format_q(self.q))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcceptLanguage {
    pub ranges: Vec<LanguageRange>,
}

impl AcceptLanguage {
    pub fn parse(input: &str) -> Self {
        let ranges = split_list(input)
            .into_iter()
            .filter_map(LanguageRange::parse)
            .collect();
        Self { ranges }
    }

    pub fn parse_bytes(input: &[u8]) -> Self {
        let text = String::from_utf8_lossy(input);
        Self::parse(&text)
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn negotiate(&self, supported: &[&str]) -> Option<String> {
        if supported.is_empty() {
            return None;
        }
        if self.ranges.is_empty() {
            return Some(supported[0].to_string());
        }

        let mut best: Option<(u16, u32, usize, usize, String)> = None;

        for (supported_index, candidate) in supported.iter().enumerate() {
            let lower = candidate.to_ascii_lowercase();
            let mut dominant: Option<(u32, usize, u16)> = None;

            for (range_index, range) in self.ranges.iter().enumerate() {
                let score = match match_language_range(&range.tag, &lower) {
                    Some(score) => score,
                    None => continue,
                };
                let replace = match dominant {
                    None => true,
                    Some((best_score, best_index, _)) => {
                        score > best_score || (score == best_score && range_index < best_index)
                    }
                };
                if replace {
                    dominant = Some((score, range_index, range.q));
                }
            }

            let (score, range_index, q) = match dominant {
                Some(value) => value,
                None => continue,
            };
            if q == 0 {
                continue;
            }

            let replace = match &best {
                None => true,
                Some((best_q, best_score, best_range, best_supported, _)) => {
                    (q, score) > (*best_q, *best_score)
                        || ((q, score) == (*best_q, *best_score)
                            && (range_index, supported_index) < (*best_range, *best_supported))
                }
            };
            if replace {
                best = Some((
                    q,
                    score,
                    range_index,
                    supported_index,
                    candidate.to_string(),
                ));
            }
        }

        best.map(|(_, _, _, _, language)| language)
    }
}

impl fmt::Display for AcceptLanguage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, range) in self.ranges.iter().enumerate() {
            if index > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{range}")?;
        }
        Ok(())
    }
}

pub fn negotiate_media_type(accept: &[u8], supported: &[&str]) -> Option<String> {
    let text = String::from_utf8_lossy(accept);
    Accept::parse(&text).negotiate_media_type(supported)
}

pub fn negotiate_media_type_weighted(
    accept: &[u8],
    supported: &[&str],
) -> Option<NegotiatedMediaType> {
    let text = String::from_utf8_lossy(accept);
    Accept::parse(&text).negotiate(supported)
}

pub fn negotiate_encoding(accept_encoding: Option<&[u8]>, supported: &[&str]) -> Option<String> {
    match accept_encoding {
        None => supported.first().map(|coding| coding.to_string()),
        Some(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            AcceptEncoding::parse(&text).negotiate(supported)
        }
    }
}

pub fn negotiate_language(accept_language: Option<&[u8]>, supported: &[&str]) -> Option<String> {
    match accept_language {
        None => supported.first().map(|language| language.to_string()),
        Some(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            AcceptLanguage::parse(&text).negotiate(supported)
        }
    }
}

struct ParsedMedia {
    type_: String,
    subtype: String,
    params: Vec<(String, String)>,
    q: u16,
}

struct Cursor<'a> {
    text: &'a str,
    bytes: &'a [u8],
    index: usize,
}

impl<'a> Cursor<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            index: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.index).copied()
    }

    fn skip_ows(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.index += 1;
        }
    }

    fn consume_token(&mut self) -> Option<String> {
        let start = self.index;
        while let Some(byte) = self.peek() {
            if is_tchar(byte) {
                self.index += 1;
            } else {
                break;
            }
        }
        if self.index == start {
            return None;
        }
        Some(self.text[start..self.index].to_string())
    }

    fn parse_quoted(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.index += 1;
        let mut value = Vec::new();
        loop {
            let byte = self.peek()?;
            self.index += 1;
            match byte {
                b'"' => return String::from_utf8(value).ok(),
                b'\\' => {
                    let escaped = self.peek()?;
                    if escaped == b'\r' || escaped == b'\n' || escaped == 0x7f {
                        return None;
                    }
                    self.index += 1;
                    value.push(escaped);
                }
                b'\t' | b' ' | 0x21 | 0x23..=0x5b | 0x5d..=0x7e | 0x80..=0xff => {
                    value.push(byte);
                }
                _ => return None,
            }
        }
    }
}

fn parse_media_element(input: &str, allow_wildcards: bool, allow_q: bool) -> Option<ParsedMedia> {
    let mut cursor = Cursor::new(input);
    cursor.skip_ows();
    let type_ = cursor.consume_token()?.to_ascii_lowercase();
    cursor.skip_ows();
    if cursor.peek()? != b'/' {
        return None;
    }
    cursor.index += 1;
    cursor.skip_ows();
    let subtype = cursor.consume_token()?.to_ascii_lowercase();
    let mut params: Vec<(String, String)> = Vec::new();
    let mut q = 1000;
    let mut has_q = false;

    loop {
        cursor.skip_ows();
        match cursor.peek() {
            None => break,
            Some(b';') => {
                cursor.index += 1;
                cursor.skip_ows();
                cursor.peek()?;
                let name = cursor.consume_token()?.to_ascii_lowercase();
                cursor.skip_ows();
                if cursor.peek()? != b'=' {
                    return None;
                }
                cursor.index += 1;
                cursor.skip_ows();
                let quoted = cursor.peek() == Some(b'"');
                let value = if quoted {
                    cursor.parse_quoted()?
                } else {
                    cursor.consume_token()?
                };
                cursor.skip_ows();
                if allow_q && name == "q" {
                    if quoted || has_q {
                        return None;
                    }
                    q = parse_qvalue(&value)?;
                    has_q = true;
                } else {
                    params.push((name, value));
                }
            }
            _ => return None,
        }
    }

    if allow_wildcards {
        if type_ == "*" && subtype != "*" {
            return None;
        }
    } else if type_ == "*" || subtype == "*" {
        return None;
    }

    Some(ParsedMedia {
        type_,
        subtype,
        params,
        q,
    })
}

fn parse_weighted_token(input: &str, validate: fn(&str) -> bool) -> Option<(String, u16)> {
    let mut cursor = Cursor::new(input);
    cursor.skip_ows();
    let token = cursor.consume_token()?;
    if !validate(&token) {
        return None;
    }
    let mut q = 1000;
    let mut seen_q = false;

    loop {
        cursor.skip_ows();
        match cursor.peek() {
            None => break,
            Some(b';') => {
                cursor.index += 1;
                cursor.skip_ows();
                let name = cursor.consume_token()?.to_ascii_lowercase();
                if name != "q" || seen_q {
                    return None;
                }
                cursor.skip_ows();
                if cursor.peek()? != b'=' {
                    return None;
                }
                cursor.index += 1;
                cursor.skip_ows();
                if cursor.peek() == Some(b'"') {
                    return None;
                }
                let value = cursor.consume_token()?;
                cursor.skip_ows();
                q = parse_qvalue(&value)?;
                seen_q = true;
            }
            _ => return None,
        }
    }

    Some((token, q))
}

fn split_list(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut index = 0;
    let mut in_quotes = false;
    let mut escaped = false;

    while index < bytes.len() {
        let byte = bytes[index];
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
            out.push(&input[start..index]);
            start = index + 1;
        }
        index += 1;
    }
    out.push(&input[start..]);
    out
}

fn is_tchar(byte: u8) -> bool {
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

fn is_token_value(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(is_tchar)
}

fn parse_qvalue(value: &str) -> Option<u16> {
    if value == "0" {
        return Some(0);
    }
    if value == "1" {
        return Some(1000);
    }
    if let Some(rest) = value.strip_prefix("0.") {
        if rest.len() <= 3 && rest.bytes().all(|byte| byte.is_ascii_digit()) {
            let fractional = if rest.is_empty() {
                0u16
            } else {
                rest.parse::<u16>().ok()?
            };
            let scale = match rest.len() {
                0 => 1000u16,
                1 => 100,
                2 => 10,
                _ => 1,
            };
            return Some(fractional * scale);
        }
        return None;
    }
    if let Some(rest) = value.strip_prefix("1.") {
        if rest.len() <= 3 && rest.bytes().all(|byte| byte == b'0') {
            return Some(1000);
        }
    }
    None
}

fn format_q(q: u16) -> String {
    if q >= 1000 {
        "1".to_string()
    } else if q == 0 {
        "0".to_string()
    } else {
        format!("0.{:03}", q).trim_end_matches('0').to_string()
    }
}

fn write_media_type(
    f: &mut fmt::Formatter<'_>,
    type_: &str,
    subtype: &str,
    params: &[(String, String)],
) -> fmt::Result {
    write!(f, "{type_}/{subtype}")?;
    for (name, value) in params {
        write!(f, ";{name}=")?;
        if is_token_value(value) {
            write!(f, "{value}")?;
        } else {
            write!(f, "\"")?;
            for ch in value.chars() {
                if ch == '"' || ch == '\\' {
                    write!(f, "\\{ch}")?;
                } else {
                    write!(f, "{ch}")?;
                }
            }
            write!(f, "\"")?;
        }
    }
    Ok(())
}

fn params_match(range_params: &[(String, String)], media_params: &[(String, String)]) -> bool {
    range_params.iter().all(|(range_name, range_value)| {
        media_params.iter().any(|(media_name, media_value)| {
            range_name.eq_ignore_ascii_case(media_name)
                && range_value.eq_ignore_ascii_case(media_value)
        })
    })
}

fn match_media_range(range: &MediaRange, media: &MediaType) -> Option<(u8, usize)> {
    let base = if range.type_ == "*" {
        if range.subtype != "*" {
            return None;
        }
        0
    } else if !range.type_.eq_ignore_ascii_case(&media.type_) {
        return None;
    } else if range.subtype == "*" {
        1
    } else if range.subtype.eq_ignore_ascii_case(&media.subtype) {
        2
    } else {
        return None;
    };

    if !params_match(&range.params, &media.params) {
        return None;
    }
    Some((base, range.params.len()))
}

fn is_valid_encoding(coding: &str) -> bool {
    if coding == "*" {
        return true;
    }
    !coding.is_empty() && !coding.contains('*') && coding.bytes().all(is_tchar)
}

fn is_valid_language_range(tag: &str) -> bool {
    if tag == "*" {
        return true;
    }
    let mut parts = tag.split('-');
    let first = match parts.next() {
        Some(value) => value,
        None => return false,
    };
    if first.is_empty() || first.len() > 8 || !first.bytes().all(|byte| byte.is_ascii_alphabetic())
    {
        return false;
    }
    for part in parts {
        if part.is_empty()
            || part.len() > 8
            || !part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return false;
        }
    }
    true
}

fn match_language_range(range_tag: &str, supported: &str) -> Option<u32> {
    if range_tag == "*" {
        return Some(0);
    }
    if supported == range_tag {
        return Some(2_000_000 + range_tag.len() as u32);
    }
    if supported.starts_with(range_tag) && supported.as_bytes().get(range_tag.len()) == Some(&b'-')
    {
        return Some(1_000_000 + range_tag.len() as u32);
    }
    None
}
