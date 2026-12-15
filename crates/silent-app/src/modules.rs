use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use crate::app::App;
use crate::di::DiError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryBoundary {
    name: String,
    entity: Option<String>,
    keys: Vec<String>,
    cacheable: bool,
}

impl RepositoryBoundary {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            entity: None,
            keys: Vec::new(),
            cacheable: false,
        }
    }

    pub fn with_entity(mut self, entity: impl Into<String>) -> Self {
        self.entity = Some(entity.into());
        self
    }

    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.keys.push(key.into());
        self
    }

    pub fn with_keys<I, S>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.keys.extend(keys.into_iter().map(Into::into));
        self
    }

    pub fn with_cacheable(mut self, cacheable: bool) -> Self {
        self.cacheable = cacheable;
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn entity(&self) -> Option<&str> {
        self.entity.as_deref()
    }

    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    pub fn is_cacheable(&self) -> bool {
        self.cacheable
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleSpec {
    name: String,
    dependencies: Vec<String>,
    bounded_context: Option<String>,
    version: Option<String>,
    description: Option<String>,
    repositories: Vec<RepositoryBoundary>,
}

impl ModuleSpec {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            dependencies: Vec::new(),
            bounded_context: None,
            version: None,
            description: None,
            repositories: Vec::new(),
        }
    }

    pub fn with_dependencies<I, S>(mut self, dependencies: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.dependencies = dependencies.into_iter().map(Into::into).collect();
        self
    }

    pub fn depends_on(mut self, dependency: impl Into<String>) -> Self {
        self.dependencies.push(dependency.into());
        self
    }

    pub fn with_bounded_context(mut self, context: impl Into<String>) -> Self {
        self.bounded_context = Some(context.into());
        self
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_repository(mut self, repository: RepositoryBoundary) -> Self {
        self.repositories.push(repository);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn dependencies(&self) -> &[String] {
        &self.dependencies
    }

    pub fn bounded_context(&self) -> Option<&str> {
        self.bounded_context.as_deref()
    }

    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn repositories(&self) -> &[RepositoryBoundary] {
        &self.repositories
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleError {
    InvalidName(String),
    DuplicateName(String),
    SelfDependency(String),
    MissingDependency { module: String, dependency: String },
    Cycle(Vec<String>),
    Injection { module: String, error: DiError },
    Registration { module: String, message: String },
}

impl ModuleError {
    pub fn injection(module: impl Into<String>, error: DiError) -> Self {
        Self::Injection {
            module: module.into(),
            error,
        }
    }

    pub fn registration(module: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Registration {
            module: module.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for ModuleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => write!(formatter, "module name `{name}` is invalid"),
            Self::DuplicateName(name) => write!(formatter, "module `{name}` is already registered"),
            Self::SelfDependency(name) => write!(formatter, "module `{name}` depends on itself"),
            Self::MissingDependency { module, dependency } => {
                write!(
                    formatter,
                    "module `{module}` depends on unknown module `{dependency}`"
                )
            }
            Self::Cycle(modules) => {
                write!(
                    formatter,
                    "module dependency cycle detected: {}",
                    modules.join(", ")
                )
            }
            Self::Injection { module, error } => {
                write!(
                    formatter,
                    "module `{module}` failed to inject dependency: {error}"
                )
            }
            Self::Registration { module, message } => {
                write!(formatter, "module `{module}` failed to register: {message}")
            }
        }
    }
}

impl std::error::Error for ModuleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Injection { error, .. } => Some(error),
            _ => None,
        }
    }
}

pub trait Module: Send + Sync + 'static {
    fn name(&self) -> &str;

    fn dependencies(&self) -> &[&str] {
        &[]
    }

    fn bounded_context(&self) -> Option<&str> {
        None
    }

    fn version(&self) -> Option<&str> {
        None
    }

    fn description(&self) -> Option<&str> {
        None
    }

    fn repositories(&self) -> &[RepositoryBoundary] {
        &[]
    }

    fn register(&self, app: App) -> Result<App, ModuleError>;
}

#[derive(Clone, Default)]
pub struct ModuleCatalog {
    modules: Vec<Arc<dyn Module>>,
}

