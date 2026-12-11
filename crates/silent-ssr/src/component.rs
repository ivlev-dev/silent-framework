use std::collections::BTreeSet;
use std::sync::Arc;

use crate::error::RenderError;
use crate::render::{RenderContext, RenderLimits};
use crate::view::{render_unlimited, View};

pub trait Component {
    fn render(&self) -> impl View;
}

impl<C: Component + ?Sized> View for C {
    fn render(&self, out: &mut String) {
        let mut context = RenderContext::new(out, RenderLimits::unlimited());
        let _ = Component::render(self).render_with(&mut context);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        Component::render(self).render_with(context)
    }
}

pub struct For<T, F> {
    items: Vec<T>,
    render: F,
}

impl<T, F> For<T, F> {
    pub fn new<V>(items: impl IntoIterator<Item = T>, render: F) -> Self
    where
        F: Fn(&T) -> V,
    {
        Self {
            items: items.into_iter().collect(),
            render,
        }
    }
}

impl<T> For<T, ()> {
    pub fn keyed<K, F, KV, V>(
        items: impl IntoIterator<Item = T>,
        key: K,
        render: F,
    ) -> KeyedFor<T, K, F>
    where
        K: Fn(&T) -> KV,
        F: Fn(&T) -> V,
    {
        KeyedFor::new(items, key, render)
    }
}

impl<T, F, V> View for For<T, F>
where
    F: Fn(&T) -> V,
    V: View,
{
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.node(|context| {
            for item in &self.items {
                (self.render)(item).render_with(context)?;
            }
            Ok(())
        })
    }
}

pub struct KeyedFor<T, K, F> {
    items: Vec<T>,
    key: K,
    render: F,
}

impl<T, K, F> KeyedFor<T, K, F> {
    pub fn new<KV, V>(items: impl IntoIterator<Item = T>, key: K, render: F) -> Self
    where
        K: Fn(&T) -> KV,
        F: Fn(&T) -> V,
    {
        Self {
            items: items.into_iter().collect(),
            key,
            render,
        }
    }
}

impl<T, K, F, V, KV> View for KeyedFor<T, K, F>
where
    K: Fn(&T) -> KV,
    KV: Into<String>,
    F: Fn(&T) -> V,
    V: View,
{
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        context.node(|context| {
            let mut keys = BTreeSet::new();
            for item in &self.items {
                let key = (self.key)(item).into();
                let duplicate = !keys.insert(key.clone());
                if duplicate {
                    return Err(RenderError::DuplicateKey { key });
                }
                (self.render)(item).render_with(context)?;
            }
            Ok(())
        })
    }
}

pub struct If<T, E> {
    condition: bool,
    then_branch: T,
    else_branch: Option<E>,
}

impl<T: View> If<T, ()> {
    pub fn new(condition: bool, then_branch: T) -> Self {
        Self {
            condition,
            then_branch,
            else_branch: None,
        }
    }

    pub fn otherwise<E: View>(self, else_branch: E) -> If<T, E> {
        If {
            condition: self.condition,
            then_branch: self.then_branch,
            else_branch: Some(else_branch),
        }
    }
}

impl<T: View, E: View> View for If<T, E> {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        if self.condition {
            context.node(|context| self.then_branch.render_with(context))
        } else if let Some(else_branch) = &self.else_branch {
            context.node(|context| else_branch.render_with(context))
        } else {
            Ok(())
        }
    }
}

struct MatchArm<T> {
    predicate: Box<dyn Fn(&T) -> bool>,
    view: Arc<dyn View>,
}

pub struct Match<T> {
    value: T,
    arms: Vec<MatchArm<T>>,
    otherwise: Option<Arc<dyn View>>,
}

impl<T> Match<T> {
    pub fn new(value: T) -> Self {
        Self {
            value,
            arms: Vec::new(),
            otherwise: None,
        }
    }

    pub fn arm<P, V>(mut self, predicate: P, view: V) -> Self
    where
        P: Fn(&T) -> bool + 'static,
        V: View + 'static,
    {
        self.arms.push(MatchArm {
            predicate: Box::new(predicate),
            view: Arc::new(view),
        });
        self
    }

    pub fn otherwise<V: View + 'static>(mut self, view: V) -> Self {
        self.otherwise = Some(Arc::new(view));
        self
    }
}

impl<T> View for Match<T> {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        if let Some(arm) = self.arms.iter().find(|arm| (arm.predicate)(&self.value)) {
            context.node(|context| arm.view.render_with(context))
        } else if let Some(otherwise) = &self.otherwise {
            context.node(|context| otherwise.render_with(context))
        } else {
            Ok(())
        }
    }
}
