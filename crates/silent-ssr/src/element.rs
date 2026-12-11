use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::RenderError;
use crate::render::RenderContext;
use crate::view::{render_unlimited, Raw, TrustedHtml, View};

const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrValue {
    Text(String),
    Boolean(bool),
}

impl AttrValue {
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    pub fn boolean(value: bool) -> Self {
        Self::Boolean(value)
    }
}

impl From<bool> for AttrValue {
    fn from(value: bool) -> Self {
        Self::Boolean(value)
    }
}

impl From<&str> for AttrValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for AttrValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&String> for AttrValue {
    fn from(value: &String) -> Self {
        Self::Text(value.clone())
    }
}

macro_rules! impl_attr_from_display {
    ($($type:ty),* $(,)?) => {
        $(
            impl From<$type> for AttrValue {
                fn from(value: $type) -> Self {
                    Self::Text(value.to_string())
                }
            }
        )*
    };
}

impl_attr_from_display!(char, u8, u16, u32, u64, usize, i8, i16, i32, i64, isize, f32, f64);

pub trait IntoClass {
    fn into_classes(self) -> Vec<String>;
}

impl IntoClass for &str {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        push_class(&mut classes, self);
        classes
    }
}

impl IntoClass for String {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        push_class(&mut classes, &self);
        classes
    }
}

impl IntoClass for &String {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        push_class(&mut classes, self);
        classes
    }
}

impl<S: Into<String>, const N: usize> IntoClass for [S; N] {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        for value in self {
            push_class(&mut classes, &value.into());
        }
        classes
    }
}

impl<S: Into<String>> IntoClass for Vec<S> {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        for value in self {
            push_class(&mut classes, &value.into());
        }
        classes
    }
}

impl<S: Clone + Into<String>> IntoClass for &[S] {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        for value in self {
            push_class(&mut classes, &value.clone().into());
        }
        classes
    }
}

impl<S: Into<String>> IntoClass for (S, bool) {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        if self.1 {
            push_class(&mut classes, &self.0.into());
        }
        classes
    }
}

impl<S: Into<String> + Ord> IntoClass for BTreeMap<S, bool> {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        for (class, enabled) in self {
            if enabled {
                push_class(&mut classes, &class.into());
            }
        }
        classes
    }
}

impl<S: Clone + Into<String> + Ord> IntoClass for &BTreeMap<S, bool> {
    fn into_classes(self) -> Vec<String> {
        let mut classes = Vec::new();
        for (class, enabled) in self {
            if *enabled {
                push_class(&mut classes, &class.clone().into());
            }
        }
        classes
    }
}

impl<T: IntoClass> IntoClass for Option<T> {
    fn into_classes(self) -> Vec<String> {
        match self {
            Some(value) => value.into_classes(),
            None => Vec::new(),
        }
    }
}

pub trait IntoStyle {
    fn into_style(self) -> String;
}

impl IntoStyle for &str {
    fn into_style(self) -> String {
        normalize_style(self)
    }
}

impl IntoStyle for String {
    fn into_style(self) -> String {
        normalize_style(&self)
    }
}

impl IntoStyle for &String {
    fn into_style(self) -> String {
        normalize_style(self)
    }
}

impl<K: Into<String>, V: Into<String>, const N: usize> IntoStyle for [(K, V); N] {
    fn into_style(self) -> String {
        let mut declarations = Vec::with_capacity(N);
        for (name, value) in self {
            push_declaration(&mut declarations, &name.into(), &value.into());
        }
        declarations.join(";")
    }
}

impl<K: Into<String>, V: Into<String>> IntoStyle for Vec<(K, V)> {
    fn into_style(self) -> String {
        let mut declarations = Vec::with_capacity(self.len());
        for (name, value) in self {
            push_declaration(&mut declarations, &name.into(), &value.into());
        }
        declarations.join(";")
    }
}

impl<K: Into<String>, V: Into<String>> IntoStyle for (K, V) {
    fn into_style(self) -> String {
        let mut declarations = Vec::with_capacity(1);
        push_declaration(&mut declarations, &self.0.into(), &self.1.into());
        declarations.join(";")
    }
}

