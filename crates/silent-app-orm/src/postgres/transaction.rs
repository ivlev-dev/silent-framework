use crate::postgres::client::PgClient;
use crate::postgres::copy::{CopyIn, CopyInBinary, CopyOut, CopyOutBinary};
use crate::postgres::error::PgError;
use crate::postgres::message::{PgValue, QueryResult, TxStatus};
use crate::postgres::param::PgParam;
use crate::postgres::portal::PgPortalStream;
use crate::postgres::stream::PgRowStream;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum IsolationLevel {
    #[default]
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

impl IsolationLevel {
    pub fn as_sql(self) -> &'static str {
        match self {
            Self::ReadCommitted => "READ COMMITTED",
            Self::RepeatableRead => "REPEATABLE READ",
            Self::Serializable => "SERIALIZABLE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransactionOptions {
    pub isolation: Option<IsolationLevel>,
    pub read_only: bool,
    pub deferrable: bool,
}

impl TransactionOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn isolation(mut self, level: IsolationLevel) -> Self {
        self.isolation = Some(level);
        self
    }

    pub fn read_only(mut self, value: bool) -> Self {
        self.read_only = value;
        self
    }

    pub fn deferrable(mut self, value: bool) -> Self {
        self.deferrable = value;
        self
    }

    pub fn begin_sql(&self) -> String {
        let mut modes = Vec::with_capacity(3);
        if let Some(level) = self.isolation {
            modes.push(format!("ISOLATION LEVEL {}", level.as_sql()));
        }
        if self.read_only {
            modes.push("READ ONLY".to_owned());
        }
        if self.deferrable {
            modes.push("DEFERRABLE".to_owned());
        }
        if modes.is_empty() {
            "BEGIN".to_owned()
        } else {
            format!("BEGIN {}", modes.join(", "))
        }
    }
}

/// Транзакция, заимствующая соединение. При `drop` без `commit`/`rollback`
/// откат откладывается: `ROLLBACK` отправляется перед следующей командой или
/// в `PgClient::recover()`. Если отложенный откат завершается ошибкой,
/// соединение помечается повреждённым.
pub struct PgTransaction<'a> {
    client: &'a mut PgClient,
    options: TransactionOptions,
    savepoint_depth: usize,
    finished: bool,
}

impl<'a> PgTransaction<'a> {
    pub(crate) fn new(client: &'a mut PgClient, options: TransactionOptions) -> Self {
        Self {
            client,
            options,
            savepoint_depth: 0,
            finished: false,
        }
    }

    pub fn client(&mut self) -> &mut PgClient {
        self.client
    }

    pub fn options(&self) -> TransactionOptions {
        self.options
    }

