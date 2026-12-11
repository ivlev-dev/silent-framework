use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::thread;

use silent_app_orm::{Entity, MemoryRepository, OrmError, Query, Repository};

#[derive(Debug, Clone, PartialEq, Eq)]
struct User {
    id: u64,
    name: String,
    active: bool,
}

impl User {
    fn new(id: u64, name: &str, active: bool) -> Self {
        Self {
            id,
            name: name.to_owned(),
            active,
        }
    }
}

impl Entity for User {
    type Id = u64;

    fn id(&self) -> &Self::Id {
        &self.id
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => thread::yield_now(),
        }
    }
}

#[test]
fn insert_and_find() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        let user = User::new(1, "alice", true);

        assert_eq!(repository.insert(user.clone()).await, Ok(user.clone()));
        assert_eq!(repository.find(&1).await, Ok(Some(user)));
        assert_eq!(repository.find(&2).await, Ok(None));
        assert_eq!(repository.exists(&1).await, Ok(true));
        assert_eq!(repository.exists(&2).await, Ok(false));
        assert_eq!(repository.count().await, Ok(1));
    });
}

#[test]
fn duplicate_insert_conflicts() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        assert!(repository.insert(User::new(1, "alice", true)).await.is_ok());
        assert_eq!(
            repository.insert(User::new(1, "other", false)).await,
            Err(OrmError::Conflict)
        );
        assert_eq!(repository.count().await, Ok(1));
        assert_eq!(
            repository.find(&1).await,
            Ok(Some(User::new(1, "alice", true)))
        );
    });
}

#[test]
fn update_and_delete() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        assert_eq!(
            repository.update(User::new(1, "ghost", true)).await,
            Err(OrmError::NotFound)
        );

        assert!(repository.insert(User::new(1, "alice", true)).await.is_ok());
        let updated = User::new(1, "alice", false);
        assert_eq!(
            repository.update(updated.clone()).await,
            Ok(updated.clone())
        );
        assert_eq!(repository.find(&1).await, Ok(Some(updated)));

        assert_eq!(repository.delete(&1).await, Ok(true));
        assert_eq!(repository.delete(&1).await, Ok(false));
        assert_eq!(repository.count().await, Ok(0));
        assert_eq!(repository.find(&1).await, Ok(None));
    });
}

#[test]
fn list_preserves_insertion_order() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        for id in [3, 1, 2] {
            assert!(repository.insert(User::new(id, "user", true)).await.is_ok());
        }
        assert!(repository
            .update(User::new(1, "updated", false))
            .await
            .is_ok());

        let ids: Vec<u64> = match repository.list().await {
            Ok(users) => users.into_iter().map(|user| user.id).collect(),
            Err(error) => {
                assert_eq!(error, OrmError::NotFound);
                Vec::new()
            }
        };
        assert_eq!(ids, vec![3, 1, 2]);

        assert_eq!(repository.delete(&3).await, Ok(true));
        let ids: Vec<u64> = match repository.list().await {
            Ok(users) => users.into_iter().map(|user| user.id).collect(),
            Err(error) => {
                assert_eq!(error, OrmError::NotFound);
                Vec::new()
            }
        };
        assert_eq!(ids, vec![1, 2]);
    });
}

#[test]
fn pagination_and_predicate_filter() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        for id in 0..10 {
            assert!(repository
                .insert(User::new(id, "user", id % 2 == 0))
                .await
                .is_ok());
        }

        let page_ids = |users: Vec<User>| users.into_iter().map(|user| user.id).collect::<Vec<_>>();

        let page = repository
            .list_page(Query::page(2, 3))
            .await
            .unwrap_or_default();
        assert_eq!(page_ids(page), vec![2, 3, 4]);

        let even = repository
            .find_by(Query::new(), |user| user.id % 2 == 0)
            .await
            .unwrap_or_default();
        assert_eq!(page_ids(even), vec![0, 2, 4, 6, 8]);

        let windowed = repository
            .find_by(Query::new().offset(1).limit(2), |user| !user.active)
            .await
            .unwrap_or_default();
        assert_eq!(page_ids(windowed), vec![3, 5]);

        let empty = repository
            .find_by(Query::new().limit(0), |_| true)
            .await
            .unwrap_or_default();
        assert!(empty.is_empty());

        let beyond = repository
            .list_page(Query::new().offset(100))
            .await
            .unwrap_or_default();
        assert!(beyond.is_empty());
    });
}

#[test]
fn concurrent_inserts_are_visible() {
    let repository = Arc::new(MemoryRepository::<User>::new());
    let mut handles = Vec::new();

    for worker in 0..8u64 {
        let repository = Arc::clone(&repository);
        handles.push(thread::spawn(move || {
            for offset in 0..100u64 {
                let id = worker * 100 + offset;
                let user = User::new(id, "worker", true);
                assert_eq!(block_on(repository.insert(user.clone())), Ok(user));
            }
        }));
    }

    for handle in handles {
        assert!(handle.join().is_ok());
    }

    assert_eq!(block_on(repository.count()), Ok(800));
    for id in 0..800 {
        assert_eq!(block_on(repository.exists(&id)), Ok(true));
    }
}

#[test]
fn unit_of_work_commits_snapshot() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        let mut transaction = repository.begin();
        assert!(transaction
            .insert(User::new(1, "alice", true))
            .await
            .is_ok());
        assert_eq!(transaction.count().await, Ok(1));
        assert_eq!(repository.count().await, Ok(0));

        assert_eq!(transaction.commit().await, Ok(()));
        assert_eq!(
            repository.find(&1).await,
            Ok(Some(User::new(1, "alice", true)))
        );
    });
}

#[test]
fn unit_of_work_rollback_discards_changes() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        assert!(repository.insert(User::new(1, "alice", true)).await.is_ok());

        let mut transaction = repository.begin();
        assert!(transaction.insert(User::new(2, "bob", true)).await.is_ok());
        assert!(transaction.delete(&1).await.is_ok());
        transaction.rollback().await;
        assert_eq!(repository.count().await, Ok(1));
        assert_eq!(repository.find(&2).await, Ok(None));

        let mut dropped = repository.begin();
        assert!(dropped.insert(User::new(3, "carol", true)).await.is_ok());
        drop(dropped);
        assert_eq!(repository.count().await, Ok(1));
    });
}

#[test]
fn unit_of_work_detects_conflicts() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        let mut transaction = repository.begin();
        assert!(transaction.insert(User::new(2, "bob", true)).await.is_ok());

        assert!(repository
            .insert(User::new(10, "external", true))
            .await
            .is_ok());

        assert_eq!(transaction.commit().await, Err(OrmError::Conflict));
        assert_eq!(repository.find(&2).await, Ok(None));
        assert_eq!(
            repository.find(&10).await,
            Ok(Some(User::new(10, "external", true)))
        );
    });
}

#[test]
fn unit_of_work_reads_own_writes() {
    block_on(async {
        let repository = MemoryRepository::<User>::new();
        let mut transaction = repository.begin();
        assert!(transaction
            .insert(User::new(1, "alice", true))
            .await
            .is_ok());
        assert!(transaction
            .update(User::new(1, "alice", false))
            .await
            .is_ok());

        assert_eq!(
            transaction.find(&1).await,
            Ok(Some(User::new(1, "alice", false)))
        );

        let active = transaction
            .find_by(Query::new(), |user| user.active)
            .await
            .unwrap_or_default();
        assert!(active.is_empty());
    });
}