impl<K: Into<String> + Ord, V: Into<String>> IntoStyle for BTreeMap<K, V> {
    fn into_style(self) -> String {
        let mut declarations = Vec::with_capacity(self.len());
        for (name, value) in self {
            push_declaration(&mut declarations, &name.into(), &value.into());
        }
        declarations.join(";")
    }
}

impl<T: IntoStyle> IntoStyle for Option<T> {
    fn into_style(self) -> String {
        match self {
            Some(value) => value.into_style(),
            None => String::new(),
        }
    }
}

fn push_class(classes: &mut Vec<String>, value: &str) {
    for class in value.split_whitespace() {
        if !classes.iter().any(|existing| existing == class) {
            classes.push(class.to_owned());
        }
    }
}

fn normalize_style(value: &str) -> String {
    value.trim().trim_end_matches(';').trim_end().to_owned()
}

fn push_declaration(declarations: &mut Vec<String>, name: &str, value: &str) {
    let name = name.trim();
    let value = value.trim();
    if name.is_empty() || value.is_empty() {
        return;
    }
    let mut declaration = String::with_capacity(name.len() + value.len() + 1);
    declaration.push_str(name);
    declaration.push(':');
    declaration.push_str(value);
    declarations.push(declaration);
}

#[derive(Clone)]
struct Attribute {
    name: String,
    value: AttrValue,
}

#[derive(Clone)]
enum Child {
    Text(String),
    View(Arc<dyn View>),
}

#[derive(Clone)]
pub struct Element {
    tag: String,
    attrs: Vec<Attribute>,
    children: Vec<Child>,
}

impl Element {
    pub fn new(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            attrs: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn tag(&self) -> &str {
        &self.tag
    }

    pub fn attr(mut self, name: impl Into<String>, value: impl Into<AttrValue>) -> Self {
        self.set_attr(name.into(), value.into());
        self
    }

    pub fn bool_attr(self, name: impl Into<String>, enabled: bool) -> Self {
        self.attr(name, enabled)
    }

    pub fn class(self, classes: impl IntoClass) -> Self {
        let classes = classes.into_classes();
        if classes.is_empty() {
            return self;
        }
        self.append_class(&classes.join(" "))
    }

    pub fn class_if(self, class: impl Into<String>, enabled: bool) -> Self {
        if enabled {
            self.class(class.into())
        } else {
            self
        }
    }

    pub fn style(self, style: impl IntoStyle) -> Self {
        let style = style.into_style();
        if style.is_empty() {
            return self;
        }
        self.append_style(&style)
    }

    pub fn style_if(
        self,
        name: impl Into<String>,
        value: impl Into<String>,
        enabled: bool,
    ) -> Self {
        if enabled {
            self.style((name, value))
        } else {
            self
        }
    }

    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.children.push(Child::Text(text.into()));
        self
    }

    pub fn raw(mut self, html: impl Into<String>) -> Self {
        self.children.push(Child::View(Arc::new(Raw::new(html))));
        self
    }

    pub fn trusted(mut self, html: TrustedHtml) -> Self {
        self.children.push(Child::View(Arc::new(Raw::from(html))));
        self
    }

    pub fn child(mut self, child: impl View + 'static) -> Self {
        self.children.push(Child::View(Arc::new(child)));
        self
    }

    pub fn children<I>(mut self, children: I) -> Self
    where
        I: IntoIterator,
        I::Item: View + 'static,
    {
        for child in children {
            self.children.push(Child::View(Arc::new(child)));
        }
        self
    }

    pub fn push_child(&mut self, child: impl View + 'static) {
        self.children.push(Child::View(Arc::new(child)));
    }

    fn set_attr(&mut self, name: String, value: AttrValue) {
        if let Some(attribute) = self
            .attrs
            .iter_mut()
            .find(|attribute| attribute.name.eq_ignore_ascii_case(&name))
        {
            attribute.name = name;
            attribute.value = value;
        } else {
            self.attrs.push(Attribute { name, value });
        }
    }