impl ModuleCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add<M: Module>(&mut self, module: M) -> Result<(), ModuleError> {
        let name = module.name();
        if name.trim().is_empty() {
            return Err(ModuleError::InvalidName(name.to_owned()));
        }
        if self.modules.iter().any(|existing| existing.name() == name) {
            return Err(ModuleError::DuplicateName(name.to_owned()));
        }
        if module.dependencies().contains(&name) {
            return Err(ModuleError::SelfDependency(name.to_owned()));
        }
        self.modules.push(Arc::new(module));
        Ok(())
    }

    pub fn with_module<M: Module>(mut self, module: M) -> Result<Self, ModuleError> {
        self.add(module)?;
        Ok(self)
    }

    pub fn len(&self) -> usize {
        self.modules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.modules.iter().any(|module| module.name() == name)
    }

    pub fn specs(&self) -> Vec<ModuleSpec> {
        self.modules
            .iter()
            .map(|module| describe(module.as_ref()))
            .collect()
    }

    pub fn spec(&self, name: &str) -> Option<ModuleSpec> {
        self.modules
            .iter()
            .find(|module| module.name() == name)
            .map(|module| describe(module.as_ref()))
    }

    pub fn resolve(&self) -> Result<Vec<String>, ModuleError> {
        let mut index_by_name: HashMap<&str, usize> = HashMap::with_capacity(self.modules.len());
        for (index, module) in self.modules.iter().enumerate() {
            let name = module.name();
            if name.trim().is_empty() {
                return Err(ModuleError::InvalidName(name.to_owned()));
            }
            if index_by_name.insert(name, index).is_some() {
                return Err(ModuleError::DuplicateName(name.to_owned()));
            }
        }

        let count = self.modules.len();
        let mut indegree = vec![0usize; count];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); count];

        for (index, module) in self.modules.iter().enumerate() {
            let mut unique: BTreeSet<&str> = BTreeSet::new();
            for dependency in module.dependencies() {
                if *dependency == module.name() {
                    return Err(ModuleError::SelfDependency(module.name().to_owned()));
                }
                if !unique.insert(dependency) {
                    continue;
                }
                let Some(&dependency_index) = index_by_name.get(dependency) else {
                    return Err(ModuleError::MissingDependency {
                        module: module.name().to_owned(),
                        dependency: (*dependency).to_owned(),
                    });
                };
                dependents[dependency_index].push(index);
            }
            indegree[index] = unique.len();
        }

        let mut ready: BTreeSet<&str> = BTreeSet::new();
        for (index, module) in self.modules.iter().enumerate() {
            if indegree[index] == 0 {
                ready.insert(module.name());
            }
        }

        let mut order = Vec::with_capacity(count);
        while let Some(name) = ready.iter().next().copied() {
            ready.remove(name);
            order.push(name.to_owned());
            let Some(&index) = index_by_name.get(name) else {
                continue;
            };
            for &dependent in &dependents[index] {
                indegree[dependent] -= 1;
                if indegree[dependent] == 0 {
                    ready.insert(self.modules[dependent].name());
                }
            }
        }

        if order.len() != count {
            let cycle = self
                .modules
                .iter()
                .enumerate()
                .filter(|(index, _)| indegree[*index] > 0)
                .map(|(_, module)| module.name().to_owned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            return Err(ModuleError::Cycle(cycle));
        }

        Ok(order)
    }

    pub fn apply(&self, app: App) -> Result<App, ModuleError> {
        let order = self.resolve()?;
        let mut by_name: HashMap<&str, &Arc<dyn Module>> =
            HashMap::with_capacity(self.modules.len());
        for module in &self.modules {
            by_name.insert(module.name(), module);
        }
        let mut app = app;
        for name in order {
            let Some(module) = by_name.get(name.as_str()).copied() else {
                return Err(ModuleError::MissingDependency {
                    module: name.clone(),
                    dependency: name,
                });
            };
            app = module.register(app)?;
        }
        Ok(app)
    }
}

impl fmt::Debug for ModuleCatalog {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = self
            .modules
            .iter()
            .map(|module| module.name())
            .collect::<Vec<_>>();
        formatter
            .debug_struct("ModuleCatalog")
            .field("modules", &names)
            .finish()
    }
}

fn describe(module: &dyn Module) -> ModuleSpec {
    let mut spec =
        ModuleSpec::new(module.name()).with_dependencies(module.dependencies().iter().copied());
    if let Some(context) = module.bounded_context() {
        spec = spec.with_bounded_context(context);
    }
    if let Some(version) = module.version() {
        spec = spec.with_version(version);
    }
    if let Some(description) = module.description() {
        spec = spec.with_description(description);
    }
    for repository in module.repositories() {
        spec = spec.with_repository(repository.clone());
    }
    spec
}
