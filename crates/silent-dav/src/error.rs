use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DavError {
    EmptyDocument,
    BodyTooLarge,
    TooDeep,
    TooManyProperties,
    TooManyConditions,
    ValueTooLarge,
    HeaderTooLarge,
    MalformedXml,
    DoctypeNotAllowed,
    EntityReferenceNotAllowed,
    UnexpectedElement,
    UnexpectedEnd,
    TrailingContent,
    UnknownNamespace,
    UnknownMethod,
    InvalidDepth,
    InvalidLocalName,
    InvalidHref,
    InvalidStatus,
    InvalidIfHeader,
    EmptyConditionList,
    MixedIfLists,
    InvalidEntityTag,
    UnknownPropertyStructure,
    EmptyPropertyRequest,
    DuplicatePropertyRequest,
    InvalidPropertyValue,
    InvalidLockScope,
    InvalidLockType,
    MissingLockScope,
    MissingLockType,
    DuplicateLockElement,
    EmptyPropertyUpdate,
    InvalidProppatch,
}

impl DavError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::EmptyDocument => "empty XML document",
            Self::BodyTooLarge => "XML body exceeds limit",
            Self::TooDeep => "XML nesting exceeds limit",
            Self::TooManyProperties => "too many properties",
            Self::TooManyConditions => "too many If conditions",
            Self::ValueTooLarge => "property value exceeds limit",
            Self::HeaderTooLarge => "If header exceeds limit",
            Self::MalformedXml => "malformed XML",
            Self::DoctypeNotAllowed => "DOCTYPE is not allowed",
            Self::EntityReferenceNotAllowed => "entity reference is not allowed",
            Self::UnexpectedElement => "unexpected XML element",
            Self::UnexpectedEnd => "unexpected end of XML document",
            Self::TrailingContent => "trailing content after root element",
            Self::UnknownNamespace => "unknown namespace prefix",
            Self::UnknownMethod => "unknown DAV method",
            Self::InvalidDepth => "invalid Depth value",
            Self::InvalidLocalName => "invalid XML local name",
            Self::InvalidHref => "invalid href",
            Self::InvalidStatus => "invalid status",
            Self::InvalidIfHeader => "invalid If header",
            Self::EmptyConditionList => "empty If condition list",
            Self::MixedIfLists => "tagged and untagged If lists are mixed",
            Self::InvalidEntityTag => "invalid entity tag",
            Self::UnknownPropertyStructure => "unknown property request structure",
            Self::EmptyPropertyRequest => "empty property request",
            Self::DuplicatePropertyRequest => "duplicate property request",
            Self::InvalidPropertyValue => "invalid property value",
            Self::InvalidLockScope => "invalid lock scope",
            Self::InvalidLockType => "invalid lock type",
            Self::MissingLockScope => "missing lock scope",
            Self::MissingLockType => "missing lock type",
            Self::DuplicateLockElement => "duplicate lock element",
            Self::EmptyPropertyUpdate => "empty property update",
            Self::InvalidProppatch => "invalid PROPPATCH structure",
        }
    }
}

impl fmt::Display for DavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for DavError {}

pub type Result<T> = std::result::Result<T, DavError>;
