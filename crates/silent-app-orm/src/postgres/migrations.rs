use std::collections::{HashMap, HashSet};

use ring::digest::{digest, SHA256};

use crate::postgres::client::PgClient;
use crate::postgres::error::{PgError, SqlState};
use crate::postgres::message::PgValue;
use crate::postgres::transaction::PgTransaction;

pub const MIGRATIONS_TABLE: &str = "_silent_migrations";
pub const MIGRATION_LOCK_KEY: i64 = 0x7369_6c65_6e74;

const CREATE_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS \"_silent_migrations\" (\
     version bigint PRIMARY KEY, \
     name text NOT NULL, \
     checksum text NOT NULL DEFAULT '', \
     applied_at timestamptz NOT NULL DEFAULT now())";
const ADD_CHECKSUM_SQL: &str = "ALTER TABLE \"_silent_migrations\" \
     ADD COLUMN IF NOT EXISTS checksum text NOT NULL DEFAULT ''";
const SELECT_APPLIED_SQL: &str =
    "SELECT version, name, checksum FROM \"_silent_migrations\" ORDER BY version";
const INSERT_MIGRATION_SQL: &str =
    "INSERT INTO \"_silent_migrations\" (version, name, checksum) VALUES ($1, $2, $3)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub version: i64,
    pub name: String,
    pub sql: String,
}

impl Migration {
    pub fn new(version: i64, name: impl Into<String>, sql: impl Into<String>) -> Self {
        Self {
            version,
            name: name.into(),
            sql: sql.into(),
        }
    }

    pub fn checksum(&self) -> String {
        migration_checksum(&self.sql)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: i64,
    pub name: String,
    pub checksum: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationStatus {
    pub applied: Vec<AppliedMigration>,
    pub pending: Vec<Migration>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    pub applied: Vec<i64>,
    pub skipped: Vec<i64>,
}

pub struct MigrationRunner<'a> {
    client: &'a mut PgClient,
}

impl<'a> MigrationRunner<'a> {
    pub fn new(client: &'a mut PgClient) -> Self {
        Self { client }
    }

    pub fn client(&self) -> &PgClient {
        self.client
    }

    pub async fn ensure_table(&mut self) -> Result<(), PgError> {
        match self.client.simple_query(CREATE_TABLE_SQL).await {
            Ok(_) => {}
            Err(PgError::Server(error))
                if error.code == SqlState::UNIQUE_VIOLATION
                    && error.message.contains("pg_type_typname_nsp_index") => {}
            Err(error) => return Err(error),
        }
        self.client.simple_query(ADD_CHECKSUM_SQL).await?;
        Ok(())
    }

    pub async fn applied(&mut self) -> Result<Vec<AppliedMigration>, PgError> {
        let result = self.client.query_params(SELECT_APPLIED_SQL, &[]).await?;
        let mut applied = Vec::with_capacity(result.rows.len());
        for row in &result.rows {
            let version = row
                .get_i64(0)?
                .ok_or(PgError::Conversion("версия миграции равна NULL"))?;
            let name = row.get_str(1)?.to_owned();
            let checksum = row.get_text(2)?.unwrap_or_default().to_owned();
            applied.push(AppliedMigration {
                version,
                name,
                checksum,
            });
        }
        Ok(applied)
    }

    pub async fn apply(&mut self, migrations: &[Migration]) -> Result<ApplyReport, PgError> {
        let ordered = validated(migrations)?;
        self.lock().await?;
        let result = Box::pin(self.apply_locked(&ordered)).await;
        let unlock = self.unlock().await;
        match result {
            Ok(report) => {
                unlock?;
                Ok(report)
            }
            Err(error) => {
                if unlock.is_err() {
                    self.client.set_broken(true);
                }
                Err(error)
            }
        }
    }

    async fn apply_locked(&mut self, ordered: &[Migration]) -> Result<ApplyReport, PgError> {
        self.ensure_table().await?;
        let applied = self.applied().await?;
        let stored: HashMap<i64, &AppliedMigration> =
            applied.iter().map(|item| (item.version, item)).collect();
        let mut report = ApplyReport::default();
        for migration in ordered {
            if let Some(existing) = stored.get(&migration.version) {
                let expected = migration.checksum();
                if !existing.checksum.is_empty() && existing.checksum != expected {
                    return Err(PgError::ChecksumMismatch {
                        version: migration.version,
                        expected,
                        actual: existing.checksum.clone(),
                    });
                }
                report.skipped.push(migration.version);
                continue;
            }
            Box::pin(self.apply_one(migration)).await?;
            report.applied.push(migration.version);
        }
        Ok(report)
    }

