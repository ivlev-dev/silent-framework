use std::collections::HashSet;

use crate::postgres::client::PgClient;
use crate::postgres::error::PgError;
use crate::postgres::message::PgValue;

pub const MIGRATIONS_TABLE: &str = "_silent_migrations";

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: i64,
    pub name: String,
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
        self.client
            .simple_query(
                "CREATE TABLE IF NOT EXISTS \"_silent_migrations\" (\
                 version bigint PRIMARY KEY, \
                 name text NOT NULL, \
                 applied_at timestamptz NOT NULL DEFAULT now())",
            )
            .await
            .map(|_| ())
    }

    pub async fn applied(&mut self) -> Result<Vec<AppliedMigration>, PgError> {
        let result = self
            .client
            .query_params(
                "SELECT version, name FROM \"_silent_migrations\" ORDER BY version",
                &[],
            )
            .await?;
        let mut applied = Vec::with_capacity(result.rows.len());
        for row in &result.rows {
            let version = row
                .get_i64(0)?
                .ok_or(PgError::Conversion("версия миграции равна NULL"))?;
            let name = row.get_str(1)?.to_owned();
            applied.push(AppliedMigration { version, name });
        }
        Ok(applied)
    }

    pub async fn apply(&mut self, migrations: &[Migration]) -> Result<ApplyReport, PgError> {
        let ordered = validated(migrations)?;
        self.ensure_table().await?;
        let applied = self.applied().await?;
        let applied_versions: HashSet<i64> = applied.iter().map(|item| item.version).collect();
        let mut report = ApplyReport::default();
        for migration in ordered {
            if applied_versions.contains(&migration.version) {
                report.skipped.push(migration.version);
                continue;
            }
            self.apply_one(&migration).await?;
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

    async fn apply_one(&mut self, migration: &Migration) -> Result<(), PgError> {
        self.client.simple_query("BEGIN").await?;
        if let Err(error) = self.run_migration(migration).await {
            let _ = self.client.simple_query("ROLLBACK").await;
            return Err(error);
        }
        if let Err(error) = self.client.simple_query("COMMIT").await {
            let _ = self.client.simple_query("ROLLBACK").await;
            return Err(error);
        }
        Ok(())
    }

    async fn run_migration(&mut self, migration: &Migration) -> Result<(), PgError> {
        self.client.simple_query(&migration.sql).await?;
        self.client
            .query_params(
                "INSERT INTO \"_silent_migrations\" (version, name) VALUES ($1, $2)",
                &[
                    PgValue::Int(migration.version),
                    PgValue::Text(migration.name.clone()),
                ],
            )
            .await?;
        Ok(())
    }
}

impl std::fmt::Debug for MigrationRunner<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MigrationRunner")
    }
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
}
