use crate::postgres::error::PgError;
use crate::postgres::message::PgValue;

pub fn quote_identifier(value: &str) -> Result<String, PgError> {
    validate_identifier(value)?;
    Ok(format!("\"{value}\""))
}

fn validate_identifier(value: &str) -> Result<(), PgError> {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return Err(PgError::Config("некорректный SQL-идентификатор")),
    }
    if !chars.all(|value| value.is_ascii_alphanumeric() || value == '_') {
        return Err(PgError::Config("некорректный SQL-идентификатор"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SqlBuilder {
    sql: String,
    params: Vec<PgValue>,
}

impl SqlBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, fragment: &str) -> &mut Self {
        if !self.sql.is_empty()
            && !self.sql.ends_with(' ')
            && !self.sql.ends_with('(')
            && !self.sql.ends_with(',')
        {
            self.sql.push(' ');
        }
        self.sql.push_str(fragment);
        self
    }

    pub fn bind(&mut self, value: PgValue) -> &mut Self {
        self.params.push(value);
        let placeholder = format!("${}", self.params.len());
        self.push(&placeholder);
        self
    }

    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub fn params(&self) -> &[PgValue] {
        &self.params
    }

    pub fn finish(self) -> (String, Vec<PgValue>) {
        (self.sql, self.params)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    name: String,
    id_column: String,
    columns: Vec<String>,
}

impl Table {
    pub fn new(name: impl Into<String>, id_column: impl Into<String>) -> Result<Self, PgError> {
        let name = name.into();
        validate_identifier(&name)?;
        let id_column = id_column.into();
        validate_identifier(&id_column)?;
        Ok(Self {
            name,
            id_column,
            columns: Vec::new(),
        })
    }

    pub fn column(mut self, name: impl Into<String>) -> Result<Self, PgError> {
        let name = name.into();
        validate_identifier(&name)?;
        if self.columns.iter().any(|column| column == &name) {
            return Err(PgError::Config("колонка объявлена дважды"));
        }
        self.columns.push(name);
        Ok(self)
    }

    pub fn columns<I, S>(mut self, names: I) -> Result<Self, PgError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for name in names {
            self = self.column(name)?;
        }
        Ok(self)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn id_column(&self) -> &str {
        &self.id_column
    }

    pub fn all_columns(&self) -> &[String] {
        &self.columns
    }

    pub fn non_id_columns(&self) -> impl Iterator<Item = &str> {
        self.columns
            .iter()
            .map(String::as_str)
            .filter(|column| *column != self.id_column)
    }

    pub fn quoted_name(&self) -> Result<String, PgError> {
        quote_identifier(&self.name)
    }

    pub fn quoted_columns(&self) -> Result<Vec<String>, PgError> {
        if !self.columns.iter().any(|column| column == &self.id_column) {
            return Err(PgError::Config(
                "колонка идентификатора отсутствует в таблице",
            ));
        }
        self.columns
            .iter()
            .map(|column| quote_identifier(column))
            .collect()
    }

    pub fn insert_sql(&self) -> Result<String, PgError> {
        let table = self.quoted_name()?;
        let columns = self.quoted_columns()?;
        let placeholders = (1..=columns.len())
            .map(|index| format!("${index}"))
            .collect::<Vec<_>>();
        Ok(format!(
            "INSERT INTO {table} ({}) VALUES ({}) RETURNING {}",
            columns.join(", "),
            placeholders.join(", "),
            columns.join(", ")
        ))
    }

    pub fn find_sql(&self) -> Result<String, PgError> {
        let table = self.quoted_name()?;
        let columns = self.quoted_columns()?;
        let id = quote_identifier(&self.id_column)?;
        Ok(format!(
            "SELECT {} FROM {table} WHERE {id} = $1",
            columns.join(", ")
        ))
    }

    pub fn update_sql(&self) -> Result<String, PgError> {
        let table = self.quoted_name()?;
        let columns = self.quoted_columns()?;
        let id = quote_identifier(&self.id_column)?;
        let mut assignments = Vec::new();
        for column in self.non_id_columns() {
            assignments.push(format!(
                "{} = ${}",
                quote_identifier(column)?,
                assignments.len() + 2
            ));
        }
        if assignments.is_empty() {
            return Err(PgError::Config(
                "таблица не содержит колонок для обновления",
            ));
        }
        Ok(format!(
            "UPDATE {table} SET {} WHERE {id} = $1 RETURNING {}",
            assignments.join(", "),
            columns.join(", ")
        ))
    }

    pub fn delete_sql(&self) -> Result<String, PgError> {
        let table = self.quoted_name()?;
        let id = quote_identifier(&self.id_column)?;
        Ok(format!("DELETE FROM {table} WHERE {id} = $1"))
    }

    pub fn list_sql(&self) -> Result<String, PgError> {
        let table = self.quoted_name()?;
        let columns = self.quoted_columns()?;
        let id = quote_identifier(&self.id_column)?;
        Ok(format!(
            "SELECT {} FROM {table} ORDER BY {id}",
            columns.join(", ")
        ))
    }

    pub fn list_page_sql(&self, with_limit: bool) -> Result<String, PgError> {
        let base = self.list_sql()?;
        if with_limit {
            Ok(format!("{base} LIMIT $1 OFFSET $2"))
        } else {
            Ok(format!("{base} OFFSET $1"))
        }
    }

    pub fn count_sql(&self) -> Result<String, PgError> {
        let table = self.quoted_name()?;
        Ok(format!("SELECT count(*) FROM {table}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Table {
        Table::new("users", "id")
            .unwrap()
            .columns(["id", "name", "active"])
            .unwrap()
    }

    #[test]
    fn insert_sql_uses_numbered_parameters() {
        assert_eq!(
            table().insert_sql().unwrap(),
            "INSERT INTO \"users\" (\"id\", \"name\", \"active\") VALUES ($1, $2, $3) RETURNING \"id\", \"name\", \"active\""
        );
    }

    #[test]
    fn update_sql_skips_identifier() {
        assert_eq!(
            table().update_sql().unwrap(),
            "UPDATE \"users\" SET \"name\" = $2, \"active\" = $3 WHERE \"id\" = $1 RETURNING \"id\", \"name\", \"active\""
        );
    }

    #[test]
    fn list_page_sql_binds_limit_and_offset() {
        assert_eq!(
            table().list_page_sql(true).unwrap(),
            "SELECT \"id\", \"name\", \"active\" FROM \"users\" ORDER BY \"id\" LIMIT $1 OFFSET $2"
        );
        assert_eq!(
            table().list_page_sql(false).unwrap(),
            "SELECT \"id\", \"name\", \"active\" FROM \"users\" ORDER BY \"id\" OFFSET $1"
        );
    }

    #[test]
    fn table_rejects_invalid_identifier() {
        assert!(Table::new("users; drop table x", "id").is_err());
    }

    #[test]
    fn table_requires_id_column() {
        let table = Table::new("users", "id").unwrap().column("name").unwrap();
        assert!(table.find_sql().is_err());
    }

    #[test]
    fn builder_numbers_parameters() {
        let mut builder = SqlBuilder::new();
        builder
            .push("SELECT * FROM t WHERE a =")
            .bind(PgValue::Int(1));
        builder.push("AND b =").bind(PgValue::Text("x".to_owned()));
        assert_eq!(builder.sql(), "SELECT * FROM t WHERE a = $1 AND b = $2");
        assert_eq!(builder.params().len(), 2);
    }
}