    /// Возвращает применённые из БД версии и ожидающие из переданного набора.
    pub async fn status(&mut self, migrations: &[Migration]) -> Result<MigrationStatus, PgError> {
        let ordered = validated(migrations)?;
        self.ensure_table().await?;
        let applied = self.applied().await?;
        let applied_versions: HashSet<i64> = applied.iter().map(|item| item.version).collect();
        let pending = ordered
            .into_iter()
            .filter(|migration| !applied_versions.contains(&migration.version))
            .collect();
        Ok(MigrationStatus { applied, pending })
    }

    async fn lock(&mut self) -> Result<(), PgError> {
        let sql = format!("SELECT pg_advisory_lock({MIGRATION_LOCK_KEY})");
        self.client.simple_query(&sql).await.map(|_| ())
    }

    async fn unlock(&mut self) -> Result<(), PgError> {
        let sql = format!("SELECT pg_advisory_unlock({MIGRATION_LOCK_KEY})");
        self.client.simple_query(&sql).await.map(|_| ())
    }

    async fn apply_one(&mut self, migration: &Migration) -> Result<(), PgError> {
        let mut transaction = Box::pin(self.client.begin()).await?;
        if let Err(error) = Box::pin(run_migration(&mut transaction, migration)).await {
            let _ = Box::pin(transaction.rollback()).await;
            return Err(error);
        }
        Box::pin(transaction.commit()).await
    }
}

impl std::fmt::Debug for MigrationRunner<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MigrationRunner")
    }
}

pub fn migration_checksum(sql: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = digest(&SHA256, sql.as_bytes());
    let mut value = String::with_capacity(digest.as_ref().len() * 2);
    for byte in digest.as_ref() {
        value.push(HEX[(byte >> 4) as usize] as char);
        value.push(HEX[(byte & 0x0f) as usize] as char);
    }
    value
}

async fn run_migration(
    transaction: &mut PgTransaction<'_>,
    migration: &Migration,
) -> Result<(), PgError> {
    transaction.simple_query(&migration.sql).await?;
    transaction
        .query_params(
            INSERT_MIGRATION_SQL,
            &[
                PgValue::Int(migration.version),
                PgValue::Text(migration.name.clone()),
                PgValue::Text(migration.checksum()),
            ],
        )
        .await?;
    Ok(())
}

fn validated(migrations: &[Migration]) -> Result<Vec<Migration>, PgError> {
    let mut versions = HashSet::with_capacity(migrations.len());
    for migration in migrations {
        if migration.name.trim().is_empty() {
            return Err(PgError::Config("имя миграции не может быть пустым"));
        }
        if migration.name.as_bytes().contains(&0) {
            return Err(PgError::Config("имя миграции содержит нулевой байт"));
        }
        if !versions.insert(migration.version) {
            return Err(PgError::Config("версия миграции объявлена дважды"));
        }
    }
    let mut ordered = migrations.to_vec();
    ordered.sort_by_key(|migration| migration.version);
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migration(version: i64, name: &str) -> Migration {
        Migration::new(version, name, format!("SELECT {version}"))
    }

    #[test]
    fn orders_by_version() {
        let ordered =
            validated(&[migration(3, "c"), migration(1, "a"), migration(2, "b")]).unwrap();
        let versions: Vec<i64> = ordered.iter().map(|item| item.version).collect();
        assert_eq!(versions, vec![1, 2, 3]);
    }

    #[test]
    fn rejects_duplicate_versions_and_empty_names() {
        assert!(validated(&[migration(1, "a"), migration(1, "b")]).is_err());
        assert!(validated(&[Migration::new(1, "", "SELECT 1")]).is_err());
    }

    #[test]
    fn checksum_is_sha256_hex() {
        assert_eq!(
            migration_checksum("SELECT 1"),
            "e004ebd5b5532a4b85984a62f8ad48a81aa3460c1ca07701f386135d72cdecf5"
        );
    }
}
