use quick_xml::events::Event as XmlEvent;
use quick_xml::name::{LocalName, ResolveResult};
use quick_xml::reader::NsReader;

use crate::error::{DavError, Result};
use crate::limits::Limits;
use crate::name::PropertyName;

pub(crate) struct StartTag {
    pub name: PropertyName,
    pub empty: bool,
    pub after: usize,
}

pub(crate) enum Event {
    Start(StartTag),
    End { start: usize },
    Eof,
}

enum Step {
    Start { name: PropertyName, empty: bool },
    End,
    Eof,
    Skip,
}

enum TextStep {
    Text(String),
    End,
    Skip,
}

pub(crate) struct Reader<'a> {
    reader: NsReader<&'a [u8]>,
    input: &'a [u8],
    buffer: Vec<u8>,
    limits: Limits,
    depth: usize,
}

impl<'a> Reader<'a> {
    pub fn new(input: &'a [u8], limits: Limits) -> Result<Self> {
        if input.len() > limits.max_body_bytes {
            return Err(DavError::BodyTooLarge);
        }
        let mut reader = NsReader::from_reader(input);
        let config = reader.config_mut();
        config.check_end_names = true;
        config.expand_empty_elements = false;
        Ok(Self {
            reader,
            input,
            buffer: Vec::new(),
            limits,
            depth: 0,
        })
    }

    pub fn next(&mut self) -> Result<Event> {
        loop {
            let before = self.reader.buffer_position() as usize;
            let step = {
                let (resolved, event) = self
                    .reader
                    .read_resolved_event_into(&mut self.buffer)
                    .map_err(|_| DavError::MalformedXml)?;
                match event {
                    XmlEvent::Start(start) => Step::Start {
                        name: resolve_element(&resolved, start.local_name())?,
                        empty: false,
                    },
                    XmlEvent::Empty(start) => Step::Start {
                        name: resolve_element(&resolved, start.local_name())?,
                        empty: true,
                    },
                    XmlEvent::End(_) => Step::End,
                    XmlEvent::Eof => Step::Eof,
                    XmlEvent::DocType(_) => return Err(DavError::DoctypeNotAllowed),
                    XmlEvent::Text(text) => {
                        if self.depth == 0
                            && !text.as_ref().bytes().all(|byte| byte.is_ascii_whitespace())
                        {
                            return Err(DavError::TrailingContent);
                        }
                        Step::Skip
                    }
                    XmlEvent::CData(_) | XmlEvent::GeneralRef(_) => {
                        if self.depth == 0 {
                            return Err(DavError::TrailingContent);
                        }
                        Step::Skip
                    }
                    XmlEvent::Comment(_) | XmlEvent::Decl(_) | XmlEvent::PI(_) => Step::Skip,
                }
            };
            match step {
                Step::Start { name, empty } => {
                    if !empty {
                        self.depth += 1;
                        if self.depth > self.limits.max_depth {
                            return Err(DavError::TooDeep);
                        }
                    }
                    let after = self.reader.buffer_position() as usize;
                    return Ok(Event::Start(StartTag { name, empty, after }));
                }
                Step::End => {
                    self.depth = self.depth.saturating_sub(1);
                    return Ok(Event::End { start: before });
                }
                Step::Eof => return Ok(Event::Eof),
                Step::Skip => continue,
            }
        }
    }

    pub fn read_raw(&mut self, tag: &StartTag) -> Result<String> {
        if tag.empty {
            return Ok(String::new());
        }
        let target = self.depth;
        loop {
            match self.next()? {
                Event::Start(_) => {}
                Event::End { start } => {
                    if self.depth.saturating_add(1) == target {
                        let raw = self
                            .input
                            .get(tag.after..start)
                            .ok_or(DavError::MalformedXml)?;
                        let text = std::str::from_utf8(raw).map_err(|_| DavError::MalformedXml)?;
                        if text.len() > self.limits.max_value_bytes {
                            return Err(DavError::ValueTooLarge);
                        }
                        return Ok(text.to_string());
                    }
                }
                Event::Eof => return Err(DavError::UnexpectedEnd),
            }
        }
    }

    pub fn read_text(&mut self, tag: &StartTag) -> Result<String> {
        if tag.empty {
            return Ok(String::new());
        }
        let mut output = String::new();
        loop {
            let step = {
                let (_resolved, event) = self
                    .reader
                    .read_resolved_event_into(&mut self.buffer)
                    .map_err(|_| DavError::MalformedXml)?;
                match event {
                    XmlEvent::Text(text) => TextStep::Text(text.xml10_content().into_owned()),
                    XmlEvent::CData(data) => TextStep::Text(data.xml10_content().into_owned()),
                    XmlEvent::GeneralRef(reference) => {
                        TextStep::Text(format!("&{};", reference.as_ref()))
                    }
                    XmlEvent::End(_) => TextStep::End,
                    XmlEvent::Start(_) | XmlEvent::Empty(_) => {
                        return Err(DavError::InvalidPropertyValue)
                    }
                    XmlEvent::Eof => return Err(DavError::UnexpectedEnd),
                    XmlEvent::DocType(_) => return Err(DavError::DoctypeNotAllowed),
                    XmlEvent::Comment(_) | XmlEvent::Decl(_) | XmlEvent::PI(_) => TextStep::Skip,
                }
            };
            match step {
                TextStep::Text(chunk) => {
                    let text = quick_xml::escape::unescape(&chunk)
                        .map_err(|_| DavError::EntityReferenceNotAllowed)?;
                    if output.len().saturating_add(text.len()) > self.limits.max_value_bytes {
                        return Err(DavError::ValueTooLarge);
                    }
                    output.push_str(&text);
                }
                TextStep::End => {
                    self.depth = self.depth.saturating_sub(1);
                    return Ok(output);
                }
                TextStep::Skip => {}
            }
        }
    }
}

fn resolve_element(resolved: &ResolveResult<'_>, local: LocalName<'_>) -> Result<PropertyName> {
    let namespace = match resolved {
        ResolveResult::Unbound => None,
        ResolveResult::Bound(namespace) if namespace.as_ref().is_empty() => None,
        ResolveResult::Bound(namespace) => Some(namespace.as_ref()),
        ResolveResult::Unknown(_) => return Err(DavError::UnknownNamespace),
    };
    PropertyName::new(namespace, local.as_ref())
}

pub(crate) fn expect_eof(reader: &mut Reader<'_>) -> Result<()> {
    match reader.next()? {
        Event::Eof => Ok(()),
        Event::Start(_) | Event::End { .. } => Err(DavError::TrailingContent),
    }
}

pub(crate) fn parse_root<'a>(
    input: &'a [u8],
    limits: Limits,
    local: &str,
) -> Result<(Reader<'a>, StartTag)> {
    let mut reader = Reader::new(input, limits)?;
    match reader.next()? {
        Event::Start(tag) => {
            if !tag.name.is_dav_named(local) {
                return Err(DavError::UnknownPropertyStructure);
            }
            Ok((reader, tag))
        }
        Event::End { .. } | Event::Eof => Err(DavError::EmptyDocument),
    }
}

pub(crate) fn escape_text(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

pub(crate) fn escape_attr(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
}