    pub fn savepoint_depth(&self) -> usize {
        self.savepoint_depth
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn transaction_status(&self) -> TxStatus {
        self.client.transaction_status()
    }

    pub async fn commit(mut self) -> Result<(), PgError> {
        if self.client.transaction_status() == TxStatus::Failed {
            return Err(PgError::Transaction(
                "транзакция прервана; выполните rollback",
            ));
        }
        let result = self.client.simple_query("COMMIT").await;
        if result.is_ok() || self.client.transaction_status() == TxStatus::Idle {
            self.finished = true;
            self.client.finish_transaction();
        }
        result.map(|_| ())
    }

    pub async fn rollback(mut self) -> Result<(), PgError> {
        let result = self.client.simple_query("ROLLBACK").await;
        self.finished = true;
        if result.is_ok() || self.client.transaction_status() == TxStatus::Idle {
            self.client.finish_transaction();
        } else {
            self.client.set_broken(true);
            self.client.finish_transaction();
        }
        result.map(|_| ())
    }

    pub async fn savepoint(&mut self, name: &str) -> Result<(), PgError> {
        validate_savepoint(name)?;
        self.client
            .simple_query(&format!("SAVEPOINT \"{name}\""))
            .await?;
        self.savepoint_depth += 1;
        Ok(())
    }

    pub async fn rollback_to(&mut self, name: &str) -> Result<(), PgError> {
        validate_savepoint(name)?;
        self.client
            .simple_query(&format!("ROLLBACK TO SAVEPOINT \"{name}\""))
            .await
            .map(|_| ())
    }

    pub async fn release_savepoint(&mut self, name: &str) -> Result<(), PgError> {
        validate_savepoint(name)?;
        self.client
            .simple_query(&format!("RELEASE SAVEPOINT \"{name}\""))
            .await?;
        self.savepoint_depth = self.savepoint_depth.saturating_sub(1);
        Ok(())
    }

    pub async fn simple_query(&mut self, sql: &str) -> Result<QueryResult, PgError> {
        self.client.simple_query(sql).await
    }

    pub async fn query_params(
        &mut self,
        sql: &str,
        parameters: &[PgValue],
    ) -> Result<QueryResult, PgError> {
        self.client.query_params(sql, parameters).await
    }

    pub async fn query_binary(
        &mut self,
        sql: &str,
        parameters: &[PgValue],
    ) -> Result<QueryResult, PgError> {
        self.client.query_binary(sql, parameters).await
    }

    pub async fn query_with_result_formats(
        &mut self,
        sql: &str,
        parameters: &[PgValue],
        result_formats: &[i16],
    ) -> Result<QueryResult, PgError> {
        self.client
            .query_with_result_formats(sql, parameters, result_formats)
            .await
    }

    pub async fn query_params_binary(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
    ) -> Result<QueryResult, PgError> {
        self.client.query_params_binary(sql, parameters).await
    }

    pub async fn query_params_with_formats(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        result_formats: &[i16],
    ) -> Result<QueryResult, PgError> {
        self.client
            .query_params_with_formats(sql, parameters, result_formats)
            .await
    }

    pub async fn execute(&mut self, sql: &str, parameters: &[PgValue]) -> Result<u64, PgError> {
        self.client.execute(sql, parameters).await
    }

    pub async fn execute_binary(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
    ) -> Result<u64, PgError> {
        self.client.execute_binary(sql, parameters).await
    }

    pub async fn prepare(
        &mut self,
        name: &str,
        sql: &str,
        parameter_oids: &[u32],
    ) -> Result<(), PgError> {
        self.client.prepare(name, sql, parameter_oids).await
    }

    pub async fn query_prepared(
        &mut self,
        name: &str,
        parameters: &[PgValue],
    ) -> Result<QueryResult, PgError> {
        self.client.query_prepared(name, parameters).await
    }

    pub async fn query_stream(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
    ) -> Result<PgRowStream<'_>, PgError> {
        self.client.query_stream(sql, parameters).await
    }

    pub async fn query_stream_text(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
    ) -> Result<PgRowStream<'_>, PgError> {
        self.client.query_stream_text(sql, parameters).await
    }

    pub async fn query_stream_with_formats(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        result_formats: &[i16],
    ) -> Result<PgRowStream<'_>, PgError> {
        self.client
            .query_stream_with_formats(sql, parameters, result_formats)
            .await
    }

    pub async fn query_portal(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        batch_size: usize,
    ) -> Result<PgPortalStream<'_>, PgError> {
        self.client.query_portal(sql, parameters, batch_size).await
    }

    pub async fn query_portal_text(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        batch_size: usize,
    ) -> Result<PgPortalStream<'_>, PgError> {
        self.client
            .query_portal_text(sql, parameters, batch_size)
            .await
    }

    pub async fn query_portal_with_formats(
        &mut self,
        sql: &str,
        parameters: &[PgParam],
        batch_size: usize,
        result_formats: &[i16],
    ) -> Result<PgPortalStream<'_>, PgError> {
        self.client
            .query_portal_with_formats(sql, parameters, batch_size, result_formats)
            .await
    }

    pub async fn copy_in(&mut self, sql: &str) -> Result<CopyIn<'_>, PgError> {
        self.client.copy_in(sql).await
    }

    pub async fn copy_in_binary(&mut self, sql: &str) -> Result<CopyInBinary<'_>, PgError> {
        self.client.copy_in_binary(sql).await
    }

    pub async fn copy_out(&mut self, sql: &str) -> Result<CopyOut<'_>, PgError> {
        self.client.copy_out(sql).await
    }

    pub async fn copy_out_binary(&mut self, sql: &str) -> Result<CopyOutBinary<'_>, PgError> {
        self.client.copy_out_binary(sql).await
    }

    pub async fn listen(&mut self, channel: &str) -> Result<(), PgError> {
        self.client.listen(channel).await
    }

    pub async fn unlisten(&mut self, channel: &str) -> Result<(), PgError> {
        self.client.unlisten(channel).await
    }

    pub async fn notify(&mut self, channel: &str, payload: &str) -> Result<(), PgError> {
        self.client.notify(channel, payload).await
    }
}

