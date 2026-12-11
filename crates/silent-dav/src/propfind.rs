use crate::error::{DavError, Result};
use crate::limits::Limits;
use crate::name::PropertyName;
use crate::xml::{self, Event, Reader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropFind {
    pub kind: PropFindKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropFindKind {
    AllProp { include: Vec<PropertyName> },
    PropName,
    Prop { properties: Vec<PropertyName> },
}

impl Default for PropFind {
    fn default() -> Self {
        Self {
            kind: PropFindKind::AllProp {
                include: Vec::new(),
            },
        }
    }
}

impl PropFind {
    pub fn allprop() -> Self {
        Self::default()
    }

    pub fn propname() -> Self {
        Self {
            kind: PropFindKind::PropName,
        }
    }

    pub fn properties(properties: Vec<PropertyName>) -> Self {
        Self {
            kind: PropFindKind::Prop { properties },
        }
    }

    pub fn parse(input: &[u8], limits: Limits) -> Result<Self> {
        parse_propfind(input, limits)
    }
}

pub fn parse_propfind(input: &[u8], limits: Limits) -> Result<PropFind> {
    if input.len() > limits.max_body_bytes {
        return Err(DavError::BodyTooLarge);
    }
    if input.iter().all(u8::is_ascii_whitespace) {
        return Ok(PropFind::allprop());
    }
    let (mut reader, root) = xml::parse_root(input, limits, "propfind")?;
    if root.empty {
        xml::expect_eof(&mut reader)?;
        return Ok(PropFind::allprop());
    }

    let mut allprop = false;
    let mut propname = false;
    let mut include_seen = false;
    let mut prop_seen = false;
    let mut include: Vec<PropertyName> = Vec::new();
    let mut properties: Vec<PropertyName> = Vec::new();

    loop {
        match reader.next()? {
            Event::End { .. } => break,
            Event::Start(tag) => {
                if !tag.name.is_dav() {
                    return Err(DavError::UnknownPropertyStructure);
                }
                match tag.name.local() {
                    "allprop" => {
                        if allprop {
                            return Err(DavError::DuplicatePropertyRequest);
                        }
                        if !tag.empty {
                            return Err(DavError::UnexpectedElement);
                        }
                        allprop = true;
                    }
                    "propname" => {
                        if propname {
                            return Err(DavError::DuplicatePropertyRequest);
                        }
                        if !tag.empty {
                            return Err(DavError::UnexpectedElement);
                        }
                        propname = true;
                    }
                    "include" => {
                        if include_seen {
                            return Err(DavError::DuplicatePropertyRequest);
                        }
                        include_seen = true;
                        if !tag.empty {
                            parse_name_list(&mut reader, limits, &mut include)?;
                        }
                    }
                    "prop" => {
                        if prop_seen {
                            return Err(DavError::DuplicatePropertyRequest);
                        }
                        prop_seen = true;
                        if !tag.empty {
                            parse_name_list(&mut reader, limits, &mut properties)?;
                        }
                    }
                    _ => return Err(DavError::UnknownPropertyStructure),
                }
            }
            Event::Eof => return Err(DavError::UnexpectedEnd),
        }
    }

    xml::expect_eof(&mut reader)?;

    let selected = usize::from(allprop) + usize::from(propname) + usize::from(prop_seen);
    if selected != 1 {
        return Err(DavError::InvalidPropertyValue);
    }
    if include_seen && !allprop {
        return Err(DavError::InvalidPropertyValue);
    }
    if propname {
        return Ok(PropFind::propname());
    }
    if allprop {
        return Ok(PropFind {
            kind: PropFindKind::AllProp { include },
        });
    }
    if properties.is_empty() {
        return Err(DavError::InvalidPropertyValue);
    }
    Ok(PropFind {
        kind: PropFindKind::Prop { properties },
    })
}

fn parse_name_list(
    reader: &mut Reader<'_>,
    limits: Limits,
    output: &mut Vec<PropertyName>,
) -> Result<()> {
    loop {
        match reader.next()? {
            Event::End { .. } => return Ok(()),
            Event::Start(tag) => {
                if !tag.empty {
                    return Err(DavError::UnexpectedElement);
                }
                if output.len() >= limits.max_properties {
                    return Err(DavError::TooManyProperties);
                }
                output.push(tag.name);
            }
            Event::Eof => return Err(DavError::UnexpectedEnd),
        }
    }
}
