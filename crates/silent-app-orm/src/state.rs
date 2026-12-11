use std::collections::HashMap;

use crate::{Entity, OrmError, Query};

#[derive(Clone)]
pub(crate) struct State<E: Entity> {
    items: HashMap<E::Id, E>,
    order: Vec<E::Id>,
    version: u64,
}

impl<E: Entity + Clone> State<E> {
    pub(crate) fn new() -> Self {
        Self {
            items: HashMap::new(),
            order: Vec::new(),
            version: 0,
        }
    }

    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn set_version(&mut self, version: u64) {
        self.version = version;
    }

    pub(crate) fn insert(&mut self, entity: E) -> Result<E, OrmError> {
        let id = entity.id().clone();
        if self.items.contains_key(&id) {
            return Err(OrmError::Conflict);
        }
        self.order.push(id.clone());
        self.items.insert(id, entity.clone());
        self.version += 1;
        Ok(entity)
    }

    pub(crate) fn find(&self, id: &E::Id) -> Option<E> {
        self.items.get(id).cloned()
    }

    pub(crate) fn update(&mut self, entity: E) -> Result<E, OrmError> {
        let id = entity.id().clone();
        match self.items.get_mut(&id) {
            Some(slot) => {
                *slot = entity.clone();
                self.version += 1;
                Ok(entity)
            }
            None => Err(OrmError::NotFound),
        }
    }

    pub(crate) fn delete(&mut self, id: &E::Id) -> bool {
        if self.items.remove(id).is_none() {
            return false;
        }
        self.order.retain(|existing| existing != id);
        self.version += 1;
        true
    }

    pub(crate) fn list(&self) -> Vec<E> {
        self.order
            .iter()
            .filter_map(|id| self.items.get(id).cloned())
            .collect()
    }

    pub(crate) fn list_page(&self, query: Query) -> Vec<E> {
        let (offset, limit) = query.bounds();
        self.order
            .iter()
            .filter_map(|id| self.items.get(id))
            .skip(offset)
            .take(limit)
            .cloned()
            .collect()
    }

    pub(crate) fn find_by<F>(&self, query: Query, predicate: F) -> Vec<E>
    where
        F: Fn(&E) -> bool,
    {
        let (offset, limit) = query.bounds();
        self.order
            .iter()
            .filter_map(|id| self.items.get(id))
            .filter(|entity| predicate(entity))
            .skip(offset)
            .take(limit)
            .cloned()
            .collect()
    }

    pub(crate) fn exists(&self, id: &E::Id) -> bool {
        self.items.contains_key(id)
    }

    pub(crate) fn count(&self) -> usize {
        self.items.len()
    }
}
