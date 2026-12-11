//! Compile-time dependency injection.
//!
//! The [`Injectable`] trait is implemented by `#[injectable]` and `#[controller]`
//! macros, so dependency graphs are validated by the compiler and resolved
//! during application assembly instead of on the request path.
//!
//! Providers registered with [`App::provide`](crate::App::provide) live in the
//! application state map and are shared by cloned `App` values, including
//! worker copies. Request-scoped values such as [`State`](crate::State) and
//! [`RequestContext`](crate::RequestContext) must not be stored in singleton
//! providers: a singleton outlives a request and would keep request data alive.

use std::any::type_name;
use std::fmt;
use std::sync::Arc;

use crate::app::App;
use crate::state::StateMap;

pub trait Injectable: Sized {
    fn inject(ctx: &AppContext) -> Result<Self, DiError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiError {
    Missing(&'static str),
    Duplicate(&'static str),
    Cycle(&'static str),
    Invalid(String),
}

impl DiError {
    pub fn missing<T: ?Sized>() -> Self {
        Self::Missing(type_name::<T>())
    }

    pub fn duplicate<T: ?Sized>() -> Self {
        Self::Duplicate(type_name::<T>())
    }

    pub fn cycle<T: ?Sized>() -> Self {
        Self::Cycle(type_name::<T>())
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn type_name(&self) -> Option<&'static str> {
        match self {
            Self::Missing(name) | Self::Duplicate(name) | Self::Cycle(name) => Some(name),
            Self::Invalid(_) => None,
        }
    }
}

impl fmt::Display for DiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => write!(formatter, "dependency `{name}` is not provided"),
            Self::Duplicate(name) => write!(formatter, "dependency `{name}` is already provided"),
            Self::Cycle(name) => write!(formatter, "dependency cycle detected at `{name}`"),
            Self::Invalid(message) => write!(formatter, "invalid dependency: {message}"),
        }
    }
}

impl std::error::Error for DiError {}

#[derive(Clone, Default)]
pub struct AppContext {
    state: StateMap,
    app: Option<App>,
}

impl AppContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_app(app: App) -> Self {
        Self {
            state: app.state_map().clone(),
            app: Some(app),
        }
    }

    pub fn app(&self) -> Option<&App> {
        self.app.as_ref()
    }

    pub fn state_map(&self) -> &StateMap {
        &self.state
    }

    pub fn provide<T>(&mut self, value: T) -> Result<&mut Self, DiError>
    where
        T: Send + Sync + 'static,
    {
        if self.state.contains::<T>() {
            return Err(DiError::duplicate::<T>());
        }
        self.state.insert(value);
        Ok(self)
    }

    pub fn provide_arc<T>(&mut self, value: Arc<T>) -> Result<&mut Self, DiError>
    where
        T: Send + Sync + 'static,
    {
        if self.state.contains::<T>() {
            return Err(DiError::duplicate::<T>());
        }
        self.state.insert_arc(value);
        Ok(self)
    }

    pub fn has<T>(&self) -> bool
    where
        T: Send + Sync + 'static,
    {
        self.state.contains::<T>()
    }

    pub fn resolve<T>(&self) -> Result<T, DiError>
    where
        T: Clone + Send + Sync + 'static,
    {
        self.state
            .get::<T>()
            .map(|value| (*value).clone())
            .ok_or_else(DiError::missing::<T>)
    }

    pub fn resolve_arc<T>(&self) -> Result<Arc<T>, DiError>
    where
        T: Send + Sync + 'static,
    {
        self.state.get::<T>().ok_or_else(DiError::missing::<T>)
    }

    pub fn resolve_optional<T>(&self) -> Option<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        self.state.get::<T>().map(|value| (*value).clone())
    }

    pub fn resolve_optional_arc<T>(&self) -> Option<Arc<T>>
    where
        T: Send + Sync + 'static,
    {
        self.state.get::<T>()
    }
}

impl Injectable for AppContext {
    fn inject(ctx: &AppContext) -> Result<Self, DiError> {
        Ok(ctx.clone())
    }
}

impl Injectable for App {
    fn inject(ctx: &AppContext) -> Result<Self, DiError> {
        ctx.app().cloned().ok_or_else(DiError::missing::<App>)
    }
}

impl<T> Injectable for Arc<T>
where
    T: Send + Sync + 'static,
{
    fn inject(ctx: &AppContext) -> Result<Self, DiError> {
        ctx.resolve_arc::<T>()
    }
}

impl<T> Injectable for Option<T>
where
    T: Clone + Send + Sync + 'static,
{
    fn inject(ctx: &AppContext) -> Result<Self, DiError> {
        Ok(ctx.resolve_optional::<T>())
    }
}
