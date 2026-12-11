use std::hash::Hash;

/// A record identified by a stable key.
pub trait Entity: Send + Sync + 'static {
    type Id: Clone + Eq + Hash + Send + Sync;

    fn id(&self) -> &Self::Id;
}
