use std::collections::HashMap;

use crate::url::{join_paths, normalize_path, split_path};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Static(String),
    Param(String),
    Wildcard(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutePattern {
    raw: String,
    segments: Vec<Segment>,
}

impl RoutePattern {
    pub fn new(path: &str) -> Self {
        let raw = normalize_path(path);
        let segments = raw
            .trim_start_matches('/')
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(parse_segment)
            .collect();
        Self { raw, segments }
    }

    pub fn with_prefix(&self, prefix: &str) -> Self {
        Self::new(&join_paths(prefix, &self.raw))
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn specificity(&self) -> u32 {
        self.segments
            .iter()
            .map(|segment| match segment {
                Segment::Static(_) => 4,
                Segment::Param(_) => 2,
                Segment::Wildcard(_) => 1,
            })
            .sum()
    }

    pub fn param_names(&self) -> Vec<String> {
        self.segments
            .iter()
            .filter_map(|segment| match segment {
                Segment::Param(name) => Some(name.clone()),
                Segment::Wildcard(name) => Some(name.clone().unwrap_or_else(|| "*".to_owned())),
                Segment::Static(_) => None,
            })
            .collect()
    }

    pub fn capture(&self, path: &str) -> Option<HashMap<String, String>> {
        let request_segments = split_path(path);
        let mut params = HashMap::new();
        let mut request_index = 0;
        for (pattern_index, segment) in self.segments.iter().enumerate() {
            match segment {
                Segment::Static(expected) => {
                    let actual = request_segments.get(request_index)?;
                    if expected != actual {
                        return None;
                    }
                    request_index += 1;
                }
                Segment::Param(name) => {
                    let actual = request_segments.get(request_index)?;
                    params.insert(name.clone(), actual.clone());
                    request_index += 1;
                }
                Segment::Wildcard(name) => {
                    let rest = request_segments[request_index..].join("/");
                    params.insert(name.clone().unwrap_or_else(|| "*".to_owned()), rest);
                    return Some(params);
                }
            }
            if pattern_index + 1 == self.segments.len() && request_index != request_segments.len() {
                return None;
            }
        }
        if request_index == request_segments.len() {
            Some(params)
        } else {
            None
        }
    }
}

fn parse_segment(segment: &str) -> Segment {
    if segment == "*" {
        return Segment::Wildcard(None);
    }
    if let Some(name) = segment
        .strip_prefix("{*")
        .and_then(|rest| rest.strip_suffix('}'))
        .filter(|name| !name.is_empty())
    {
        return Segment::Wildcard(Some(name.to_owned()));
    }
    if let Some(name) = segment
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .filter(|name| !name.is_empty() && !name.starts_with('*'))
    {
        return Segment::Param(name.to_owned());
    }
    Segment::Static(segment.to_owned())
}
