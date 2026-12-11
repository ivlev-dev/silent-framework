use crate::imports::{ImportKind, ImportManager};
use crate::index::Index;
use crate::paths::{module_path_without_extension, module_token, relative_specifier};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use swc_core::base::config::{Options, SourceMapsConfig};
use swc_core::base::Compiler;
use swc_core::common::comments::SingleThreadedComments;
use swc_core::common::errors::Handler;
use swc_core::common::{FileName, SourceMap, Spanned, SyntaxContext, DUMMY_SP};
use swc_core::ecma::ast::{
    ArrowExpr, ArrowFunctionBody, AssignExpr, AssignOp, AssignTarget, BindingIdent, BlockStmt,
    CallExpr, Callee, ClassDecl, ClassExpr, ClassMember, ClassMethod, Constructor, Decl, EsVersion,
    Expr, ExprOrSpread, Function, Ident, ImportDecl, ImportNamedSpecifier, ImportSpecifier,
    JSXElement, JSXFragment, KeyValueProp, Lit, MemberExpr, MemberProp, MethodKind, Module,
    ModuleDecl, ModuleExportName, ModuleItem, NewExpr, ObjectLit, OptChainBase, OptChainExpr,
    Param, ParamOrTsParamProp, Pass, Pat, Program, Prop, PropName, PropOrSpread, ReturnStmt,
    SimpleAssignTarget, StaticBlock, Stmt, Str, TsEntityName, TsImportType, TsParamPropParam,
    TsPropertySignature, TsType, TsTypeElement, TsTypeParamInstantiation, TsTypeQueryExpr,
    TsUnionOrIntersectionType, VarDecl, VarDeclKind, VarDeclarator,
};
use swc_core::ecma::parser::Syntax;
use swc_core::ecma::transforms::proposal::DecoratorVersion;
use swc_core::ecma::visit::{Visit, VisitMut, VisitMutWith, VisitWith};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DiMode {
    Allow,
    Warn,
    // Прямой вызов addon без явной политики сохраняет прежнее поведение:
    // неразрешённые DI-зависимости считаются ошибкой компиляции.
    #[default]
    Error,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MvvmMode {
    Allow,
    Warn,
    #[default]
    Error,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SilentOptions {
    #[serde(default)]
    pub swc: serde_json::Value,
    #[serde(default)]
    pub require_preloader: bool,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub hmr: bool,
    #[serde(default)]
    pub ssr: bool,
    #[serde(default = "default_true")]
    pub hydrate: bool,
    #[serde(default)]
    pub aliases: Vec<crate::alias::AliasRule>,
    #[serde(default)]
    pub di: DiMode,
    #[serde(default)]
    pub mvvm: MvvmMode,
}

impl Default for SilentOptions {
    fn default() -> Self {
        Self {
            swc: serde_json::Value::Null,
            require_preloader: false,
            runtime: None,
            hmr: false,
            ssr: false,
            hydrate: true,
            aliases: Vec::new(),
            di: DiMode::Error,
            mvvm: MvvmMode::Error,
        }
    }
}

#[derive(Debug, Serialize)]
struct TransformResult {
    code: String,
    map: Option<String>,
    diagnostics: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalKind {
    Value,
    Type,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FunctionContext {
    pub is_async: bool,
    pub is_generator: bool,
}

pub(crate) struct SilentPass {
    pub(crate) filename: PathBuf,
    pub(crate) source_map: std::sync::Arc<SourceMap>,
    pub(crate) index: Index,
    pub(crate) runtime: String,
    pub(crate) require_preloader: bool,
    pub(crate) module_id: String,
    pub(crate) imports: ImportManager,
    pub(crate) locals: HashMap<String, LocalKind>,
    pub(crate) errors: Rc<RefCell<Vec<String>>>,
    pub(crate) warnings: Vec<String>,
    pub(crate) used_helpers: HashSet<String>,
    pub(crate) metadata: Vec<ModuleItem>,
    pub(crate) view_stack: Vec<bool>,
    pub(crate) type_param_scopes: Vec<HashSet<String>>,
    pub(crate) fn_context: Vec<FunctionContext>,
    pub(crate) hmr: bool,
    pub(crate) ssr: bool,
    pub(crate) hydrate: bool,
    pub(crate) hmr_deps: Vec<String>,
    pub(crate) aliases: Vec<crate::alias::AliasRule>,
    pub(crate) hoisted_templates: Vec<(Ident, Expr)>,
    pub(crate) hoisted_template_names: HashMap<String, Ident>,
    pub(crate) template_counter: usize,
    pub(crate) svg_context: bool,
    pub(crate) di: DiMode,
    pub(crate) mvvm: MvvmMode,
    pub(crate) used_names: HashSet<String>,
}

impl SilentPass {
    fn new(
        filename: &Path,
        source_map: std::sync::Arc<SourceMap>,
        index: Index,
        options: &SilentOptions,
        imports: ImportManager,
        errors: Rc<RefCell<Vec<String>>>,
    ) -> Self {
        Self {
            filename: filename.to_path_buf(),
            source_map,
            index,
            runtime: options
                .runtime
                .clone()
                .unwrap_or_else(|| "@ivlev-dev/silent-core".to_string()),
            require_preloader: options.require_preloader,
            module_id: filename.to_string_lossy().replace('\\', "/"),
            imports,
            locals: HashMap::new(),
            errors,
            warnings: Vec::new(),
            used_helpers: HashSet::new(),
            metadata: Vec::new(),
            view_stack: Vec::new(),
            type_param_scopes: Vec::new(),
            fn_context: Vec::new(),
            hmr: options.hmr,
            ssr: options.ssr,
            hydrate: options.hydrate,
            hmr_deps: Vec::new(),
            aliases: options.aliases.clone(),
            hoisted_templates: Vec::new(),
            hoisted_template_names: HashMap::new(),
            template_counter: 0,
            svg_context: false,
            di: options.di,
            mvvm: options.mvvm,
            used_names: HashSet::new(),
        }
    }

    fn error(&self, message: impl Into<String>) {
        self.errors.borrow_mut().push(format!(
            "{}: {}",
            self.filename.to_string_lossy(),
            message.into()
        ));
    }

    /// DI-диагностика подчиняется политике `di`: `allow` её подавляет,
    /// `warn` отдаёт в diagnostics, `error` делает ошибкой компиляции.
    pub(crate) fn di_error(&mut self, message: impl Into<String>) {
        let message = format!("{}: {}", self.filename.to_string_lossy(), message.into());
        match self.di {
            DiMode::Allow => {}
            DiMode::Warn => self.warnings.push(message),
            DiMode::Error => self.errors.borrow_mut().push(message),
        }
    }

    pub(crate) fn warning(&mut self, message: impl Into<String>) {
        self.warnings.push(format!(
            "{}: {}",
            self.filename.to_string_lossy(),
            message.into()
        ));
    }

    /// MVVM-диагностика подчиняется политике `mvvm`: `allow` её подавляет,
    /// `warn` отдаёт в diagnostics, `error` делает ошибкой компиляции.
    pub(crate) fn mvvm_error(&mut self, message: impl Into<String>) {
        let message = format!(
            "MVVM: {}: {}",
            self.filename.to_string_lossy(),
            message.into()
        );
        match self.mvvm {
            MvvmMode::Allow => {}
            MvvmMode::Warn => self.warnings.push(message),
            MvvmMode::Error => self.errors.borrow_mut().push(message),
        }
    }

    pub(crate) fn is_reactivity_primitive(&self, name: &str) -> bool {
        if self.locals.contains_key(name) {
            return false;
        }
        match self.imports.get(name) {
            Some(record) => {
                is_silent_reactive_source(&record.source)
                    && is_reactivity_primitive_name(&record.imported)
            }
            None => false,
        }
    }

    /// Верхний уровень модуля исполняется в async-контексте (top-level await),
    /// поэтому отсутствие функции в стеке трактуем как async.
    pub(crate) fn in_async_context(&self) -> bool {
        self.fn_context
            .last()
            .map(|context| context.is_async)
            .unwrap_or(true)
    }

    pub(crate) fn in_generator_context(&self) -> bool {
        self.fn_context
            .last()
            .map(|context| context.is_generator)
            .unwrap_or(false)
    }

    pub(crate) fn fresh_ident(&mut self, prefix: &str) -> Ident {
        let mut index = 0usize;
        loop {
            let candidate = format!("{prefix}{index}");
            index += 1;
            if self.is_name_taken(&candidate) {
                continue;
            }
            self.used_names.insert(candidate.clone());
            self.imports.reserve(&candidate);
            return Ident::new(candidate.into(), DUMMY_SP, SyntaxContext::empty());
        }
    }

    fn is_name_taken(&self, name: &str) -> bool {
        self.imports.is_taken(name)
            || self.locals.contains_key(name)
            || self.used_names.contains(name)
    }

    pub(crate) fn helper(&mut self, name: &str) -> Ident {
        self.used_helpers.insert(name.to_string());
        Ident::new(format!("_${name}").into(), DUMMY_SP, SyntaxContext::empty())
    }

    pub(crate) fn hoisted_template(&mut self, html: &str, init: Expr) -> Ident {
        if let Some(existing) = self.hoisted_template_names.get(html) {
            return existing.clone();
        }
        let name = loop {
            let candidate = format!("_tmpl${}", self.template_counter);
            self.template_counter += 1;
            if self.is_name_taken(&candidate) {
                continue;
            }
            break Ident::new(candidate.into(), DUMMY_SP, SyntaxContext::empty());
        };
        self.used_names.insert(name.sym.to_string());
        self.imports.reserve(name.sym.as_ref());
        self.hoisted_template_names
            .insert(html.to_string(), name.clone());
        self.hoisted_templates.push((name.clone(), init));
        name
    }

    fn current_module(&self) -> String {
        module_path_without_extension(&self.filename)
    }

    fn collect_locals(&mut self, module: &Module) {
        for item in &module.body {
            match item {
                ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(export)) => {
                    self.collect_decl(&export.decl);
                }
                ModuleItem::Stmt(Stmt::Decl(decl)) => {
                    self.collect_decl(decl);
                }
                ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(default)) => {
                    if let swc_core::ecma::ast::DefaultDecl::Class(class) = &default.decl {
                        if let Some(ident) = &class.ident {
                            self.locals.insert(ident.sym.to_string(), LocalKind::Value);
                            self.imports.reserve(ident.sym.as_ref());
                        }
                    }
                    if let swc_core::ecma::ast::DefaultDecl::Fn(func) = &default.decl {
                        if let Some(ident) = &func.ident {
                            self.locals.insert(ident.sym.to_string(), LocalKind::Value);
                            self.imports.reserve(ident.sym.as_ref());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_decl(&mut self, decl: &Decl) {
        match decl {
            Decl::Class(class) => {
                self.locals
                    .insert(class.ident.sym.to_string(), LocalKind::Value);
                self.imports.reserve(class.ident.sym.as_ref());
            }
            Decl::Fn(func) => {
                self.locals
                    .insert(func.ident.sym.to_string(), LocalKind::Value);
                self.imports.reserve(func.ident.sym.as_ref());
            }
            Decl::Var(var) => {
                for declarator in &var.decls {
                    if let Pat::Ident(ident) = &declarator.name {
                        self.locals
                            .insert(ident.id.sym.to_string(), LocalKind::Value);
                        self.imports.reserve(ident.id.sym.as_ref());
                    }
                }
            }
            Decl::TsEnum(enum_decl) => {
                self.locals
                    .insert(enum_decl.id.sym.to_string(), LocalKind::Value);
                self.imports.reserve(enum_decl.id.sym.as_ref());
            }
            Decl::TsInterface(interface) => {
                self.locals
                    .insert(interface.id.sym.to_string(), LocalKind::Type);
                self.imports.reserve(interface.id.sym.as_ref());
            }
            Decl::TsTypeAlias(alias) => {
                self.locals
                    .insert(alias.id.sym.to_string(), LocalKind::Type);
                self.imports.reserve(alias.id.sym.as_ref());
            }
            _ => {}
        }
    }

    fn resolve_entity_value(&mut self, entity: &TsEntityName) -> Option<Expr> {
        match entity {
            TsEntityName::Ident(ident) => {
                let name = ident.sym.to_string();
                if self.locals.get(&name) == Some(&LocalKind::Value) {
                    return Some(Expr::Ident(Ident::new(
                        name.into(),
                        DUMMY_SP,
                        SyntaxContext::empty(),
                    )));
                }
                if let Some(import) = self.imports.get(&name).cloned() {
                    if import.kind == ImportKind::Namespace {
                        self.di_error(format!(
                            "namespace import {name} нельзя использовать как тип внедрения"
                        ));
                        return None;
                    }
                    return self.resolve_imported_type(
                        &import.source,
                        &import.imported,
                        import.type_only,
                    );
                }
                if self.locals.get(&name) == Some(&LocalKind::Type) {
                    return self.resolve_interface_value(&name);
                }
                None
            }
            TsEntityName::TsQualifiedName(qualified) => {
                let TsEntityName::Ident(left) = &qualified.left else {
                    self.di_error("сложное квалифицированное имя типа не поддерживается");
                    return None;
                };
                let left_name = left.sym.to_string();
                let export = qualified.right.sym.to_string();
                if let Some(import) = self.imports.get(&left_name).cloned() {
                    let local =
                        self.imports
                            .add_value_import(&self.filename, &import.source, &export);
                    return Some(Expr::Ident(local));
                }
                self.di_error(format!("не удалось разрешить {left_name}.{export}"));
                None
            }
        }
    }

    fn resolve_imported_type(
        &mut self,
        source: &str,
        imported: &str,
        type_only: bool,
    ) -> Option<Expr> {
        if let Some(module) = crate::paths::resolve_module(&self.filename, source, &self.aliases) {
            if module != self.current_module() && self.hmr {
                self.record_hmr_dep(&module);
            }
            let token = format!("{module}#{imported}");
            if let Some(list) = self.index.implementations(&token).cloned() {
                return self.resolve_implementation_list(&token, list);
            }
            let has_value = self.index.has_value_export(&module, imported);
            let no_index = self.index.interfaces.is_empty() && self.index.values.is_empty();
            if has_value || !type_only || no_index {
                let local = self
                    .imports
                    .add_value_import(&self.filename, source, imported);
                return Some(Expr::Ident(local));
            }
            self.di_error(format!(
                "для типа {token} не найдено реализации и value-экспорта"
            ));
            return None;
        }
        let local = self
            .imports
            .add_value_import(&self.filename, source, imported);
        Some(Expr::Ident(local))
    }

    fn resolve_implementation_list(
        &mut self,
        token: &str,
        implementations: Vec<String>,
    ) -> Option<Expr> {
        if implementations.is_empty() {
            self.di_error(format!("для интерфейса {token} не найдено реализации"));
            return None;
        }
        if implementations.len() > 1 {
            self.di_error(format!(
                "для интерфейса {token} найдено несколько реализаций: {}; укажите явный bind",
                implementations.join(", ")
            ));
            return None;
        }
        let implementation = implementations.first()?.clone();
        let Some((module, class_name)) = split_token(&implementation) else {
            self.di_error(format!(
                "некорректный токен реализации {implementation}: ожидается путь#Класс"
            ));
            return None;
        };
        if module == self.current_module() {
            return Some(Expr::Ident(Ident::new(
                class_name.into(),
                DUMMY_SP,
                SyntaxContext::empty(),
            )));
        }
        let relative = relative_specifier(&self.filename, &module);
        if self.hmr {
            self.record_hmr_dep(&module);
        }
        let local = self
            .imports
            .add_value_import(&self.filename, &relative, &class_name);
        Some(Expr::Ident(local))
    }

    fn record_hmr_dep(&mut self, module: &str) {
        let relative = relative_specifier(&self.filename, module);
        if !self
            .hmr_deps
            .iter()
            .any(|dependency| dependency == &relative)
        {
            self.hmr_deps.push(relative);
        }
    }

    fn resolve_interface_value(&mut self, name: &str) -> Option<Expr> {
        let token = module_token(&self.filename, name);
        let implementations = self.index.implementations(&token).cloned();
        match implementations {
            Some(list) => self.resolve_implementation_list(&token, list),
            None => {
                let module = self.current_module();
                if self.index.has_value_export(&module, name) {
                    return Some(Expr::Ident(Ident::new(
                        name.into(),
                        DUMMY_SP,
                        SyntaxContext::empty(),
                    )));
                }
                self.di_error(format!("для интерфейса {token} не найдено реализации"));
                None
            }
        }
    }

    fn resolve_type_value(&mut self, ty: &TsType) -> Option<Expr> {
        match ty {
            TsType::TsTypeRef(reference) => {
                if reference.type_params.is_some() {
                    return None;
                }
                self.resolve_entity_value(&reference.type_name)
            }
            TsType::TsTypeQuery(query) => match &query.expr_name {
                TsTypeQueryExpr::TsEntityName(entity) => self.resolve_entity_value(entity),
                TsTypeQueryExpr::Import(import) => self.resolve_import_type(import),
            },
            TsType::TsParenthesizedType(paren) => self.resolve_type_value(&paren.type_ann),
            TsType::TsKeywordType(_) => None,
            TsType::TsTypeLit(_) => None,
            _ => None,
        }
    }

    fn resolve_import_type(&mut self, import: &TsImportType) -> Option<Expr> {
        let source = import.arg.value.to_string_lossy().into_owned();
        // Для относительного импорта исходный спекулятор уже корректен и сохраняет
        // расширение пользователя; алиасы и пакеты приводим к относительному пути.
        let specifier = if source.starts_with('.') {
            source.clone()
        } else {
            match crate::paths::resolve_module(&self.filename, &source, &self.aliases) {
                Some(module) => relative_specifier(&self.filename, &module),
                None => source.clone(),
            }
        };
        let export = import
            .qualifier
            .as_ref()
            .map(entity_name_string)
            .unwrap_or_else(|| "default".to_string());
        let local = self
            .imports
            .add_value_import(&self.filename, &specifier, &export);
        Some(Expr::Ident(local))
    }

    fn transform_class(&mut self, class_name: &str, class: &mut swc_core::ecma::ast::Class) {
        // Generic-класс нельзя корректно разрешить контейнером, поэтому DI-фабрику
        // не генерируем и диагностику не выдаём.
        if class.is_abstract || class.type_params.is_some() {
            return;
        }
        let Some(constructor) = class.body.iter().find_map(|member| match member {
            ClassMember::Constructor(constructor) => Some(constructor),
            _ => None,
        }) else {
            return;
        };
        if matches!(
            constructor.accessibility,
            Some(swc_core::ecma::ast::Accessibility::Private)
        ) {
            return;
        }
        let dependencies = self.constructor_dependencies(class_name, constructor);
        let Some(dependencies) = dependencies else {
            return;
        };
        if dependencies.is_empty() {
            return;
        }
        if class.body.iter().any(has_di_create) {
            return;
        }
        let method = build_di_create(dependencies);
        class.body.push(ClassMember::Method(method));
    }

    fn constructor_dependencies(
        &mut self,
        class_name: &str,
        constructor: &Constructor,
    ) -> Option<Vec<Expr>> {
        let mut dependencies = Vec::new();
        for (index, param) in constructor.params.iter().enumerate() {
            let (ident, type_ann) = match param {
                ParamOrTsParamProp::Param(param) => match &param.pat {
                    Pat::Ident(binding) => (&binding.id, binding.type_ann.as_ref()),
                    Pat::Assign(assign) => match &*assign.left {
                        Pat::Ident(binding) => (&binding.id, binding.type_ann.as_ref()),
                        _ => {
                            self.di_error(format!(
                                "класс {class_name}: параметр конструктора #{} должен быть identifier",
                                index + 1
                            ));
                            return None;
                        }
                    },
                    _ => {
                        self.di_error(format!(
                            "класс {class_name}: параметр конструктора #{} должен быть identifier",
                            index + 1
                        ));
                        return None;
                    }
                },
                ParamOrTsParamProp::TsParamProp(prop) => match &prop.param {
                    TsParamPropParam::Ident(binding) => (&binding.id, binding.type_ann.as_ref()),
                    TsParamPropParam::Assign(assign) => match &*assign.left {
                        Pat::Ident(binding) => (&binding.id, binding.type_ann.as_ref()),
                        _ => {
                            self.di_error(format!(
                                "класс {class_name}: параметр конструктора #{} должен быть identifier",
                                index + 1
                            ));
                            return None;
                        }
                    },
                },
            };
            let Some(type_ann) = type_ann else {
                // Параметр без аннотации не участвует в DI: класс остаётся обычным.
                // Такой конструктор встречается в обычном коде и в собранном JS.
                return None;
            };
            if ident.sym == "this" {
                return None;
            }
            // Ссылка на type-параметр (в т.ч. из объемлющей generic-функции/класса)
            // не является внедряемым типом и не должна давать диагностику.
            if self.refers_to_type_param(&type_ann.type_ann) {
                return None;
            }
            // Примитивы и структурные типы не участвуют в DI: класс остаётся обычным.
            if !is_injectable_type(&type_ann.type_ann) {
                return None;
            }
            let Some(dependency) = self.resolve_type_value(&type_ann.type_ann) else {
                self.di_error(format!(
                    "класс {class_name}: не удалось разрешить тип параметра конструктора {}",
                    ident.sym
                ));
                return None;
            };
            dependencies.push(dependency);
        }
        Some(dependencies)
    }

    fn refers_to_type_param(&self, ty: &TsType) -> bool {
        match ty {
            TsType::TsTypeRef(reference) => {
                let TsEntityName::Ident(ident) = &reference.type_name else {
                    return false;
                };
                self.type_param_scopes
                    .iter()
                    .any(|scope| scope.contains(ident.sym.as_ref()))
            }
            TsType::TsParenthesizedType(paren) => self.refers_to_type_param(&paren.type_ann),
            _ => false,
        }
    }

    fn enter_type_params(
        &mut self,
        params: Option<&swc_core::ecma::ast::TsTypeParamDecl>,
    ) -> usize {
        let depth = self.type_param_scopes.len();
        if let Some(params) = params {
            let names: HashSet<String> = params
                .params
                .iter()
                .map(|param| param.name.sym.to_string())
                .collect();
            if !names.is_empty() {
                self.type_param_scopes.push(names);
            }
        }
        depth
    }

    fn leave_type_params(&mut self, depth: usize) {
        self.type_param_scopes.truncate(depth);
    }

    fn collect_component_metadata(&mut self, module: &Module) {
        for item in &module.body {
            match item {
                ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(export)) => match &export.decl {
                    Decl::Fn(func) => {
                        self.component_metadata(&func.ident, &func.function);
                    }
                    Decl::Var(var) => {
                        self.var_component_metadata(var);
                    }
                    _ => {}
                },
                ModuleItem::Stmt(Stmt::Decl(Decl::Fn(func))) => {
                    self.component_metadata(&func.ident, &func.function);
                }
                ModuleItem::Stmt(Stmt::Decl(Decl::Var(var))) => {
                    self.var_component_metadata(var);
                }
                ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(default)) => {
                    if let swc_core::ecma::ast::DefaultDecl::Fn(func) = &default.decl {
                        if let Some(ident) = &func.ident {
                            self.component_metadata(ident, &func.function);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn var_component_metadata(&mut self, var: &VarDecl) {
        for declarator in &var.decls {
            let Some(init) = &declarator.init else {
                continue;
            };
            let Pat::Ident(binding) = &declarator.name else {
                continue;
            };
            if let Expr::Fn(function) = &**init {
                self.component_metadata(&binding.id, &function.function);
            }
        }
    }

    fn component_metadata(&mut self, name: &Ident, function: &Function) {
        let Some(this_type) = this_parameter_type(function) else {
            return;
        };
        let Some((vm_type, preloader_type)) = view_context_types(this_type) else {
            return;
        };
        let Some(vm) = self.resolve_type_value(&vm_type) else {
            self.di_error(format!(
                "компонент {}: не удалось разрешить класс ViewModel",
                name.sym
            ));
            return;
        };
        let preloader = preloader_type
            .as_ref()
            .and_then(|value| self.resolve_type_value(value));
        let preloader_name = preloader_type.as_ref().and_then(type_value_name);
        if self.require_preloader && preloader.is_none() {
            self.di_error(format!(
                "компонент {}: обязателен preloader в this-типе",
                name.sym
            ));
        }
        let mut properties: Vec<PropOrSpread> = Vec::new();
        properties.push(PropOrSpread::Prop(Box::new(Prop::KeyValue(KeyValueProp {
            key: PropName::Ident(swc_core::ecma::ast::IdentName::new("vm".into(), DUMMY_SP)),
            value: Box::new(vm),
        }))));
        if let Some(preloader) = preloader {
            properties.push(PropOrSpread::Prop(Box::new(Prop::KeyValue(KeyValueProp {
                key: PropName::Ident(swc_core::ecma::ast::IdentName::new(
                    "preloader".into(),
                    DUMMY_SP,
                )),
                value: Box::new(preloader),
            }))));
        }
        if let Some(preloader_name) = preloader_name {
            properties.push(PropOrSpread::Prop(Box::new(Prop::KeyValue(KeyValueProp {
                key: PropName::Ident(swc_core::ecma::ast::IdentName::new(
                    "preloaderName".into(),
                    DUMMY_SP,
                )),
                value: Box::new(string_expr(&preloader_name)),
            }))));
        }
        properties.push(PropOrSpread::Prop(Box::new(Prop::KeyValue(KeyValueProp {
            key: PropName::Ident(swc_core::ecma::ast::IdentName::new("name".into(), DUMMY_SP)),
            value: Box::new(string_expr(name.sym.as_ref())),
        }))));
        properties.push(PropOrSpread::Prop(Box::new(Prop::KeyValue(KeyValueProp {
            key: PropName::Ident(swc_core::ecma::ast::IdentName::new(
                "moduleId".into(),
                DUMMY_SP,
            )),
            value: Box::new(string_expr(&self.module_id)),
        }))));
        let meta = Expr::Object(ObjectLit {
            span: DUMMY_SP,
            props: properties,
        });
        let target = Expr::Member(MemberExpr {
            span: DUMMY_SP,
            obj: Box::new(Expr::Ident(name.clone())),
            prop: MemberProp::Computed(swc_core::ecma::ast::ComputedPropName {
                span: DUMMY_SP,
                expr: Box::new(symbol_for("silent.view")),
            }),
        });
        let Expr::Member(member) = target else {
            return;
        };
        let statement = Stmt::Expr(swc_core::ecma::ast::ExprStmt {
            span: DUMMY_SP,
            expr: Box::new(Expr::Assign(AssignExpr {
                span: DUMMY_SP,
                op: AssignOp::Assign,
                left: AssignTarget::Simple(SimpleAssignTarget::Member(member)),
                right: Box::new(meta),
            })),
        });
        self.metadata.push(ModuleItem::Stmt(statement));
    }

    fn append_module_items(&mut self, module: &mut Module) {
        if self.hmr && !self.metadata.is_empty() {
            if let Some(import) = self.build_hmr_import() {
                module
                    .body
                    .insert(0, ModuleItem::ModuleDecl(ModuleDecl::Import(import)));
            }
        }
        let imports = self.build_helper_import();
        if let Some(import) = imports {
            module
                .body
                .insert(0, ModuleItem::ModuleDecl(ModuleDecl::Import(import)));
        }
        for import in self.imports.take_imports() {
            module
                .body
                .insert(0, ModuleItem::ModuleDecl(ModuleDecl::Import(import)));
        }
        let hoisted = std::mem::take(&mut self.hoisted_templates);
        if !hoisted.is_empty() {
            let mut index = 0;
            while matches!(
                module.body.get(index),
                Some(ModuleItem::ModuleDecl(ModuleDecl::Import(_)))
            ) {
                index += 1;
            }
            for (offset, (name, init)) in hoisted.into_iter().enumerate() {
                let declaration = ModuleItem::Stmt(Stmt::Decl(Decl::Var(Box::new(VarDecl {
                    span: DUMMY_SP,
                    ctxt: SyntaxContext::empty(),
                    kind: VarDeclKind::Const,
                    declare: false,
                    decls: vec![VarDeclarator {
                        span: DUMMY_SP,
                        name: Pat::Ident(BindingIdent {
                            id: name,
                            type_ann: None,
                        }),
                        definite: false,
                        init: Some(Box::new(init)),
                    }],
                }))));
                module.body.insert(index + offset, declaration);
            }
        }
        let metadata = std::mem::take(&mut self.metadata);
        let has_metadata = !metadata.is_empty();
        module.body.extend(metadata);
        if self.hmr && has_metadata {
            if let Ok(statement) = build_hmr_statement(&self.module_id, &self.hmr_deps) {
                module.body.push(ModuleItem::Stmt(statement));
            } else {
                self.error("не удалось сгенерировать HMR-код");
            }
        }
    }

    fn build_hmr_import(&self) -> Option<ImportDecl> {
        let runtime = if self.runtime.ends_with("/hmr") {
            self.runtime.clone()
        } else {
            format!("{}/hmr", self.runtime.trim_end_matches('/'))
        };
        Some(ImportDecl {
            span: DUMMY_SP,
            specifiers: vec![
                ImportSpecifier::Named(ImportNamedSpecifier {
                    span: DUMMY_SP,
                    local: Ident::new("_hmrUpdate".into(), DUMMY_SP, SyntaxContext::empty()),
                    imported: Some(ModuleExportName::Ident(Ident::new(
                        "hmrUpdate".into(),
                        DUMMY_SP,
                        SyntaxContext::empty(),
                    ))),
                    is_type_only: false,
                }),
                ImportSpecifier::Named(ImportNamedSpecifier {
                    span: DUMMY_SP,
                    local: Ident::new("_hmrInvalidate".into(), DUMMY_SP, SyntaxContext::empty()),
                    imported: Some(ModuleExportName::Ident(Ident::new(
                        "hmrInvalidate".into(),
                        DUMMY_SP,
                        SyntaxContext::empty(),
                    ))),
                    is_type_only: false,
                }),
            ],
            src: Box::new(Str {
                span: DUMMY_SP,
                value: runtime.into(),
                raw: None,
            }),
            type_only: false,
            with: None,
            phase: Default::default(),
        })
    }

    fn build_helper_import(&mut self) -> Option<ImportDecl> {
        if self.used_helpers.is_empty() {
            return None;
        }
        let runtime = if self.runtime.ends_with("/jsx-runtime") {
            self.runtime.clone()
        } else {
            format!("{}/jsx-runtime", self.runtime.trim_end_matches('/'))
        };
        let mut names: Vec<&String> = self.used_helpers.iter().collect();
        names.sort();
        let specifiers = names
            .into_iter()
            .map(|name| {
                ImportSpecifier::Named(ImportNamedSpecifier {
                    span: DUMMY_SP,
                    local: Ident::new(format!("_${name}").into(), DUMMY_SP, SyntaxContext::empty()),
                    imported: Some(ModuleExportName::Ident(Ident::new(
                        name.as_str().into(),
                        DUMMY_SP,
                        SyntaxContext::empty(),
                    ))),
                    is_type_only: false,
                })
            })
            .collect();
        Some(ImportDecl {
            span: DUMMY_SP,
            specifiers,
            src: Box::new(Str {
                span: DUMMY_SP,
                value: runtime.into(),
                raw: None,
            }),
            type_only: false,
            with: None,
            phase: Default::default(),
        })
    }
}

impl VisitMut for SilentPass {
    fn visit_mut_expr(&mut self, expr: &mut Expr) {
        match expr {
            Expr::JSXElement(element) => {
                let compiled = self.compile_element(element);
                *expr = *compiled;
            }
            Expr::JSXFragment(fragment) => {
                let compiled = self.compile_fragment(fragment);
                *expr = *compiled;
            }
            _ => expr.visit_mut_children_with(self),
        }
    }

    fn visit_mut_fn_decl(&mut self, node: &mut swc_core::ecma::ast::FnDecl) {
        let is_view = has_view_this(node.function.this_param.as_deref());
        if is_view {
            inject_this_alias(&mut node.function);
        }
        crate::props::rewrite_function_props(&mut node.function);
        let depth = self.enter_type_params(node.function.type_params.as_deref());
        self.view_stack.push(is_view);
        self.fn_context.push(FunctionContext {
            is_async: node.function.is_async,
            is_generator: node.function.is_generator,
        });
        node.visit_mut_children_with(self);
        self.fn_context.pop();
        self.view_stack.pop();
        self.leave_type_params(depth);
    }

    fn visit_mut_fn_expr(&mut self, node: &mut swc_core::ecma::ast::FnExpr) {
        let is_view = has_view_this(node.function.this_param.as_deref());
        if is_view {
            inject_this_alias(&mut node.function);
        }
        crate::props::rewrite_function_props(&mut node.function);
        let depth = self.enter_type_params(node.function.type_params.as_deref());
        self.view_stack.push(is_view);
        self.fn_context.push(FunctionContext {
            is_async: node.function.is_async,
            is_generator: node.function.is_generator,
        });
        node.visit_mut_children_with(self);
        self.fn_context.pop();
        self.view_stack.pop();
        self.leave_type_params(depth);
    }

    fn visit_mut_arrow_expr(&mut self, node: &mut swc_core::ecma::ast::ArrowExpr) {
        crate::props::rewrite_arrow_props(node);
        let depth = self.enter_type_params(node.type_params.as_deref());
        self.fn_context.push(FunctionContext {
            is_async: node.is_async,
            is_generator: node.is_generator,
        });
        node.visit_mut_children_with(self);
        self.fn_context.pop();
        self.leave_type_params(depth);
    }

    fn visit_mut_class_method(&mut self, node: &mut ClassMethod) {
        self.fn_context.push(FunctionContext {
            is_async: node.function.is_async,
            is_generator: node.function.is_generator,
        });
        node.visit_mut_children_with(self);
        self.fn_context.pop();
    }

    fn visit_mut_private_method(&mut self, node: &mut swc_core::ecma::ast::PrivateMethod) {
        self.fn_context.push(FunctionContext {
            is_async: node.function.is_async,
            is_generator: node.function.is_generator,
        });
        node.visit_mut_children_with(self);
        self.fn_context.pop();
    }

    fn visit_mut_constructor(&mut self, node: &mut Constructor) {
        self.fn_context.push(FunctionContext::default());
        node.visit_mut_children_with(self);
        self.fn_context.pop();
    }

    fn visit_mut_method_prop(&mut self, node: &mut swc_core::ecma::ast::MethodProp) {
        self.fn_context.push(FunctionContext {
            is_async: node.function.is_async,
            is_generator: node.function.is_generator,
        });
        node.visit_mut_children_with(self);
        self.fn_context.pop();
    }

    fn visit_mut_getter_prop(&mut self, node: &mut swc_core::ecma::ast::GetterProp) {
        self.fn_context.push(FunctionContext::default());
        node.visit_mut_children_with(self);
        self.fn_context.pop();
    }

    fn visit_mut_setter_prop(&mut self, node: &mut swc_core::ecma::ast::SetterProp) {
        self.fn_context.push(FunctionContext::default());
        node.visit_mut_children_with(self);
        self.fn_context.pop();
    }

    fn visit_mut_class_decl(&mut self, class: &mut ClassDecl) {
        let class_name = class.ident.sym.to_string();
        self.transform_class(&class_name, &mut class.class);
        let depth = self.enter_type_params(class.class.type_params.as_deref());
        class.visit_mut_children_with(self);
        self.leave_type_params(depth);
    }

    fn visit_mut_class_expr(&mut self, class: &mut ClassExpr) {
        let class_name = class
            .ident
            .as_ref()
            .map(|ident| ident.sym.to_string())
            .unwrap_or_else(|| "<anonymous>".to_string());
        self.transform_class(&class_name, &mut class.class);
        let depth = self.enter_type_params(class.class.type_params.as_deref());
        class.visit_mut_children_with(self);
        self.leave_type_params(depth);
    }

    fn visit_mut_call_expr(&mut self, call: &mut CallExpr) {
        // Вызовы с аргументами не переписываем: `Promise.resolve<T>(x)` и
        // `di.resolve<T>(override)` должны сохранить аргумент. Type-аргументы
        // снимет следующий TS-трансформ SWC.
        if !call.args.is_empty() {
            call.visit_mut_children_with(self);
            return;
        }
        let mut resolve_type_args: Option<Box<TsTypeParamInstantiation>> = None;
        let mut is_resolve = false;
        if let Callee::Expr(callee) = &mut call.callee {
            match &mut **callee {
                Expr::Member(member) => {
                    if let MemberProp::Ident(property) = &member.prop {
                        if property.sym == "resolve" {
                            is_resolve = true;
                            resolve_type_args = call.type_args.take();
                        }
                    }
                }
                Expr::TsInstantiation(instantiation) => {
                    if let Expr::Member(member) = &mut *instantiation.expr {
                        if let MemberProp::Ident(property) = &member.prop {
                            if property.sym == "resolve" {
                                is_resolve = true;
                                resolve_type_args = Some(instantiation.type_args.clone());
                                let replacement = std::mem::replace(
                                    &mut *instantiation.expr,
                                    Expr::Invalid(swc_core::ecma::ast::Invalid { span: DUMMY_SP }),
                                );
                                **callee = replacement;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !is_resolve {
            call.visit_mut_children_with(self);
            return;
        }
        let Some(type_args) = resolve_type_args else {
            call.visit_mut_children_with(self);
            return;
        };
        let resolved = if type_args.params.len() == 1 {
            type_args
                .params
                .first()
                .and_then(|ty| self.resolve_type_value(ty))
        } else {
            None
        };
        let Some(value) = resolved else {
            let message = match type_args.params.first().and_then(|ty| type_value_name(ty)) {
                Some(name) => format!(
                    "не удалось разрешить тип {name} в вызове resolve<{name}>(): укажите конкретный класс или интерфейс"
                ),
                None => "не удалось разрешить тип в вызове resolve<T>(): укажите конкретный класс или интерфейс"
                    .to_string(),
            };
            self.di_error(message);
            return;
        };
        call.args = vec![ExprOrSpread {
            spread: None,
            expr: Box::new(value),
        }];
        call.type_args = None;
        call.visit_mut_children_with(self);
    }
}

impl swc_core::ecma::ast::Pass for SilentPass {
    fn process(&mut self, program: &mut Program) {
        let Program::Module(module) = program else {
            return;
        };
        self.collect_locals(module);
        self.enforce_mvvm(module);
        self.collect_component_metadata(module);
        self.collect_used_names(module);
        module.visit_mut_with(self);
        self.append_module_items(module);
    }
}

impl SilentPass {
    fn check_import_hooks(&mut self) {
        let mut hooks = Vec::new();
        for (local, record) in &self.imports.records {
            if is_hook_name(local) || is_hook_name(&record.imported) {
                hooks.push(local.clone());
            }
        }
        for hook in hooks {
            self.mvvm_error(format!(
                "хук {hook} запрещён: вся логика должна быть в классах"
            ));
        }
    }

    fn enforce_mvvm(&mut self, module: &Module) {
        if self.mvvm == MvvmMode::Allow {
            return;
        }
        self.check_import_hooks();
        let view_module = module_has_view(module);
        for item in &module.body {
            match item {
                ModuleItem::Stmt(Stmt::Decl(decl)) => {
                    self.enforce_top_level_decl(decl, view_module);
                }
                ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(export)) => {
                    self.enforce_top_level_decl(&export.decl, view_module);
                }
                ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(default)) => {
                    if let swc_core::ecma::ast::DefaultDecl::Fn(function) = &default.decl {
                        let name = function
                            .ident
                            .as_ref()
                            .map(|ident| ident.sym.to_string())
                            .unwrap_or_else(|| "<default>".to_string());
                        self.enforce_top_level_function(&name, &function.function, view_module);
                    }
                }
                ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultExpr(export)) => {
                    match &*export.expr {
                        Expr::Fn(function) => {
                            let name = function
                                .ident
                                .as_ref()
                                .map(|ident| ident.sym.to_string())
                                .unwrap_or_else(|| "<default>".to_string());
                            self.enforce_top_level_function(&name, &function.function, view_module);
                        }
                        Expr::Arrow(arrow) => {
                            self.enforce_top_level_arrow("<default>", arrow, view_module);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let mut validator = ModuleScopeValidator {
            pass: self,
            class_depth: 0,
        };
        module.visit_with(&mut validator);
    }

    fn enforce_top_level_decl(&mut self, decl: &Decl, view_module: bool) {
        match decl {
            Decl::Fn(function) => {
                let name = function.ident.sym.to_string();
                if is_hook_name(&name) {
                    self.mvvm_error(format!(
                        "хук {name} запрещён: вся логика должна быть в классах"
                    ));
                }
                self.enforce_top_level_function(&name, &function.function, view_module);
            }
            Decl::Var(var) => {
                for declarator in &var.decls {
                    let Pat::Ident(binding) = &declarator.name else {
                        continue;
                    };
                    let name = binding.id.sym.to_string();
                    if is_hook_name(&name) {
                        self.mvvm_error(format!(
                            "хук {name} запрещён: вся логика должна быть в классах"
                        ));
                    }
                    let Some(init) = &declarator.init else {
                        continue;
                    };
                    match &**init {
                        Expr::Fn(function) => {
                            self.enforce_top_level_function(&name, &function.function, view_module)
                        }
                        Expr::Arrow(arrow) => {
                            self.enforce_top_level_arrow(&name, arrow, view_module)
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn enforce_top_level_function(&mut self, name: &str, function: &Function, view_module: bool) {
        if !function_contains_jsx(function) {
            if view_module {
                self.mvvm_error(format!(
                    "свободная функция {name} запрещена: логика должна быть в классе"
                ));
            }
            return;
        }
        if function.is_async || function.is_generator {
            self.mvvm_error(format!(
                "view {name} должен быть синхронной функцией: асинхронность и генераторы относятся к ViewModel"
            ));
            return;
        }
        self.validate_view(name, ViewBody::Function(function));
    }

    fn enforce_top_level_arrow(&mut self, name: &str, arrow: &ArrowExpr, view_module: bool) {
        if !arrow_contains_jsx(arrow) {
            if view_module {
                self.mvvm_error(format!(
                    "свободная функция {name} запрещена: логика должна быть в классе"
                ));
            }
            return;
        }
        if arrow.is_async || arrow.is_generator {
            self.mvvm_error(format!(
                "view {name} должен быть синхронной функцией: асинхронность и генераторы относятся к ViewModel"
            ));
            return;
        }
        self.validate_view(name, ViewBody::Arrow(arrow));
    }

    fn validate_view(&mut self, name: &str, body: ViewBody<'_>) {
        let mut validator = ViewBodyValidator {
            pass: self,
            view: name.to_string(),
            roots: HashSet::new(),
        };
        match body {
            ViewBody::Function(function) => {
                if let Some(body) = &function.body {
                    validator.validate_stmts(&body.stmts);
                }
            }
            ViewBody::Arrow(arrow) => match &*arrow.body {
                ArrowFunctionBody::FunctionBody(body) => validator.validate_stmts(&body.stmts),
                ArrowFunctionBody::Expr(expr) => validator.check_expr(expr),
            },
        }
    }

    /// Собирает все идентификаторы модуля, чтобы служебные имена (`_r$`,
    /// `_tmpl$N`, `_h$N`, …) не затеняли пользовательские переменные.
    fn collect_used_names(&mut self, module: &Module) {
        struct Collector<'a> {
            names: &'a mut HashSet<String>,
        }

        impl Visit for Collector<'_> {
            fn visit_ident(&mut self, ident: &Ident) {
                self.names.insert(ident.sym.to_string());
            }
        }

        module.visit_with(&mut Collector {
            names: &mut self.used_names,
        });
    }
}

enum ViewBody<'a> {
    Function(&'a Function),
    Arrow(&'a ArrowExpr),
}

struct JsxProbe {
    found: bool,
}

impl Visit for JsxProbe {
    fn visit_jsx_element(&mut self, _: &JSXElement) {
        self.found = true;
    }

    fn visit_jsx_fragment(&mut self, _: &JSXFragment) {
        self.found = true;
    }
}

fn function_contains_jsx(function: &Function) -> bool {
    let mut probe = JsxProbe { found: false };
    if let Some(body) = &function.body {
        body.visit_with(&mut probe);
    }
    probe.found
}

fn arrow_contains_jsx(arrow: &ArrowExpr) -> bool {
    let mut probe = JsxProbe { found: false };
    match &*arrow.body {
        ArrowFunctionBody::FunctionBody(body) => body.visit_with(&mut probe),
        ArrowFunctionBody::Expr(expr) => expr.visit_with(&mut probe),
    }
    probe.found
}

fn decl_has_view(decl: &Decl) -> bool {
    match decl {
        Decl::Fn(function) => function_contains_jsx(&function.function),
        Decl::Var(var) => var.decls.iter().any(|declarator| {
            declarator.init.as_ref().is_some_and(|init| match &**init {
                Expr::Fn(function) => function_contains_jsx(&function.function),
                Expr::Arrow(arrow) => arrow_contains_jsx(arrow),
                _ => false,
            })
        }),
        _ => false,
    }
}

fn module_has_view(module: &Module) -> bool {
    module.body.iter().any(|item| match item {
        ModuleItem::Stmt(Stmt::Decl(decl)) => decl_has_view(decl),
        ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(export)) => decl_has_view(&export.decl),
        ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(default)) => match &default.decl {
            swc_core::ecma::ast::DefaultDecl::Fn(function) => {
                function_contains_jsx(&function.function)
            }
            _ => false,
        },
        ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultExpr(export)) => match &*export.expr {
            Expr::Fn(function) => function_contains_jsx(&function.function),
            Expr::Arrow(arrow) => arrow_contains_jsx(arrow),
            _ => false,
        },
        _ => false,
    })
}

fn is_hook_name(name: &str) -> bool {
    name.strip_prefix("use")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|first| first.is_ascii_uppercase())
}

const REACTIVITY_PRIMITIVES: &[&str] = &[
    "createSignal",
    "createMemo",
    "createEffect",
    "createRenderEffect",
    "createRoot",
    "onCleanup",
    "on",
    "batch",
    "untrack",
    "deepReactive",
    "createResource",
];

fn is_reactivity_primitive_name(name: &str) -> bool {
    REACTIVITY_PRIMITIVES.contains(&name)
}

fn is_silent_reactive_source(source: &str) -> bool {
    source == "@ivlev-dev/silent"
        || source.contains("silent-core")
        || source.contains("silent-reactivity")
}

const BANNED_GLOBALS: &[&str] = &[
    "document",
    "window",
    "globalThis",
    "localStorage",
    "sessionStorage",
    "fetch",
    "XMLHttpRequest",
    "console",
    "setTimeout",
    "setInterval",
    "clearTimeout",
    "clearInterval",
    "requestAnimationFrame",
    "cancelAnimationFrame",
    "queueMicrotask",
    "alert",
    "confirm",
    "prompt",
    "navigator",
    "location",
    "history",
    "performance",
    "process",
];

const LIST_METHODS: &[&str] = &["map", "filter", "flatMap"];

fn is_allowed_ident_call(name: &str) -> bool {
    matches!(
        name,
        "Head"
            | "String"
            | "Number"
            | "Boolean"
            | "BigInt"
            | "parseInt"
            | "parseFloat"
            | "isNaN"
            | "isFinite"
    )
}

fn collect_pat_bindings(pat: &Pat, names: &mut Vec<String>) {
    match pat {
        Pat::Ident(binding) => names.push(binding.id.sym.to_string()),
        Pat::Array(array) => {
            for element in array.elems.iter().flatten() {
                collect_pat_bindings(element, names);
            }
        }
        Pat::Object(object) => {
            for property in &object.props {
                match property {
                    swc_core::ecma::ast::ObjectPatProp::KeyValue(entry) => {
                        collect_pat_bindings(&entry.value, names);
                    }
                    swc_core::ecma::ast::ObjectPatProp::Assign(entry) => {
                        names.push(entry.key.sym.to_string());
                    }
                    swc_core::ecma::ast::ObjectPatProp::Rest(rest) => {
                        collect_pat_bindings(&rest.arg, names);
                    }
                }
            }
        }
        Pat::Rest(rest) => collect_pat_bindings(&rest.arg, names),
        Pat::Assign(assign) => collect_pat_bindings(&assign.left, names),
        _ => {}
    }
}

fn push_pat_calls(
    pat: &Pat,
    allowed: &mut HashSet<String>,
    roots: &mut HashSet<String>,
    added: &mut Vec<String>,
) {
    let mut bindings = Vec::new();
    collect_pat_bindings(pat, &mut bindings);
    for name in bindings {
        roots.insert(name.clone());
        if allowed.insert(name.clone()) {
            added.push(name);
        }
    }
}

fn push_param_calls(
    params: &[Pat],
    allowed: &mut HashSet<String>,
    roots: &mut HashSet<String>,
) -> Vec<String> {
    let mut added = Vec::new();
    for param in params {
        push_pat_calls(param, allowed, roots, &mut added);
    }
    added
}

fn push_fn_param_calls(
    params: &[Param],
    allowed: &mut HashSet<String>,
    roots: &mut HashSet<String>,
) -> Vec<String> {
    let mut added = Vec::new();
    for param in params {
        push_pat_calls(&param.pat, allowed, roots, &mut added);
    }
    added
}

fn member_root(expr: &Expr) -> &Expr {
    match expr {
        Expr::Member(member) => member_root(&member.obj),
        Expr::Paren(paren) => member_root(&paren.expr),
        Expr::TsAs(expr) => member_root(&expr.expr),
        Expr::TsSatisfies(expr) => member_root(&expr.expr),
        Expr::TsTypeAssertion(expr) => member_root(&expr.expr),
        Expr::TsNonNull(expr) => member_root(&expr.expr),
        _ => expr,
    }
}

fn opt_chain_root(expr: &OptChainExpr) -> Option<&Expr> {
    match &*expr.base {
        OptChainBase::Member(member) => Some(member_root(&member.obj)),
        OptChainBase::Call(call) => Some(member_root(&call.callee)),
    }
}

fn root_is_allowed(root: &Expr, roots: &HashSet<String>) -> bool {
    match root {
        Expr::This(_) => true,
        Expr::Ident(ident) => ident.sym == "props" || roots.contains(ident.sym.as_ref()),
        Expr::Array(_) | Expr::Object(_) | Expr::Lit(_) | Expr::Tpl(_) => true,
        _ => false,
    }
}

fn expr_has_allowed_root(expr: &Expr, roots: &HashSet<String>) -> bool {
    match expr {
        Expr::Lit(_) | Expr::Tpl(_) | Expr::Object(_) | Expr::Array(_) => true,
        Expr::This(_) => true,
        Expr::Ident(ident) => ident.sym == "props" || roots.contains(ident.sym.as_ref()),
        Expr::Paren(paren) => expr_has_allowed_root(&paren.expr, roots),
        Expr::TsAs(expr) => expr_has_allowed_root(&expr.expr, roots),
        Expr::TsSatisfies(expr) => expr_has_allowed_root(&expr.expr, roots),
        Expr::TsTypeAssertion(expr) => expr_has_allowed_root(&expr.expr, roots),
        Expr::TsNonNull(expr) => expr_has_allowed_root(&expr.expr, roots),
        Expr::Member(_) => root_is_allowed(member_root(expr), roots),
        Expr::Cond(cond) => {
            expr_has_allowed_root(&cond.test, roots)
                && expr_has_allowed_root(&cond.cons, roots)
                && expr_has_allowed_root(&cond.alt, roots)
        }
        Expr::Bin(binary) => {
            expr_has_allowed_root(&binary.left, roots)
                && expr_has_allowed_root(&binary.right, roots)
        }
        Expr::Unary(unary) => expr_has_allowed_root(&unary.arg, roots),
        Expr::Call(call) => match &call.callee {
            Callee::Expr(callee) => match &**callee {
                Expr::Ident(ident) => is_allowed_ident_call(ident.sym.as_ref()),
                Expr::Member(_) => root_is_allowed(member_root(callee), roots),
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}

fn remove_param_calls(added: &[String], allowed: &mut HashSet<String>) {
    for name in added {
        allowed.remove(name);
    }
}

fn is_function_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Fn(_) | Expr::Arrow(_) => true,
        Expr::Paren(paren) => is_function_expr(&paren.expr),
        Expr::TsAs(expr) => is_function_expr(&expr.expr),
        Expr::TsSatisfies(expr) => is_function_expr(&expr.expr),
        Expr::TsTypeAssertion(expr) => is_function_expr(&expr.expr),
        Expr::TsNonNull(expr) => is_function_expr(&expr.expr),
        _ => false,
    }
}

struct ModuleScopeValidator<'a> {
    pass: &'a mut SilentPass,
    class_depth: usize,
}

impl Visit for ModuleScopeValidator<'_> {
    fn visit_class(&mut self, node: &swc_core::ecma::ast::Class) {
        self.class_depth += 1;
        node.visit_children_with(self);
        self.class_depth -= 1;
    }

    fn visit_call_expr(&mut self, node: &CallExpr) {
        if let Callee::Expr(callee) = &node.callee {
            if let Expr::Ident(ident) = &**callee {
                let name = ident.sym.to_string();
                if is_hook_name(&name) {
                    self.pass.mvvm_error(format!(
                        "хук {name} запрещён: вся логика должна быть в классах"
                    ));
                } else if self.class_depth == 0 && self.pass.is_reactivity_primitive(&name) {
                    self.pass.mvvm_error(format!(
                        "реактивный примитив {name} разрешён только внутри класса"
                    ));
                }
            }
        }
        node.visit_children_with(self);
    }
}

struct ViewBodyValidator<'a> {
    pass: &'a mut SilentPass,
    view: String,
    roots: HashSet<String>,
}

impl ViewBodyValidator<'_> {
    fn error(&mut self, message: impl Into<String>) {
        let view = self.view.clone();
        self.pass
            .mvvm_error(format!("view {view}: {}", message.into()));
    }

    fn validate_block(&mut self, block: &BlockStmt) {
        self.validate_stmts(&block.stmts);
    }

    fn validate_stmts(&mut self, statements: &[Stmt]) {
        for statement in statements {
            self.validate_stmt(statement);
        }
    }

    fn validate_stmt(&mut self, statement: &Stmt) {
        match statement {
            Stmt::Return(ret) => {
                if let Some(argument) = ret.arg.as_deref() {
                    self.check_expr(argument);
                }
            }
            Stmt::Decl(Decl::Var(var)) => {
                if !matches!(var.kind, VarDeclKind::Const) {
                    self.error("во view разрешены только const-объявления");
                    return;
                }
                for declarator in &var.decls {
                    self.validate_const(declarator);
                }
            }
            Stmt::If(if_stmt) => {
                self.check_expr(&if_stmt.test);
                self.validate_stmt(&if_stmt.cons);
                if let Some(alternate) = &if_stmt.alt {
                    self.validate_stmt(alternate);
                }
            }
            Stmt::Block(block) => self.validate_block(block),
            Stmt::Expr(expr_stmt) => {
                if is_head_call(&expr_stmt.expr) {
                    self.check_expr(&expr_stmt.expr);
                } else {
                    self.error("во view запрещены выражения, кроме Head(...)");
                }
            }
            Stmt::Empty(_) => {}
            _ => self.error("во view разрешены только return, const, if/else и Head(...)"),
        }
    }

    fn validate_const(&mut self, declarator: &VarDeclarator) {
        match &declarator.name {
            Pat::Ident(_) | Pat::Object(_) | Pat::Array(_) => {}
            _ => {
                self.error("во view разрешена только простая const-деструктуризация");
                return;
            }
        }
        let Some(init) = &declarator.init else {
            self.error("const во view должен иметь инициализатор");
            return;
        };
        if is_function_expr(init) {
            self.error("локальные функции во view запрещены: перенесите логику в ViewModel");
            return;
        }
        self.check_expr(init);
        if expr_has_allowed_root(init, &self.roots) {
            let mut names = Vec::new();
            collect_pat_bindings(&declarator.name, &mut names);
            self.roots.extend(names);
        }
    }

    fn check_expr(&mut self, expr: &Expr) {
        let view = self.view.clone();
        let mut validator = ExprValidator {
            pass: self.pass,
            view,
            jsx_depth: 0,
            list_call_depth: 0,
            callback: false,
            allowed_calls: HashSet::new(),
            roots: self.roots.clone(),
        };

        expr.visit_with(&mut validator);
    }
}

struct ExprValidator<'a> {
    pass: &'a mut SilentPass,
    view: String,
    jsx_depth: usize,
    list_call_depth: usize,
    callback: bool,
    allowed_calls: HashSet<String>,
    roots: HashSet<String>,
}

impl ExprValidator<'_> {
    fn error(&mut self, message: impl Into<String>) {
        let view = self.view.clone();
        self.pass
            .mvvm_error(format!("view {view}: {}", message.into()));
    }

    fn validate_callback_expr(&mut self, expr: &Expr) {
        let saved = self.callback;
        self.callback = true;
        expr.visit_with(self);
        self.callback = saved;
    }

    fn validate_callback_block(&mut self, block: &BlockStmt) {
        self.validate_callback_stmts(&block.stmts);
    }

    fn validate_callback_stmts(&mut self, statements: &[Stmt]) {
        for statement in statements {
            self.validate_callback_stmt(statement);
        }
    }

    fn validate_callback_stmt(&mut self, statement: &Stmt) {
        match statement {
            Stmt::Expr(expr_stmt) => self.validate_callback_expr(&expr_stmt.expr),
            Stmt::Return(ret) => {
                if let Some(argument) = ret.arg.as_deref() {
                    self.validate_callback_expr(argument);
                }
            }
            Stmt::If(if_stmt) => {
                self.validate_callback_expr(&if_stmt.test);
                self.validate_callback_stmt(&if_stmt.cons);
                if let Some(alternate) = &if_stmt.alt {
                    self.validate_callback_stmt(alternate);
                }
            }
            Stmt::Block(block) => self.validate_callback_block(block),
            Stmt::Empty(_) => {}
            _ => self.error("в обработчике view разрешены только вызовы ViewModel и if"),
        }
    }
}

fn is_head_call(expr: &Expr) -> bool {
    match expr {
        Expr::Call(call) => match &call.callee {
            Callee::Expr(callee) => match &**callee {
                Expr::Ident(ident) => ident.sym == "Head",
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}

impl Visit for ExprValidator<'_> {
    fn visit_jsx_element(&mut self, node: &JSXElement) {
        self.jsx_depth += 1;
        node.visit_children_with(self);
        self.jsx_depth -= 1;
    }

    fn visit_jsx_fragment(&mut self, node: &JSXFragment) {
        self.jsx_depth += 1;
        node.visit_children_with(self);
        self.jsx_depth -= 1;
    }

    fn visit_ident(&mut self, node: &Ident) {
        let name = node.sym.as_ref();
        if is_hook_name(name) {
            self.error(format!(
                "хук {name} запрещён: вся логика должна быть в классах"
            ));
            return;
        }
        if BANNED_GLOBALS.contains(&name) {
            self.error(format!(
                "глобальный объект {name} запрещён во view: перенесите работу в ViewModel"
            ));
        }
    }

    fn visit_call_expr(&mut self, node: &CallExpr) {
        let mut list_call = false;
        if let Callee::Expr(callee) = &node.callee {
            match &**callee {
                Expr::Ident(ident) => {
                    let name = ident.sym.to_string();
                    if !self.allowed_calls.contains(&name)
                        && !is_hook_name(&name)
                        && !self.pass.is_reactivity_primitive(&name)
                        && !is_allowed_ident_call(&name)
                    {
                        self.error(format!(
                            "вызов {name}() во view запрещён: логика должна быть в ViewModel"
                        ));
                    }
                }
                Expr::Member(member) => {
                    if let MemberProp::Ident(prop) = &member.prop {
                        list_call = LIST_METHODS.contains(&prop.sym.as_ref());
                    }
                    if !root_is_allowed(member_root(callee), &self.roots) {
                        self.error(
                            "вызов метода во view разрешён только на props, this.vm и локальных значениях отображения",
                        );
                    }
                }
                Expr::OptChain(opt) => {
                    if let Some(root) = opt_chain_root(opt) {
                        if !root_is_allowed(root, &self.roots) {
                            self.error(
                                "вызов метода во view разрешён только на props, this.vm и локальных значениях отображения",
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        if list_call {
            self.list_call_depth += 1;
            node.visit_children_with(self);
            self.list_call_depth -= 1;
        } else {
            node.visit_children_with(self);
        }
    }

    fn visit_opt_chain_expr(&mut self, node: &OptChainExpr) {
        if let OptChainBase::Call(call) = &*node.base {
            match &*call.callee {
                Expr::Ident(ident) => {
                    let name = ident.sym.to_string();
                    if !self.allowed_calls.contains(&name)
                        && !is_hook_name(&name)
                        && !self.pass.is_reactivity_primitive(&name)
                        && !is_allowed_ident_call(&name)
                    {
                        self.error(format!(
                            "вызов {name}() во view запрещён: логика должна быть в ViewModel"
                        ));
                    }
                }
                Expr::Member(_) | Expr::OptChain(_) => {
                    let root = match &*call.callee {
                        Expr::OptChain(inner) => opt_chain_root(inner),
                        _ => Some(member_root(&call.callee)),
                    };
                    if root.map_or(true, |root| !root_is_allowed(root, &self.roots)) {
                        self.error(
                            "вызов метода во view разрешён только на props, this.vm и локальных значениях отображения",
                        );
                    }
                }
                _ => {}
            }
        }
        node.visit_children_with(self);
    }

    fn visit_assign_expr(&mut self, node: &AssignExpr) {
        self.error("присваивания во view запрещены: изменяйте состояние в ViewModel");
        node.visit_children_with(self);
    }

    fn visit_update_expr(&mut self, node: &swc_core::ecma::ast::UpdateExpr) {
        self.error("инкремент/декремент во view запрещён: изменяйте состояние в ViewModel");
        node.visit_children_with(self);
    }

    fn visit_await_expr(&mut self, node: &swc_core::ecma::ast::AwaitExpr) {
        self.error("await во view запрещён: асинхронность относится к ViewModel");
        node.visit_children_with(self);
    }

    fn visit_yield_expr(&mut self, node: &swc_core::ecma::ast::YieldExpr) {
        self.error("yield во view запрещён: генераторы относятся к ViewModel");
        node.visit_children_with(self);
    }

    fn visit_new_expr(&mut self, node: &NewExpr) {
        self.error("new во view запрещён: создавайте зависимости в ViewModel");
        node.visit_children_with(self);
    }

    fn visit_arrow_expr(&mut self, node: &ArrowExpr) {
        if !self.callback && self.jsx_depth == 0 && self.list_call_depth == 0 {
            self.error("локальные функции во view запрещены: перенесите логику в ViewModel");
            return;
        }
        let saved_callback = self.callback;
        self.callback = true;
        let added = push_param_calls(&node.params, &mut self.allowed_calls, &mut self.roots);
        match &*node.body {
            ArrowFunctionBody::FunctionBody(body) => self.validate_callback_stmts(&body.stmts),
            ArrowFunctionBody::Expr(expr) => self.validate_callback_expr(expr),
        }
        remove_param_calls(&added, &mut self.allowed_calls);
        self.callback = saved_callback;
    }

    fn visit_fn_expr(&mut self, node: &swc_core::ecma::ast::FnExpr) {
        if !self.callback && self.jsx_depth == 0 && self.list_call_depth == 0 {
            self.error("локальные функции во view запрещены: перенесите логику в ViewModel");
            return;
        }
        let saved_callback = self.callback;
        self.callback = true;
        let added = push_fn_param_calls(
            &node.function.params,
            &mut self.allowed_calls,
            &mut self.roots,
        );
        if let Some(body) = &node.function.body {
            self.validate_callback_stmts(&body.stmts);
        }
        remove_param_calls(&added, &mut self.allowed_calls);
        self.callback = saved_callback;
    }
}

fn has_view_this(this_param: Option<&swc_core::ecma::ast::TsThisParam>) -> bool {
    let Some(type_ann) = this_param.and_then(|param| param.type_ann.as_ref()) else {
        return false;
    };
    view_context_types(type_ann.type_ann.as_ref()).is_some()
}

fn inject_this_alias(function: &mut Function) {
    let Some(body) = &mut function.body else {
        return;
    };
    if body.stmts.iter().any(|statement| {
        let Stmt::Decl(Decl::Var(var)) = statement else {
            return false;
        };
        var.decls.iter().any(|declarator| {
            matches!(&declarator.name, Pat::Ident(binding) if binding.id.sym == "_this$")
        })
    }) {
        return;
    }
    let declaration = Stmt::Decl(Decl::Var(Box::new(VarDecl {
        span: DUMMY_SP,
        ctxt: SyntaxContext::empty(),
        kind: VarDeclKind::Const,
        declare: false,
        decls: vec![VarDeclarator {
            span: DUMMY_SP,
            name: Pat::Ident(swc_core::ecma::ast::BindingIdent {
                id: Ident::new("_this$".into(), DUMMY_SP, SyntaxContext::empty()),
                type_ann: None,
            }),
            definite: false,
            init: Some(Box::new(Expr::This(swc_core::ecma::ast::ThisExpr {
                span: DUMMY_SP,
            }))),
        }],
    })));
    body.stmts.insert(0, declaration);
}

pub(crate) struct ThisRewriter;

impl VisitMut for ThisRewriter {
    fn visit_mut_expr(&mut self, expr: &mut Expr) {
        if matches!(expr, Expr::This(_)) {
            *expr = Expr::Ident(Ident::new(
                "_this$".into(),
                DUMMY_SP,
                SyntaxContext::empty(),
            ));
            return;
        }
        if matches!(expr, Expr::Fn(_) | Expr::Class(_)) {
            return;
        }
        expr.visit_mut_children_with(self);
    }

    fn visit_mut_prop(&mut self, prop: &mut Prop) {
        if matches!(prop, Prop::Method(_) | Prop::Getter(_) | Prop::Setter(_)) {
            return;
        }
        prop.visit_mut_children_with(self);
    }

    fn visit_mut_class_method(&mut self, _: &mut ClassMethod) {}

    fn visit_mut_constructor(&mut self, _: &mut Constructor) {}

    fn visit_mut_static_block(&mut self, _: &mut StaticBlock) {}
}

pub(crate) fn rewrite_this(expr: &mut Expr) {
    expr.visit_mut_with(&mut ThisRewriter);
}

fn has_di_create(member: &ClassMember) -> bool {
    let ClassMember::Method(method) = member else {
        return false;
    };
    if !method.is_static {
        return false;
    }
    let PropName::Computed(computed) = &method.key else {
        return false;
    };
    let Expr::Call(call) = &*computed.expr else {
        return false;
    };
    let Callee::Expr(callee) = &call.callee else {
        return false;
    };
    let Expr::Member(member) = &**callee else {
        return false;
    };
    let Expr::Ident(object) = &*member.obj else {
        return false;
    };
    let MemberProp::Ident(property) = &member.prop else {
        return false;
    };
    if object.sym != "Symbol" || property.sym != "for" {
        return false;
    }
    let [arg] = call.args.as_slice() else {
        return false;
    };
    if arg.spread.is_some() {
        return false;
    }
    matches!(
        &*arg.expr,
        Expr::Lit(Lit::Str(value)) if value.value.to_string_lossy() == "silent.di.create"
    )
}

fn build_di_create(dependencies: Vec<Expr>) -> ClassMethod {
    let container = Ident::new("container".into(), DUMMY_SP, SyntaxContext::empty());
    let args = dependencies
        .into_iter()
        .map(|dependency| {
            let resolve_call = Expr::Call(CallExpr {
                span: DUMMY_SP,
                callee: Callee::Expr(Box::new(Expr::Member(MemberExpr {
                    span: DUMMY_SP,
                    obj: Box::new(Expr::Ident(container.clone())),
                    prop: MemberProp::Ident(swc_core::ecma::ast::IdentName::new(
                        "resolve".into(),
                        DUMMY_SP,
                    )),
                }))),
                args: vec![ExprOrSpread {
                    spread: None,
                    expr: Box::new(dependency),
                }],
                type_args: None,
                ctxt: SyntaxContext::empty(),
            });
            ExprOrSpread {
                spread: None,
                expr: Box::new(Expr::Await(swc_core::ecma::ast::AwaitExpr {
                    span: DUMMY_SP,
                    arg: Box::new(resolve_call),
                })),
            }
        })
        .collect();
    let new_expr = Expr::New(NewExpr {
        span: DUMMY_SP,
        ctxt: SyntaxContext::empty(),
        callee: Box::new(Expr::This(swc_core::ecma::ast::ThisExpr { span: DUMMY_SP })),
        args: Some(args),
        type_args: None,
    });
    let body = swc_core::ecma::ast::FunctionBody {
        span: DUMMY_SP,
        stmts: vec![Stmt::Return(ReturnStmt {
            span: DUMMY_SP,
            arg: Some(Box::new(new_expr)),
        })],
    };
    ClassMethod {
        span: DUMMY_SP,
        key: PropName::Computed(swc_core::ecma::ast::ComputedPropName {
            span: DUMMY_SP,
            expr: Box::new(symbol_for("silent.di.create")),
        }),
        function: Box::new(Function {
            params: vec![Param {
                pat: Pat::Ident(swc_core::ecma::ast::BindingIdent {
                    id: container,
                    type_ann: None,
                }),
                decorators: Vec::new(),
                span: DUMMY_SP,
            }],
            decorators: Vec::new(),
            span: DUMMY_SP,
            ctxt: SyntaxContext::empty(),
            this_param: None,
            body: Some(body),
            is_generator: false,
            is_async: true,
            type_params: None,
            return_type: None,
        }),
        kind: MethodKind::Method,
        is_static: true,
        accessibility: None,
        is_abstract: false,
        is_optional: false,
        is_override: false,
    }
}

fn symbol_for(name: &str) -> Expr {
    Expr::Call(CallExpr {
        span: DUMMY_SP,
        callee: Callee::Expr(Box::new(Expr::Member(MemberExpr {
            span: DUMMY_SP,
            obj: Box::new(Expr::Ident(Ident::new(
                "Symbol".into(),
                DUMMY_SP,
                SyntaxContext::empty(),
            ))),
            prop: MemberProp::Ident(swc_core::ecma::ast::IdentName::new("for".into(), DUMMY_SP)),
        }))),
        args: vec![ExprOrSpread {
            spread: None,
            expr: Box::new(string_expr(name)),
        }],
        type_args: None,
        ctxt: SyntaxContext::empty(),
    })
}

pub(crate) fn string_expr(value: &str) -> Expr {
    Expr::Lit(Lit::Str(Str {
        span: DUMMY_SP,
        value: value.into(),
        raw: None,
    }))
}

fn this_parameter_type(function: &Function) -> Option<&TsType> {
    let this_param = function.this_param.as_ref()?;
    let type_ann = this_param.type_ann.as_ref()?;
    Some(type_ann.type_ann.as_ref())
}

fn view_context_types(ty: &TsType) -> Option<(TsType, Option<TsType>)> {
    match ty {
        TsType::TsTypeLit(lit) => {
            let vm = find_property_type(&lit.members, "vm")?;
            let preloader = find_property_type(&lit.members, "preloader")
                .or_else(|| find_property_type(&lit.members, "fallback"));
            Some((vm, preloader))
        }
        TsType::TsTypeRef(reference) => {
            let TsEntityName::Ident(name) = &reference.type_name else {
                return None;
            };
            if name.sym != "ViewContext" {
                return None;
            }
            let params = reference.type_params.as_ref()?;
            let vm = params.params.first()?.as_ref().clone();
            let preloader = params.params.get(1).map(|value| value.as_ref().clone());
            Some((vm, preloader))
        }
        TsType::TsParenthesizedType(paren) => view_context_types(&paren.type_ann),
        TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsIntersectionType(
            intersection,
        )) => {
            let mut vm = None;
            let mut preloader = None;
            for member in &intersection.types {
                if let TsType::TsTypeLit(lit) = &**member {
                    if let Some(found) = find_property_type(&lit.members, "vm") {
                        vm = Some(found);
                    }
                    if let Some(found) = find_property_type(&lit.members, "preloader") {
                        preloader = Some(found);
                    }
                }
            }
            Some((vm?, preloader))
        }
        _ => None,
    }
}

fn find_property_type(members: &[TsTypeElement], name: &str) -> Option<TsType> {
    for member in members {
        let TsTypeElement::TsPropertySignature(property) = member else {
            continue;
        };
        if property_key(property) == Some(name.to_string()) {
            if let Some(type_ann) = &property.type_ann {
                return Some(type_ann.type_ann.as_ref().clone());
            }
        }
    }
    None
}

fn property_key(property: &TsPropertySignature) -> Option<String> {
    match &*property.key {
        Expr::Ident(ident) => Some(ident.sym.to_string()),
        Expr::Lit(Lit::Str(value)) => Some(value.value.to_string_lossy().into_owned()),
        _ => None,
    }
}

fn is_injectable_type(ty: &TsType) -> bool {
    match ty {
        TsType::TsTypeRef(reference) => reference.type_params.is_none(),
        TsType::TsTypeQuery(_) => true,
        TsType::TsParenthesizedType(paren) => is_injectable_type(&paren.type_ann),
        _ => false,
    }
}

fn type_value_name(ty: &TsType) -> Option<String> {
    match ty {
        TsType::TsTypeRef(reference) => entity_local_name(&reference.type_name),
        TsType::TsTypeQuery(query) => match &query.expr_name {
            TsTypeQueryExpr::TsEntityName(entity) => entity_local_name(entity),
            TsTypeQueryExpr::Import(import) => {
                import.qualifier.as_ref().and_then(entity_local_name)
            }
        },
        TsType::TsParenthesizedType(paren) => type_value_name(&paren.type_ann),
        _ => None,
    }
}

fn entity_local_name(entity: &TsEntityName) -> Option<String> {
    match entity {
        TsEntityName::Ident(ident) => Some(ident.sym.to_string()),
        TsEntityName::TsQualifiedName(qualified) => Some(qualified.right.sym.to_string()),
    }
}

fn entity_name_string(entity: &TsEntityName) -> String {
    match entity {
        TsEntityName::Ident(ident) => ident.sym.to_string(),
        TsEntityName::TsQualifiedName(qualified) => {
            format!(
                "{}.{}",
                entity_name_string(&qualified.left),
                qualified.right.sym
            )
        }
    }
}

fn split_token(token: &str) -> Option<(String, String)> {
    let index = token.rfind('#')?;
    Some((token[..index].to_string(), token[index + 1..].to_string()))
}

pub fn transform(
    source: &str,
    filename: &str,
    options_json: &str,
    index_json: &str,
) -> Result<String, String> {
    swc_core::common::GLOBALS.set(&swc_core::common::Globals::new(), || {
        transform_inner(source, filename, options_json, index_json)
    })
}

fn transform_inner(
    source: &str,
    filename: &str,
    options_json: &str,
    index_json: &str,
) -> Result<String, String> {
    let options: SilentOptions = if options_json.trim().is_empty() {
        SilentOptions::default()
    } else {
        serde_json::from_str(options_json).map_err(|error| error.to_string())?
    };
    let index: Index = if index_json.trim().is_empty() {
        Index::default()
    } else {
        serde_json::from_str(index_json).map_err(|error| error.to_string())?
    };

    let mut swc_options = if options.swc.is_null() {
        Options::default()
    } else {
        serde_json::from_value::<Options>(options.swc.clone())
            .map_err(|error| format!("SWC options: {error}"))?
    };
    if swc_options.config.jsc.syntax.is_none() {
        swc_options.config.jsc.syntax =
            Some(Syntax::Typescript(swc_core::ecma::parser::TsSyntax {
                tsx: is_jsx_capable_file(filename),
                decorators: true,
                ..Default::default()
            }));
    }
    let path = PathBuf::from(filename);
    swc_options.config.adjust(&path);
    if swc_options.config.jsc.target.is_none() && swc_options.config.env.is_none() {
        swc_options.config.jsc.target = Some(EsVersion::Es2024);
    }
    let mut transform_config = swc_options
        .config
        .jsc
        .transform
        .as_ref()
        .cloned()
        .unwrap_or_default();
    if transform_config.decorator_version.is_none() {
        transform_config.decorator_version = Some(DecoratorVersion::V202311);
    }
    swc_options.config.jsc.transform = Some(transform_config).into();

    if swc_options.config.source_maps.is_none() {
        swc_options.config.source_maps = Some(SourceMapsConfig::Bool(true));
    }
    swc_options.swcrc = false;
    swc_options.filename = filename.to_string();

    let source_map = std::sync::Arc::new(SourceMap::default());
    let file = source_map.new_source_file(FileName::Real(path.clone()).into(), source.to_string());
    let comments = SingleThreadedComments::default();
    let handler = Handler::with_emitter_writer(Box::new(std::io::sink()), Some(source_map.clone()));
    let compiler = Compiler::new(source_map.clone());

    let module = parse_module(&source_map, &file, filename, &swc_options)?;
    let imports = ImportManager::new(&module);
    let errors = Rc::new(RefCell::new(Vec::new()));
    let mut pass = SilentPass::new(
        &path,
        source_map.clone(),
        index,
        &options,
        imports,
        errors.clone(),
    );

    let mut program = Program::Module(module);
    pass.process(&mut program);

    let output = compiler
        .process_js_with_custom_pass(
            file,
            Some(program),
            &handler,
            &swc_options,
            comments,
            |_program| NoopPass,
            |_| NoopPass,
        )
        .map_err(|error| format!("{error:?}"))?;

    let collected = errors.borrow().clone();
    if !collected.is_empty() {
        return Err(collected.join("\n"));
    }

    let mut diagnostics = output.diagnostics;
    diagnostics.extend(pass.warnings.iter().cloned());
    serde_json::to_string(&TransformResult {
        code: output.code,
        map: output.map,
        diagnostics,
    })
    .map_err(|error| error.to_string())
}

fn build_hmr_statement(module_id: &str, deps: &[String]) -> Result<Stmt, String> {
    let module = serde_json::to_string(module_id).map_err(|error| error.to_string())?;
    let mut code = String::new();
    code.push_str("if (import.meta.hot) {\n");
    code.push_str(&format!(
        "  import.meta.hot.accept((_mod$) => _hmrUpdate({module}, _mod$));\n"
    ));
    if !deps.is_empty() {
        let list = deps
            .iter()
            .map(|dependency| {
                serde_json::to_string(dependency).unwrap_or_else(|_| "\"\"".to_string())
            })
            .collect::<Vec<_>>()
            .join(", ");
        code.push_str(&format!(
            "  import.meta.hot.accept([{list}], (_mods) => _hmrInvalidate({module}, _mods));\n"
        ));
    }
    code.push_str("}\n");
    parse_statement(&code)
}

fn parse_statement(code: &str) -> Result<Stmt, String> {
    use swc_core::ecma::parser::{lexer::Lexer, EsSyntax, Parser, StringInput, Syntax};
    let source_map = SourceMap::default();
    let file = source_map.new_source_file(FileName::Anon.into(), code.to_string());
    let lexer = Lexer::new(
        Syntax::Es(EsSyntax::default()),
        EsVersion::EsNext,
        StringInput::from(&*file),
        None,
    );
    let mut parser = Parser::new_from(lexer);
    let module = parser
        .parse_module()
        .map_err(|error| format!("{error:?}"))?;
    for item in module.body {
        if let ModuleItem::Stmt(statement) = item {
            return Ok(statement);
        }
    }
    Err("HMR code did not produce a statement".to_string())
}

fn parse_module(
    source_map: &SourceMap,
    file: &std::sync::Arc<swc_core::common::SourceFile>,
    filename: &str,
    options: &Options,
) -> Result<Module, String> {
    use swc_core::ecma::parser::{lexer::Lexer, Parser, StringInput};
    let syntax = options.config.jsc.syntax.unwrap_or_else(|| {
        Syntax::Typescript(swc_core::ecma::parser::TsSyntax {
            tsx: is_jsx_capable_file(filename),
            decorators: true,
            ..Default::default()
        })
    });
    let lexer = Lexer::new(syntax, EsVersion::EsNext, StringInput::from(&**file), None);
    let mut parser = Parser::new_from(lexer);
    parser.parse_module().map_err(|error| {
        let span = error.span();
        let loc = source_map.lookup_char_pos(span.lo());
        format!(
            "[silent-transform] {}:{}:{}: ошибка разбора: {}",
            filename,
            loc.line,
            loc.col_display + 1,
            error.kind().msg()
        )
    })
}

/// `.js`/`.mjs`/`.cjs` тоже могут содержать JSX: Vite отдаёт их в pre-плагин,
/// а TSX-парсер SWC корректно разбирает обычный JavaScript.
fn is_jsx_capable_file(filename: &str) -> bool {
    [".tsx", ".jsx", ".js", ".mjs", ".cjs"]
        .iter()
        .any(|extension| filename.ends_with(extension))
}

struct NoopPass;

impl swc_core::ecma::ast::Pass for NoopPass {
    fn process(&mut self, _program: &mut Program) {}
}