    fn append_class(mut self, class: &str) -> Self {
        if let Some(attribute) = self
            .attrs
            .iter_mut()
            .find(|attribute| attribute.name.eq_ignore_ascii_case("class"))
        {
            match &mut attribute.value {
                AttrValue::Text(value) => {
                    if !value.is_empty() {
                        value.push(' ');
                    }
                    value.push_str(class);
                }
                AttrValue::Boolean(_) => attribute.value = AttrValue::Text(class.to_owned()),
            }
        } else {
            self.attrs.push(Attribute {
                name: "class".to_owned(),
                value: AttrValue::Text(class.to_owned()),
            });
        }
        self
    }

    fn append_style(mut self, style: &str) -> Self {
        if let Some(attribute) = self
            .attrs
            .iter_mut()
            .find(|attribute| attribute.name.eq_ignore_ascii_case("style"))
        {
            match &mut attribute.value {
                AttrValue::Text(value) => {
                    if !value.is_empty() {
                        value.push(';');
                    }
                    value.push_str(style);
                }
                AttrValue::Boolean(_) => attribute.value = AttrValue::Text(style.to_owned()),
            }
        } else {
            self.attrs.push(Attribute {
                name: "style".to_owned(),
                value: AttrValue::Text(style.to_owned()),
            });
        }
        self
    }

    fn render_children(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        for child in &self.children {
            match child {
                Child::Text(text) => {
                    context.leaf()?;
                    if context.in_raw_text() {
                        context.write_str(text)?;
                    } else {
                        context.write_escaped(text)?;
                    }
                }
                Child::View(view) => view.render_with(context)?,
            }
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), RenderError> {
        if !valid_tag_name(&self.tag) {
            return Err(RenderError::InvalidTagName {
                tag: self.tag.clone(),
            });
        }
        for attribute in &self.attrs {
            if !valid_attribute_name(&attribute.name) {
                return Err(RenderError::InvalidAttributeName {
                    name: attribute.name.clone(),
                });
            }
        }
        Ok(())
    }
}

impl View for Element {
    fn render(&self, out: &mut String) {
        render_unlimited(self, out);
    }

    fn render_with(&self, context: &mut RenderContext<'_>) -> Result<(), RenderError> {
        self.validate()?;
        let tag = self.tag.as_str();
        let void = context.in_html() && is_void_tag(tag);
        context.node(|context| {
            context.write_str("<")?;
            context.write_str(tag)?;
            for attribute in &self.attrs {
                write_attribute(context, attribute)?;
            }
            context.write_str(">")?;
            if void {
                return Ok(());
            }
            let previous_html = context.in_html();
            let previous_raw_text = context.in_raw_text();
            let child_html = if is_foreign_root(tag) {
                false
            } else if tag.eq_ignore_ascii_case("foreignObject") {
                true
            } else {
                previous_html
            };
            context.set_html(child_html);
            context.set_raw_text(is_raw_text_tag(tag));
            let result = self.render_children(context);
            context.set_html(previous_html);
            context.set_raw_text(previous_raw_text);
            result?;
            context.write_str("</")?;
            context.write_str(tag)?;
            context.write_str(">")
        })
    }
}

fn write_attribute(
    context: &mut RenderContext<'_>,
    attribute: &Attribute,
) -> Result<(), RenderError> {
    match &attribute.value {
        AttrValue::Boolean(false) => Ok(()),
        AttrValue::Boolean(true) => {
            context.write_str(" ")?;
            context.write_str(&attribute.name)
        }
        AttrValue::Text(value) => {
            context.write_str(" ")?;
            context.write_str(&attribute.name)?;
            context.write_str("=\"")?;
            context.write_escaped(value)?;
            context.write_str("\"")
        }
    }
}

fn is_void_tag(tag: &str) -> bool {
    VOID_TAGS
        .iter()
        .any(|candidate| tag.eq_ignore_ascii_case(candidate))
}

fn is_raw_text_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("script") || tag.eq_ignore_ascii_case("style")
}

fn is_foreign_root(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("svg") || tag.eq_ignore_ascii_case("math")
}

fn valid_tag_name(tag: &str) -> bool {
    !tag.is_empty()
        && tag.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | ':' | '.')
        })
}

fn valid_attribute_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            !character.is_whitespace()
                && !character.is_control()
                && !matches!(character, '<' | '>' | '"' | '\'' | '/' | '=' | '`' | '&')
        })
}
