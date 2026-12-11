use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use serde::Serialize;

use super::bundle::{Blueprint, JsBundle};
use super::{JsError, JsLimits, StatePolicy};

type QueuedJob = Box<dyn FnOnce(&mut JsBundle) -> Result<String, JsError> + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsBundlePoolConfig {
    pub isolates: usize,
    pub max_queue: usize,
}

impl JsBundlePoolConfig {
    pub fn new(isolates: usize) -> Self {
        Self {
            isolates,
            max_queue: 0,
        }
    }

    pub fn with_max_queue(mut self, max_queue: usize) -> Self {
        self.max_queue = max_queue;
        self
    }
}

impl Default for JsBundlePoolConfig {
    fn default() -> Self {
        Self::new(1)
    }
}

struct Slot {
    bundle: Option<JsBundle>,
    poisoned: bool,
}

struct PoolInner {
    blueprint: Blueprint,
    slots: Vec<Slot>,
    queue: VecDeque<QueuedJob>,
    max_queue: usize,
    discarded: usize,
}

#[derive(Clone)]
pub struct JsBundlePool {
    inner: Rc<RefCell<PoolInner>>,
}

impl JsBundlePool {
    pub fn from_bundle(bundle: &JsBundle, config: JsBundlePoolConfig) -> Result<Self, JsError> {
        if config.isolates == 0 {
            return Err(JsError::InvalidPool {
                message: "isolate count must be positive".to_owned(),
            });
        }

        let mut template = bundle.fork();
        if template.is_module() && template.precompiled_bytecode().is_empty() {
            template.precompile()?;
        }

        let blueprint = template.blueprint().clone();
        let slots = (0..config.isolates)
            .map(|_| Slot {
                bundle: Some(blueprint.fork()),
                poisoned: false,
            })
            .collect();

        Ok(Self {
            inner: Rc::new(RefCell::new(PoolInner {
                blueprint,
                slots,
                queue: VecDeque::new(),
                max_queue: config.max_queue,
                discarded: 0,
            })),
        })
    }

    pub fn from_source(
        name: impl Into<String>,
        source: impl Into<String>,
        config: JsBundlePoolConfig,
    ) -> Result<Self, JsError> {
        let bundle = JsBundle::from_source(name, source)?;
        Self::from_bundle(&bundle, config)
    }

    pub fn from_module(
        name: impl Into<String>,
        source: impl Into<String>,
        config: JsBundlePoolConfig,
    ) -> Result<Self, JsError> {
        let bundle = JsBundle::from_module(name, source)?;
        Self::from_bundle(&bundle, config)
    }

    pub fn from_module_with_limits(
        name: impl Into<String>,
        source: impl Into<String>,
        limits: JsLimits,
        policy: StatePolicy,
        config: JsBundlePoolConfig,
    ) -> Result<Self, JsError> {
        let bundle = JsBundle::from_module_with_limits(name, source, limits)?.with_policy(policy);
        Self::from_bundle(&bundle, config)
    }

    pub fn capacity(&self) -> usize {
        self.inner.borrow().slots.len()
    }

    pub fn available(&self) -> usize {
        self.inner
            .borrow()
            .slots
            .iter()
            .filter(|slot| slot.bundle.is_some())
            .count()
    }

    pub fn leased(&self) -> usize {
        self.capacity() - self.available()
    }

    pub fn poisoned_isolates(&self) -> usize {
        self.inner
            .borrow()
            .slots
            .iter()
            .filter(|slot| slot.bundle.is_none() && slot.poisoned)
            .count()
    }

    pub fn discarded_isolates(&self) -> usize {
        self.inner.borrow().discarded
    }

    pub fn queued(&self) -> usize {
        self.inner.borrow().queue.len()
    }

    pub fn acquire(&self) -> Result<JsPoolLease, JsError> {
        let (slot, bundle) = {
            let mut inner = self.inner.borrow_mut();
            let blueprint = inner.blueprint.clone();

            let ready = inner
                .slots
                .iter()
                .position(|slot| slot.bundle.is_some() && !slot.poisoned);
            let rebuild = inner
                .slots
                .iter()
                .position(|slot| slot.bundle.is_none() && slot.poisoned);

            let index = match ready.or(rebuild) {
                Some(index) => index,
                None => {
                    return Err(JsError::PoolExhausted {
                        capacity: inner.slots.len(),
                    });
                }
            };

            if inner.slots[index].bundle.is_none() {
                inner.slots[index].bundle = Some(blueprint.fork());
                inner.slots[index].poisoned = false;
            }

            let bundle = inner.slots[index].bundle.take();
            (index, bundle)
        };

        match bundle {
            Some(bundle) => Ok(JsPoolLease {
                inner: Rc::clone(&self.inner),
                slot,
                bundle: Some(bundle),
            }),
            None => Err(JsError::InvalidPool {
                message: "pool slot lost its isolate".to_owned(),
            }),
        }
    }

