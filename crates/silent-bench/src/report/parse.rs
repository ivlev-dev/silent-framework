#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClientMetrics {
    pub rps: Option<f64>,
    pub p50_us: Option<f64>,
    pub p99_us: Option<f64>,
    pub duration_ms: Option<f64>,
    pub requests: Option<u64>,
    pub errors: Option<u64>,
}

pub fn parse_number(raw: &str) -> Option<f64> {
    let cleaned: String = raw
        .chars()
        .filter(|character| {
            !character.is_whitespace() && *character != '\u{a0}' && *character != '_'
        })
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    let normalized = if cleaned.contains('.') && cleaned.contains(',') {
        cleaned.replace(',', "")
    } else {
        cleaned.replace(',', ".")
    };
    let value: f64 = normalized.parse().ok()?;
    value.is_finite().then_some(value)
}

fn strip_unit(raw: &str) -> (&str, &str) {
    let index = raw
        .char_indices()
        .find(|(_, character)| character.is_alphabetic())
        .map(|(index, _)| index)
        .unwrap_or(raw.len());
    raw.split_at(index)
}

pub fn parse_latency_us(raw: &str) -> Option<f64> {
    let (number, unit) = strip_unit(raw.trim());
    let value = parse_number(number)?;
    let multiplier = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "us" | "µs" => 1.0,
        "ns" => 0.001,
        "ms" => 1_000.0,
        "s" => 1_000_000.0,
        _ => return None,
    };
    let micros = value * multiplier;
    micros.is_finite().then_some(micros)
}

fn parse_seconds(raw: &str) -> Option<f64> {
    let (number, unit) = strip_unit(raw.trim());
    let value = parse_number(number)?;
    let unit = unit.trim().trim_end_matches(',');
    match unit.to_ascii_lowercase().as_str() {
        "" | "s" => Some(value),
        "ms" => Some(value / 1_000.0),
        _ => None,
    }
}

fn parse_count(raw: &str) -> Option<u64> {
    let cleaned: String = raw
        .chars()
        .filter(|character| character.is_ascii_digit())
        .collect();
    cleaned.parse().ok()
}

pub fn parse_wrk(output: &str) -> ClientMetrics {
    let mut metrics = ClientMetrics::default();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Requests/sec:") {
            metrics.rps = parse_number(rest);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Socket errors:") {
            let sum: u64 = rest
                .split(|character: char| character == ',' || character.is_whitespace())
                .filter(|token| !token.is_empty() && token.chars().all(|c| c.is_ascii_digit()))
                .filter_map(parse_count)
                .sum();
            metrics.errors = Some(metrics.errors.unwrap_or(0) + sum);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Non-2xx or 3xx responses:") {
            if let Some(count) = parse_count(rest) {
                metrics.errors = Some(metrics.errors.unwrap_or(0) + count);
            }
            continue;
        }
        if let Some((count, rest)) = trimmed.split_once(" requests in ") {
            metrics.requests = parse_count(count);
            metrics.duration_ms = parse_seconds(rest)
                .or_else(|| rest.split_whitespace().next().and_then(parse_seconds))
                .map(|seconds| seconds * 1_000.0);
            continue;
        }
        let mut tokens = trimmed.split_whitespace();
        let Some(percentile) = tokens.next() else {
            continue;
        };
        let Some(value) = tokens.next() else {
            continue;
        };
        match percentile {
            "50%" => metrics.p50_us = parse_latency_us(value),
            "99%" => metrics.p99_us = parse_latency_us(value),
            _ => {}
        }
    }
    metrics
}

pub fn parse_loadgen(output: &str) -> ClientMetrics {
    let mut metrics = ClientMetrics::default();
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("rps=") {
            metrics.rps = parse_number(rest);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("latency_us ") {
            for token in rest.split_whitespace() {
                let Some((name, value)) = token.split_once('=') else {
                    continue;
                };
                match name {
                    "p50" => metrics.p50_us = parse_number(value),
                    "p99" => metrics.p99_us = parse_number(value),
                    _ => {}
                }
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("ok=") {
            let mut tokens = rest.split_whitespace();
            metrics.requests = tokens.next().and_then(parse_count);
            for token in tokens {
                if let Some((name, value)) = token.split_once('=') {
                    match name {
                        "errors" => metrics.errors = parse_count(value),
                        "duration_ms" => metrics.duration_ms = parse_number(value),
                        _ => {}
                    }
                }
            }
        }
    }
    metrics
}
