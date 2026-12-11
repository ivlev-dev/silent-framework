use std::future::Future;

use crate::{Entity, OrmError, Query};

/// Async CRUD access to entities of type `E`.
///
/// All futures are `Send` and complete without an external runtime. Implementors
/// may add I/O later; callers should treat every operation as fallible.
pub trait Repository<E: Entity + Clone>: Send + Sync {
    /// Stores a new entity. Returns [`OrmError::Conflict`] if the identifier is taken.
    fn insert(&self, entity: E) -> impl Future<Output = Result<E, OrmError>> + Send;

    fn find(&self, id: &E::Id) -> impl Future<Output = Result<Option<E>, OrmError>> + Send;

    /// Replaces an existing entity. Returns [`OrmError::NotFound`] if it is absent.
    fn update(&self, entity: E) -> impl Future<Output = Result<E, OrmError>> + Send;

    /// Removes an entity and reports whether it existed.
    fn delete(&self, id: &E::Id) -> impl Future<Output = Result<bool, OrmError>> + Send;

    fn list(&self) -> impl Future<Output = Result<Vec<E>, OrmError>> + Send;

    fn list_page(&self, query: Query) -> impl Future<Output = Result<Vec<E>, OrmError>> + Send;

    /// Lists entities matching a synchronous predicate, then applies pagination.
    ///
    /// The predicate must not call back into the repository.
    fn find_by<F>(
        &self,
        query: Query,
        predicate: F,
    ) -> impl Future<Output = Result<Vec<E>, OrmError>> + Send
    where
        F: Fn(&E) -> bool + Send + Sync;

    fn exists(&self, id: &E::Id) -> impl Future<Output = Result<bool, OrmError>> + Send;

    fn count(&self) -> impl Future<Output = Result<usize, OrmError>> + Send;
}
