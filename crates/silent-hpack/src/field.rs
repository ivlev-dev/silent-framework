use crate::dynamic_table::ENTRY_OVERHEAD;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Indexing {
    #[default]
    Auto,
    Incremental,
    WithoutIndexing,
    NeverIndexed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderField {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    pub indexing: Indexing,
}

impl HeaderField {
    pub fn new(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            indexing: Indexing::Auto,
        }
    }

    pub fn with_indexing(
        name: impl Into<Vec<u8>>,
        value: impl Into<Vec<u8>>,
        indexing: Indexing,
    ) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            indexing,
        }
    }

    pub fn sensitive(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self::with_indexing(name, value, Indexing::NeverIndexed)
    }

    pub fn size(&self) -> usize {
        self.name
            .len()
            .saturating_add(self.value.len())
            .saturating_add(ENTRY_OVERHEAD)
    }
}

impl From<(&str, &str)> for HeaderField {
    fn from((name, value): (&str, &str)) -> Self {
        Self::new(name.as_bytes().to_vec(), value.as_bytes().to_vec())
    }
}

pub type HeaderList = Vec<HeaderField>;