impl Drop for PgTransaction<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.client.queue_transaction_rollback();
        }
    }
}

impl std::fmt::Debug for PgTransaction<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgTransaction")
            .field("options", &self.options)
            .field("savepoint_depth", &self.savepoint_depth)
            .field("finished", &self.finished)
            .field("status", &self.client.transaction_status())
            .finish()
    }
}

impl PgClient {
    pub async fn begin(&mut self) -> Result<PgTransaction<'_>, PgError> {
        self.begin_with_options(TransactionOptions::default()).await
    }

    pub async fn begin_with(
        &mut self,
        isolation: IsolationLevel,
    ) -> Result<PgTransaction<'_>, PgError> {
        self.begin_with_options(TransactionOptions::new().isolation(isolation))
            .await
    }

    pub async fn begin_with_options(
        &mut self,
        options: TransactionOptions,
    ) -> Result<PgTransaction<'_>, PgError> {
        if self.transaction_depth() > 0 {
            return Err(PgError::Transaction(
                "вложенный BEGIN без savepoint запрещён",
            ));
        }
        let sql = options.begin_sql();
        Box::pin(self.simple_query(&sql)).await?;
        self.enter_transaction();
        Ok(PgTransaction::new(self, options))
    }
}

fn validate_savepoint(name: &str) -> Result<(), PgError> {
    if name.is_empty() || name.len() > 63 {
        return Err(PgError::Config("некорректная длина имени savepoint"));
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return Err(PgError::Config("некорректное имя savepoint")),
    }
    if !chars.all(|value| value.is_ascii_alphanumeric() || value == '_' || value == '$') {
        return Err(PgError::Config("некорректное имя savepoint"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_sql_defaults_to_plain_begin() {
        assert_eq!(TransactionOptions::default().begin_sql(), "BEGIN");
    }

    #[test]
    fn begin_sql_includes_isolation_and_modes() {
        let options = TransactionOptions::new()
            .isolation(IsolationLevel::Serializable)
            .read_only(true)
            .deferrable(true);
        assert_eq!(
            options.begin_sql(),
            "BEGIN ISOLATION LEVEL SERIALIZABLE, READ ONLY, DEFERRABLE"
        );
        assert_eq!(
            TransactionOptions::new()
                .isolation(IsolationLevel::RepeatableRead)
                .begin_sql(),
            "BEGIN ISOLATION LEVEL REPEATABLE READ"
        );
        assert_eq!(
            TransactionOptions::new().read_only(true).begin_sql(),
            "BEGIN READ ONLY"
        );
    }

    #[test]
    fn savepoint_names_are_validated() {
        assert!(validate_savepoint("sp_1").is_ok());
        assert!(validate_savepoint("_internal$1").is_ok());
        assert!(validate_savepoint("").is_err());
        assert!(validate_savepoint("1sp").is_err());
        assert!(validate_savepoint("bad name").is_err());
        assert!(validate_savepoint(&"a".repeat(64)).is_err());
    }
}
