use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::repository::Repository;
use crate::state::State;
use crate::{Entity, OrmError, Query, UnitOfWork};

/// Thread-safe in-memory repository.
///
/// Storage is a `RwLock<HashMap<..>>`; clones share the same storage, so a handle
/// can be moved into worker threads. Listing follows insertion order.
#[derive(Clone)]
pub struct MemoryRepository<E: Entity + Clone> {
    state: Arc<RwLock<State<E>>>,
}

impl<E: Entity + Clone> MemoryRepository<E> {
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(State::new())),
        }
    }

    /// Starts an optimistic transaction over a snapshot of the current state.
    pub fn begin(&self) -> UnitOfWork<E> {
        let state = self.read_state();
        UnitOfWork::new(self.clone(), state.version(), state.clone())
    }

    fn read_state(&self) -> RwLockReadGuard<'_, State<E>> {
        match self.state.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub(crate) fn write_state(&self) -> RwLockWriteGuard<'_, State<E>> {
        match self.state.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

impl<E: Entity + Clone> Default for MemoryRepository<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: Entity + Clone> Repository<E> for MemoryRepository<E> {
    async fn insert(&self, entity: E) -> Result<E, OrmError> {
        self.write_state().insert(entity)
    }

    async fn find(&self, id: &E::Id) -> Result<Option<E>, OrmError> {
        Ok(self.read_state().find(id))
    }

    async fn update(&self, entity: E) -> Result<E, OrmError> {
        self.write_state().update(entity)
    }

    async fn delete(&self, id: &E::Id) -> Result<bool, OrmError> {
        Ok(self.write_state().delete(id))
    }

    async fn list(&self) -> Result<Vec<E>, OrmError> {
        Ok(self.read_state().list())
    }

    async fn list_page(&self, query: Query) -> Result<Vec<E>, OrmError> {
        Ok(self.read_state().list_page(query))
    }

    async fn find_by<F>(&self, query: Query, predicate: F) -> Result<Vec<E>, OrmError>
    where
        F: Fn(&E) -> bool + Send + Sync,
    {
        Ok(self.read_state().find_by(query, predicate))
    }

    async fn exists(&self, id: &E::Id) -> Result<bool, OrmError> {
        Ok(self.read_state().exists(id))
    }

    async fn count(&self) -> Result<usize, OrmError> {
        Ok(self.read_state().count())
    }
}
