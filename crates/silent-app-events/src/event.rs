/// A cloneable payload that can be published on an [`EventBus`](crate::EventBus).
pub trait Event: Clone + Send + Sync + 'static {}