    pub fn with_isolate<R>(
        &self,
        job: impl FnOnce(&mut JsBundle) -> Result<R, JsError>,
    ) -> Result<R, JsError> {
        let mut lease = self.acquire()?;
        lease.run(job)
    }

    pub fn render(&self, function: &str, props_json: &str) -> Result<String, JsError> {
        self.with_isolate(|bundle| bundle.render(function, props_json))
    }

    pub fn render_typed<T: Serialize + ?Sized>(
        &self,
        function: &str,
        props: &T,
    ) -> Result<String, JsError> {
        self.with_isolate(|bundle| bundle.render_typed(function, props))
    }

    pub fn submit<F>(&self, job: F) -> Result<(), JsError>
    where
        F: FnOnce(&mut JsBundle) -> Result<String, JsError> + 'static,
    {
        let mut inner = self.inner.borrow_mut();
        if inner.queue.len() >= inner.max_queue {
            return Err(JsError::PoolExhausted {
                capacity: inner.max_queue,
            });
        }
        inner.queue.push_back(Box::new(job));
        Ok(())
    }

    pub fn drain(&self) -> Vec<Result<String, JsError>> {
        let mut results = Vec::new();
        loop {
            let job = {
                let mut inner = self.inner.borrow_mut();
                if inner.queue.is_empty() {
                    break;
                }
                inner.queue.pop_front()
            };
            let Some(job) = job else {
                break;
            };
            let mut lease = match self.acquire() {
                Ok(lease) => lease,
                Err(_) => {
                    self.inner.borrow_mut().queue.push_front(job);
                    break;
                }
            };
            results.push(lease.run(job));
        }
        results
    }
}

impl std::fmt::Debug for JsBundlePool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JsBundlePool")
            .field("capacity", &self.capacity())
            .field("available", &self.available())
            .field("queued", &self.queued())
            .field("discarded", &self.discarded_isolates())
            .finish()
    }
}

impl std::fmt::Debug for JsPoolLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JsPoolLease")
            .field("slot", &self.slot)
            .field("has_isolate", &self.bundle.is_some())
            .finish()
    }
}

pub struct JsPoolLease {
    inner: Rc<RefCell<PoolInner>>,
    slot: usize,
    bundle: Option<JsBundle>,
}

impl JsPoolLease {
    pub fn isolate(&mut self) -> Option<&mut JsBundle> {
        self.bundle.as_mut()
    }

    pub fn render(&mut self, function: &str, props_json: &str) -> Result<String, JsError> {
        self.run(|bundle| bundle.render(function, props_json))
    }

    pub fn render_typed<T: Serialize + ?Sized>(
        &mut self,
        function: &str,
        props: &T,
    ) -> Result<String, JsError> {
        self.run(|bundle| bundle.render_typed(function, props))
    }

    pub fn run<R>(
        &mut self,
        job: impl FnOnce(&mut JsBundle) -> Result<R, JsError>,
    ) -> Result<R, JsError> {
        match self.bundle.as_mut() {
            Some(bundle) => job(bundle),
            None => Err(JsError::InvalidPool {
                message: "pool lease has no isolate".to_owned(),
            }),
        }
    }
}

impl Drop for JsPoolLease {
    fn drop(&mut self) {
        let Some(bundle) = self.bundle.take() else {
            return;
        };
        let poisoned = bundle.is_poisoned();
        let Ok(mut inner) = self.inner.try_borrow_mut() else {
            return;
        };
        match inner.slots.get_mut(self.slot) {
            Some(slot) if !poisoned => {
                slot.bundle = Some(bundle);
                slot.poisoned = false;
            }
            Some(slot) => {
                slot.bundle = None;
                slot.poisoned = true;
                inner.discarded += 1;
            }
            None => {}
        }
    }
}
