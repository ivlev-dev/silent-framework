use std::marker::PhantomData;

use crate::postgres::client::PgClient;
use crate::postgres::error::PgError;
use crate::postgres::message::{PgRow, PgValue, QueryResult};
use crate::postgres::sql::Table;
use crate::{Entity, Query};

pub trait PgEntity: Entity + Sized {
    const TABLE: &'static str;
    const ID_COLUMN: &'static str;
    const COLUMNS: &'static [&'static str];

    fn encode(&self) -> Result<Vec<PgValue>, PgError>;

    fn decode(row: &PgRow) -> Result<Self, PgError>;

    fn encode_id(id: &Self::Id) -> Result<PgValue, PgError>;
}

pub struct PgRepository<'a, E: PgEntity> {
    client: &'a mut PgClient,
    table: Table,
    marker: PhantomData<fn() -> E>,
}

impl<'a, E: PgEntity> PgRepository<'a, E> {
    pub fn new(client: &'a mut PgClient) -> Result<Self, PgError> {
        let table = Table::new(E::TABLE, E::ID_COLUMN)?.columns(E::COLUMNS.iter().copied())?;
        Ok(Self {
            client,
            table,
            marker: PhantomData,
        })
    }

    pub fn table(&self) -> &Table {
        &self.table
    }

    pub fn client(&self) -> &PgClient {
        self.client
    }

    pub async fn insert(&mut self, entity: E) -> Result<E, PgError> {
        let values = entity.encode()?;
        self.check_values(&values)?;
        let sql = self.table.insert_sql()?;
        let result = self.client.query_params(&sql, &values).await?;
        Self::decode_one(&result)
    }

    pub async fn find(&mut self, id: &E::Id) -> Result<Option<E>, PgError> {
        let sql = self.table.find_sql()?;
        let parameters = [E::encode_id(id)?];
        let result = self.client.query_params(&sql, &parameters).await?;
        match result.rows.first() {
            Some(row) => Ok(Some(E::decode(row)?)),
            None => Ok(None),
        }
    }

    pub async fn update(&mut self, entity: E) -> Result<Option<E>, PgError> {
        let values = entity.encode()?;
        self.check_values(&values)?;
        let mut parameters = Vec::with_capacity(values.len());
        parameters.push(E::encode_id(entity.id())?);
        for (column, value) in self.table.all_columns().iter().zip(values.iter()) {
            if column != self.table.id_column() {
                parameters.push(value.clone());
            }
        }
        let sql = self.table.update_sql()?;
        let result = self.client.query_params(&sql, &parameters).await?;
        match result.rows.first() {
            Some(row) => Ok(Some(E::decode(row)?)),
            None => Ok(None),
        }
    }

    pub async fn delete(&mut self, id: &E::Id) -> Result<bool, PgError> {
        let sql = self.table.delete_sql()?;
        let parameters = [E::encode_id(id)?];
        let result = self.client.query_params(&sql, &parameters).await?;
        Ok(result.affected > 0)
    }

    pub async fn list(&mut self) -> Result<Vec<E>, PgError> {
        let sql = self.table.list_sql()?;
        let result = self.client.query_params(&sql, &[]).await?;
        Self::decode_all(&result)
    }

    pub async fn list_page(&mut self, query: Query) -> Result<Vec<E>, PgError> {
        let sql = self.table.list_page_sql(query.limit.is_some())?;
        let offset = i64::try_from(query.offset)
            .map_err(|_| PgError::Conversion("offset не помещается в i64"))?;
        let parameters = match query.limit {
            Some(limit) => {
                let limit = i64::try_from(limit)
                    .map_err(|_| PgError::Conversion("limit не помещается в i64"))?;
                vec![PgValue::Int(limit), PgValue::Int(offset)]
            }
            None => vec![PgValue::Int(offset)],
        };
        let result = self.client.query_params(&sql, &parameters).await?;
        Self::decode_all(&result)
    }

    pub async fn count(&mut self) -> Result<usize, PgError> {
        let sql = self.table.count_sql()?;
        let result = self.client.query_params(&sql, &[]).await?;
        let row = result
            .rows
            .first()
            .ok_or(PgError::Conversion("count не вернул строку"))?;
        let value = row
            .get_i64(0)?
            .ok_or(PgError::Conversion("count вернул NULL"))?;
        usize::try_from(value).map_err(|_| PgError::Conversion("count вне диапазона usize"))
    }

    fn check_values(&self, values: &[PgValue]) -> Result<(), PgError> {
        if values.len() != self.table.all_columns().len() {
            return Err(PgError::Conversion(
                "количество значений не совпадает с числом колонок",
            ));
        }
        Ok(())
    }

    fn decode_one(result: &QueryResult) -> Result<E, PgError> {
        let row = result
            .rows
            .first()
            .ok_or(PgError::Conversion("запрос не вернул строку"))?;
        E::decode(row)
    }

    fn decode_all(result: &QueryResult) -> Result<Vec<E>, PgError> {
        result.rows.iter().map(E::decode).collect()
    }
}

impl<E: PgEntity> std::fmt::Debug for PgRepository<'_, E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PgRepository")
            .field("table", &self.table)
            .finish()
    }
}
