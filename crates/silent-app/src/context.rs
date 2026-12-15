use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use silent_http::{HeaderValue, Method};
use silent_httpd::Request;

use crate::config::{Config, ConfigError};
use crate::error::AppError;
use crate::hot_reload::HotConfig;
use crate::query::Query;
use crate::response::deserialize_json;
use crate::state::StateMap;

#[derive(Clone)]
pub struct RequestContext {
    pub request: Request,
    params: HashMap<String, String>,
    query: HashMap<String, String>,
    state: StateMap,
    extensions: StateMap,
    request_id: Option<Arc<str>>,
    route_template: Option<Arc<str>>,
}

impl RequestContext {
    pub fn new(
        request: Request,
        params: HashMap<String, String>,
        query: HashMap<String, String>,
        state: StateMap,
    ) -> Self {
        Self {
            request,
            params,
            query,
            state,
            extensions: StateMap::new(),
            request_id: None,
            route_template: None,
        }
    }

    pub fn method(&self) -> &Method {
        self.request.method()
    }

    pub fn path(&self) -> &[u8] {
        self.request.path()
    }

    pub fn route_template(&self) -> Option<&str> {
        self.route_template.as_deref()
    }

    pub fn set_route_template(&mut self, template: impl Into<Arc<str>>) {
        self.route_template = Some(template.into());
    }

    pub fn body(&self) -> &[u8] {
        &self.request.body
    }

    pub fn params(&self) -> &HashMap<String, String> {
        &self.params
    }

    pub fn query_map(&self) -> &HashMap<String, String> {
        &self.query
    }

    pub fn state_map(&self) -> &StateMap {
        &self.state
    }

    pub fn set_params(&mut self, params: HashMap<String, String>) {
        self.params = params;
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(String::as_str)
    }

    pub fn path_param<T>(&self, name: &str) -> Result<T, AppError>
    where
        T: FromStr,
        T::Err: std::fmt::Display,
    {
        let value = self
            .param(name)
            .ok_or_else(|| AppError::bad_request(format!("missing path parameter `{name}`")))?;
        value.parse().map_err(|error| {
            AppError::bad_request(format!("invalid path parameter `{name}`: {error}"))
        })
    }

    pub fn query_param<T>(&self, name: &str) -> Result<T, AppError>
    where
        T: FromStr,
        T::Err: std::fmt::Display,
    {
        let value = self
            .query
            .get(name)
            .ok_or_else(|| AppError::bad_request(format!("missing query parameter `{name}`")))?;
        value.parse().map_err(|error| {
            AppError::bad_request(format!("invalid query parameter `{name}`: {error}"))
        })
    }

    pub fn query_param_opt<T>(&self, name: &str) -> Result<Option<T>, AppError>
    where
        T: FromStr,
        T::Err: std::fmt::Display,
    {
        match self.query.get(name) {
            Some(value) => value.parse().map(Some).map_err(|error| {
                AppError::bad_request(format!("invalid query parameter `{name}`: {error}"))
            }),
            None => Ok(None),
        }
    }

    pub fn query<T>(&self) -> Result<T, AppError>
    where
        T: DeserializeOwned,
    {
        Query::from_map(&self.query).map(Query::into_inner)
    }

    pub fn json<T>(&self) -> Result<T, AppError>
    where
        T: DeserializeOwned,
    {
        deserialize_json(&self.request.body)
    }

    pub fn header(&self, name: &str) -> Option<&HeaderValue> {
        self.request.head.headers.get_str(name)
    }

    pub fn header_value(&self, name: &str) -> Option<HeaderValue> {
        self.header(name).cloned()
    }

    pub fn header_str(&self, name: &str) -> Option<&str> {
        self.header(name).and_then(|value| value.to_str().ok())
    }

    pub fn header_param<T>(&self, name: &str) -> Result<T, AppError>
    where
        T: FromStr,
        T::Err: std::fmt::Display,
    {
        let value = self
            .header_str(name)
            .ok_or_else(|| AppError::bad_request(format!("missing header `{name}`")))?;
        value
            .parse()
            .map_err(|error| AppError::bad_request(format!("invalid header `{name}`: {error}")))
    }

    pub fn state<T>(&self) -> Result<Arc<T>, AppError>
    where
        T: Send + Sync + 'static,
    {
        self.state.get::<T>().ok_or_else(|| {
            AppError::internal(format!(
                "state `{}` is not registered",
                std::any::type_name::<T>()
            ))
        })
    }

    pub fn state_opt<T>(&self) -> Option<Arc<T>>
    where
        T: Send + Sync + 'static,
    {
        self.state.get::<T>()
    }

    pub fn hot_config(&self) -> Option<HotConfig> {
        self.state.get::<HotConfig>().map(|hot| (*hot).clone())
    }

    pub fn config(&self) -> Option<Config> {
        if let Some(hot) = self.state.get::<HotConfig>() {
            return Some(hot.current());
        }
        self.state.get::<Config>().map(|config| (*config).clone())
    }

    pub fn config_opt<T>(&self, key: &str) -> Option<T>
    where
        T: DeserializeOwned,
    {
        self.config()?.get::<T>(key).ok().flatten()
    }

    pub fn config_require<T>(&self, key: &str) -> Result<T, ConfigError>
    where
        T: DeserializeOwned,
    {
        match self.config() {
            Some(config) => config.require(key),
            None => Err(ConfigError::invalid(key, "configuration is not registered")),
        }
    }

    pub fn insert_extension<T>(&mut self, value: T)
    where
        T: Send + Sync + 'static,
    {
        self.extensions.insert(value);
    }

    pub fn extension<T>(&self) -> Option<Arc<T>>
    where
        T: Send + Sync + 'static,
    {
        self.extensions.get::<T>()
    }

    pub fn extensions(&self) -> &StateMap {
        &self.extensions
    }

    pub fn request_id(&self) -> Option<&str> {
        self.request_id.as_deref()
    }

    pub fn set_request_id(&mut self, id: impl Into<Arc<str>>) {
        self.request_id = Some(id.into());
    }
}
