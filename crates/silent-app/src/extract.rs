use std::ops::Deref;
use std::str::FromStr;

use serde::de::DeserializeOwned;

use crate::context::RequestContext;
use crate::error::AppError;
use crate::query::Query;
use crate::response::Json;
use crate::state::State;

pub trait FromRequest: Sized {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError>;
}

impl FromRequest for RequestContext {
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        Ok(ctx.clone())
    }
}

impl<T> FromRequest for Json<T>
where
    T: DeserializeOwned,
{
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        ctx.json().map(Json)
    }
}

impl<T> FromRequest for Query<T>
where
    T: DeserializeOwned,
{
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        Query::from_map(ctx.query_map())
    }
}

impl<T> FromRequest for State<T>
where
    T: Clone + Send + Sync + 'static,
{
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        ctx.state::<T>().map(|value| State((*value).clone()))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Path<T>(pub T);

impl<T> Path<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Path<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Path<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Header<T>(pub T);

impl<T> Header<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> Deref for Header<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> FromRequest for Path<T>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    fn from_request(ctx: &RequestContext) -> Result<Self, AppError> {
        let mut params = ctx.params().iter();
        let Some((name, value)) = params.next() else {
            return Err(AppError::bad_request("missing path parameters"));
        };
        if params.next().is_some() {
            return Err(AppError::bad_request(
                "Path<T> requires exactly one path parameter",
            ));
        }
        let parsed = value.parse().map_err(|error| {
            AppError::bad_request(format!("invalid path parameter `{name}`: {error}"))
        })?;
        Ok(Path(parsed))
    }
}
