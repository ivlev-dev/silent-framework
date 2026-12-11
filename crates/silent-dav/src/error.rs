use std::fmt;

use crate::multistatus::Status;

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
    InvalidPath,
    PathTooLong,
    NotFound,
    Forbidden,
    MethodNotAllowed,
    Conflict,
    PreconditionFailed,
    Locked,
    FailedDependency,
    ResourceTooLarge,
    TooManyResources,
    StorageFull,
    TooManyDeadProperties,
    TooManyLocks,
    InvalidLockToken,
    InvalidTimeout,
    Io(std::io::ErrorKind),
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
            Self::InvalidPath => "invalid DAV path",
            Self::PathTooLong => "path exceeds limit",
            Self::NotFound => "resource not found",
            Self::Forbidden => "operation forbidden",
            Self::MethodNotAllowed => "method not allowed for resource",
            Self::Conflict => "conflicting resource state",
            Self::PreconditionFailed => "precondition failed",
            Self::Locked => "resource is locked",
            Self::FailedDependency => "operation failed because a dependency failed",
            Self::ResourceTooLarge => "resource exceeds size limit",
            Self::TooManyResources => "too many resources",
            Self::StorageFull => "storage quota exceeded",
            Self::TooManyDeadProperties => "too many dead properties",
            Self::TooManyLocks => "too many active locks",
            Self::InvalidLockToken => "invalid lock token",
            Self::InvalidTimeout => "invalid lock timeout",
            Self::Io(_) => "filesystem error",
        }
    }

    pub fn status_code(&self) -> Option<u16> {
        match self {
            Self::NotFound => Some(404),
            Self::Forbidden => Some(403),
            Self::MethodNotAllowed | Self::UnknownMethod => Some(405),
            Self::Conflict => Some(409),
            Self::PreconditionFailed => Some(412),
            Self::Locked => Some(423),
            Self::FailedDependency => Some(424),
            Self::PathTooLong => Some(414),
            Self::ResourceTooLarge
            | Self::TooManyResources
            | Self::StorageFull
            | Self::TooManyDeadProperties
            | Self::TooManyLocks => Some(507),
            Self::InvalidPath | Self::InvalidLockToken | Self::InvalidTimeout => Some(400),
            Self::Io(kind) => match kind {
                std::io::ErrorKind::NotFound => Some(404),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => {
                    Some(403)
                }
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::IsADirectory => Some(405),
                std::io::ErrorKind::NotADirectory | std::io::ErrorKind::DirectoryNotEmpty => {
                    Some(409)
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub fn status(&self) -> Option<Status> {
        Status::from_code(self.status_code()?)
    }
}

impl fmt::Display for DavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for DavError {}

pub type Result<T> = std::result::Result<T, DavError>;
