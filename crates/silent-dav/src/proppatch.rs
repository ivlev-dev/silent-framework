use crate::error::{DavError, Result};
use crate::limits::Limits;
use crate::name::PropertyName;
use crate::xml::{self, Event, Reader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropPatch {
    pub properties: Vec<PropertyPatch>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyPatch {
    pub name: PropertyName,
    pub operation: PatchOp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOp {
    Set { value: String },
    Remove,
}

impl PropPatch {
    pub fn parse(input: &[u8], limits: Limits) -> Result<Self> {
        parse_proppatch(input, limits)
    }
}

pub fn parse_proppatch(input: &[u8], limits: Limits) -> Result<PropPatch> {
    let (mut reader, root) = xml::parse_root(input, limits, "propertyupdate")?;
    if root.empty {
        return Err(DavError::EmptyPropertyUpdate);
    }

    let mut properties = Vec::new();
    loop {
        match reader.next()? {
            Event::End { .. } => break,
            Event::Start(tag) => {
                if !tag.name.is_dav() || tag.empty {
                    return Err(DavError::UnknownPropertyStructure);
                }
                let operation = match tag.name.local() {
                    "set" => parse_operation(&mut reader, true)?,
                    "remove" => parse_operation(&mut reader, false)?,
                    _ => return Err(DavError::UnknownPropertyStructure),
                };
                if properties.len() >= limits.max_properties {
                    return Err(DavError::TooManyProperties);
                }
                properties.push(operation);
            }
            Event::Eof => return Err(DavError::UnexpectedEnd),
        }
    }

    xml::expect_eof(&mut reader)?;

    if properties.is_empty() {
        return Err(DavError::EmptyPropertyUpdate);
    }
    Ok(PropPatch { properties })
}

fn parse_operation(reader: &mut Reader<'_>, is_set: bool) -> Result<PropertyPatch> {
    match reader.next()? {
        Event::Start(tag) if tag.name.is_dav_named("prop") && !tag.empty => {}
        Event::Start(_) | Event::End { .. } | Event::Eof => return Err(DavError::InvalidProppatch),
    }

    let mut property: Option<(PropertyName, String)> = None;
    loop {
        match reader.next()? {
            Event::End { .. } => break,
            Event::Start(tag) => {
                if property.is_some() {
                    return Err(DavError::InvalidProppatch);
                }
                let value = reader.read_raw(&tag)?;
                property = Some((tag.name, value));
            }
            Event::Eof => return Err(DavError::UnexpectedEnd),
        }
    }

    match reader.next()? {
        Event::End { .. } => {}
        Event::Start(_) | Event::Eof => return Err(DavError::InvalidProppatch),
    }

    let (name, value) = property.ok_or(DavError::InvalidProppatch)?;
    if is_set {
        Ok(PropertyPatch {
            name,
            operation: PatchOp::Set { value },
        })
    } else if value.trim().is_empty() {
        Ok(PropertyPatch {
            name,
            operation: PatchOp::Remove,
        })
    } else {
        Err(DavError::InvalidPropertyValue)
    }
}
