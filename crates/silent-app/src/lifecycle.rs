use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::error::AppError;

type HookResult = Result<(), AppError>;
type HookFuture = Pin<Box<dyn Future<Output = HookResult> + 'static>>;
type Hook = Arc<dyn Fn() -> HookFuture + Send + Sync + 'static>;

#[derive(Clone, Default)]
pub(crate) struct Lifecycle {
    startup: Vec<Hook>,
    shutdown: Vec<Hook>,
}

impl Lifecycle {
    pub(crate) fn on_startup<F, Fut>(&mut self, hook: F)
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HookResult> + 'static,
    {
        self.startup.push(Arc::new(move || Box::pin(hook())));
    }

    pub(crate) fn on_shutdown<F, Fut>(&mut self, hook: F)
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HookResult> + 'static,
    {
        self.shutdown.push(Arc::new(move || Box::pin(hook())));
    }

    pub(crate) fn extend(&mut self, other: Lifecycle) {
        self.startup.extend(other.startup);
        self.shutdown.extend(other.shutdown);
    }

    pub(crate) async fn startup(&self) -> HookResult {
        for hook in &self.startup {
            hook().await?;
        }
        Ok(())
    }

    pub(crate) async fn shutdown(&self) -> Result<(), LifecycleErrors> {
        let mut errors = Vec::new();
        for hook in self.shutdown.iter().rev() {
            if let Err(error) = hook().await {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(LifecycleErrors { errors })
        }
    }
}

#[derive(Debug)]
pub struct LifecycleErrors {
    errors: Vec<AppError>,
}

impl LifecycleErrors {
    pub fn len(&self) -> usize {
        self.errors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn errors(&self) -> &[AppError] {
        &self.errors
    }

    pub fn into_errors(self) -> Vec<AppError> {
        self.errors
    }
}

impl fmt::Display for LifecycleErrors {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} shutdown hook(s) failed", self.errors.len())?;
        for error in &self.errors {
            write!(formatter, ": {error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for LifecycleErrors {}
