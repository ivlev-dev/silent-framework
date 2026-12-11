use crate::state::State;
use crate::{Entity, MemoryRepository, OrmError, Query};

/// Snapshot transaction for [`MemoryRepository`](crate::MemoryRepository).
///
/// Reads and writes are buffered locally. [`UnitOfWork::commit`] publishes the
/// snapshot only if the repository has not changed since the transaction began;
/// otherwise it returns [`OrmError::Conflict`]. Dropping the transaction
/// discards its changes.
pub struct UnitOfWork<E: Entity + Clone> {
    repo: MemoryRepository<E>,
    base_version: u64,
    state: State<E>,
}

impl<E: Entity + Clone> UnitOfWork<E> {
    pub(crate) fn new(repo: MemoryRepository<E>, base_version: u64, state: State<E>) -> Self {
        Self {
            repo,
            base_version,
            state,
        }
    }

    pub async fn insert(&mut self, entity: E) -> Result<E, OrmError> {
        self.state.insert(entity)
    }

    pub async fn find(&self, id: &E::Id) -> Result<Option<E>, OrmError> {
        Ok(self.state.find(id))
    }

    pub async fn update(&mut self, entity: E) -> Result<E, OrmError> {
        self.state.update(entity)
    }

    pub async fn delete(&mut self, id: &E::Id) -> Result<bool, OrmError> {
        Ok(self.state.delete(id))
    }

    pub async fn list(&self) -> Result<Vec<E>, OrmError> {
        Ok(self.state.list())
    }

    pub async fn list_page(&self, query: Query) -> Result<Vec<E>, OrmError> {
        Ok(self.state.list_page(query))
    }

    pub async fn find_by<F>(&self, query: Query, predicate: F) -> Result<Vec<E>, OrmError>
    where
        F: Fn(&E) -> bool + Send + Sync,
    {
        Ok(self.state.find_by(query, predicate))
    }

    pub async fn exists(&self, id: &E::Id) -> Result<bool, OrmError> {
        Ok(self.state.exists(id))
    }

    pub async fn count(&self) -> Result<usize, OrmError> {
        Ok(self.state.count())
    }

    /// Publishes all buffered changes atomically.
    pub async fn commit(self) -> Result<(), OrmError> {
        let mut current = self.repo.write_state();
        if current.version() != self.base_version {
            return Err(OrmError::Conflict);
        }
        let version = current.version() + 1;
        let mut next = self.state;
        next.set_version(version);
        *current = next;
        Ok(())
    }

    /// Discards all buffered changes and consumes the transaction.
    pub async fn rollback(self) {}
}
