use serde::{Deserialize, Serialize};

/// Pagination window applied to repository listing and filtering.
///
/// `limit: None` means no upper bound. A limit of zero returns an empty page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    pub offset: usize,
    pub limit: Option<usize>,
}

impl Query {
    pub const fn new() -> Self {
        Self {
            offset: 0,
            limit: None,
        }
    }

    pub const fn offset(mut self, offset: usize) -> Self {
        self.offset = offset;
        self
    }

    pub const fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    pub const fn page(offset: usize, limit: usize) -> Self {
        Self {
            offset,
            limit: Some(limit),
        }
    }

    pub(crate) fn bounds(&self) -> (usize, usize) {
        (self.offset, self.limit.unwrap_or(usize::MAX))
    }
}

impl Default for Query {
    fn default() -> Self {
        Self::new()
    }
}
