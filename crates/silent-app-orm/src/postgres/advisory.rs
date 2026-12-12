use crate::postgres::client::PgClient;
use crate::postgres::error::PgError;
use crate::postgres::message::PgValue;

/// Сессионная advisory-блокировка. Автоматически снимается при `drop`
/// (best-effort: запрос откладывается и выполняется перед следующей командой)
/// либо явно через `release`.
pub struct AdvisoryLockGuard<'a> {
    client: Option<&'a mut PgClient>,
    key: i64,
}

impl<'a> AdvisoryLockGuard<'a> {
    pub(crate) fn new(client: &'a mut PgClient, key: i64) -> Self {
        Self {
            client: Some(client),
            key,
        }
    }

    pub fn key(&self) -> i64 {
        self.key
    }

    pub fn is_held(&self) -> bool {
        self.client.is_some()
    }

    /// Снимает блокировку и сообщает, была ли она снята сервером.
    pub async fn release(mut self) -> Result<bool, PgError> {
        match self.client.take() {
            Some(client) => client.pg_advisory_unlock(self.key).await,
            None => Ok(false),
        }
    }
}

impl Drop for AdvisoryLockGuard<'_> {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            client.queue_advisory_unlock(self.key);
        }
    }
}

impl std::fmt::Debug for AdvisoryLockGuard<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdvisoryLockGuard")
            .field("key", &self.key)
            .field("held", &self.client.is_some())
            .finish()
    }
}

impl PgClient {
    /// Захватывает сессионную advisory-блокировку. Повторный захват в той же
    /// сессии увеличивает внутренний счётчик сервера.
    pub async fn pg_advisory_lock(&mut self, key: i64) -> Result<AdvisoryLockGuard<'_>, PgError> {
        self.query_params("SELECT pg_advisory_lock($1)", &[PgValue::Int(key)])
            .await?;
        Ok(AdvisoryLockGuard::new(self, key))
    }

    /// Пытается захватить сессионную advisory-блокировку без ожидания.
    pub async fn pg_try_advisory_lock(
        &mut self,
        key: i64,
    ) -> Result<Option<AdvisoryLockGuard<'_>>, PgError> {
        let result = self
            .query_params("SELECT pg_try_advisory_lock($1)", &[PgValue::Int(key)])
            .await?;
        let acquired = result
            .first()
            .ok_or(PgError::Conversion(
                "нет строки результата advisory-блокировки",
            ))?
            .get_bool(0)?
            .ok_or(PgError::Conversion("NULL в результате advisory-блокировки"))?;
        if acquired {
            Ok(Some(AdvisoryLockGuard::new(self, key)))
        } else {
            Ok(None)
        }
    }

    /// Снимает сессионную advisory-блокировку. `true`, если блокировка была.
    pub async fn pg_advisory_unlock(&mut self, key: i64) -> Result<bool, PgError> {
        let result = self
            .query_params("SELECT pg_advisory_unlock($1)", &[PgValue::Int(key)])
            .await?;
        result
            .first()
            .ok_or(PgError::Conversion(
                "нет строки результата advisory-блокировки",
            ))?
            .get_bool(0)?
            .ok_or(PgError::Conversion("NULL в результате advisory-блокировки"))
    }

    /// Захватывает advisory-блокировку на время текущей транзакции.
    pub async fn pg_advisory_xact_lock(&mut self, key: i64) -> Result<(), PgError> {
        self.query_params("SELECT pg_advisory_xact_lock($1)", &[PgValue::Int(key)])
            .await
            .map(|_| ())
    }

    /// Снимает все сессионные advisory-блокировки текущего соединения.
    pub async fn pg_advisory_unlock_all(&mut self) -> Result<(), PgError> {
        self.pending_advisory_unlocks.clear();
        self.query_params("SELECT pg_advisory_unlock_all()", &[])
            .await
            .map(|_| ())
    }

    pub(crate) fn queue_advisory_unlock(&mut self, key: i64) {
        self.pending_advisory_unlocks.push_back(key);
    }

    pub fn has_pending_advisory_unlocks(&self) -> bool {
        !self.pending_advisory_unlocks.is_empty()
    }
}
