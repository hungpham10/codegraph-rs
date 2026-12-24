//! Module roles: which implementation serves each graph feature.
//!
//! A feature (`codegraph`, `docgraph`, `bingraph`) binds one module per role it
//! uses: storage, extractor, and — for the code graph only — flow, which in
//! turn binds a solver. Built-in ids are usable without declaring a module;
//! `[modules.<id>]` in `config.toml` adds an extension or overrides settings.
//!
//! This module is the vocabulary only. Loading a dynlib and constructing the
//! backend happen in `codegraph-graph` and the extension host; keeping the
//! types here lets config, graph and the CLI agree on one plan.

use std::collections::BTreeMap;

use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

/// What a module provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleKind {
    Storage,
    Extractor,
    Flow,
    Solver,
    /// A feature that does not own a dataset (lint, proof helpers, …).
    Feature,
    /// A tool enrichment module bound to a command/tool name rather than a graph
    /// role (grep, rg, find, sed, …). It never owns storage or extractor roles.
    Tool,
}

impl ModuleKind {
    pub const ALL: [ModuleKind; 6] = [
        ModuleKind::Storage,
        ModuleKind::Extractor,
        ModuleKind::Flow,
        ModuleKind::Solver,
        ModuleKind::Feature,
        ModuleKind::Tool,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ModuleKind::Storage => "storage",
            ModuleKind::Extractor => "extractor",
            ModuleKind::Flow => "flow",
            ModuleKind::Solver => "solver",
            ModuleKind::Feature => "feature",
            ModuleKind::Tool => "tool",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "storage" => Some(ModuleKind::Storage),
            "extractor" | "extract" => Some(ModuleKind::Extractor),
            "flow" => Some(ModuleKind::Flow),
            "solver" => Some(ModuleKind::Solver),
            "feature" => Some(ModuleKind::Feature),
            "tool" => Some(ModuleKind::Tool),
            _ => None,
        }
    }
}

/// The repository a storage handle serves.
///
/// Community opens one repository per process and the name defaults to the
/// root's directory name. Enterprise storage may fill `tenant` from its own
/// source; the host reads it back through `Storage::repository()` and passes the
/// enriched value to the other modules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryRef {
    /// Tenant identity, set by the storage module when it knows the mapping.
    #[serde(default)]
    pub tenant: Option<String>,
    /// Repository slug; defaults to the root's directory name.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub root: Option<Utf8PathBuf>,
    /// RDBMS partition key, when the backend uses one.
    #[serde(default)]
    pub repo_id: Option<u64>,
}

impl RepositoryRef {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            tenant: None,
            name: name.into(),
            root: None,
            repo_id: None,
        }
    }

    /// Derive the repository from a project root.
    pub fn from_root(root: &camino::Utf8Path) -> Self {
        Self {
            tenant: None,
            name: last_component(root.as_str()).to_string(),
            root: Some(root.to_path_buf()),
            repo_id: None,
        }
    }

    /// Derive from a DSN or filesystem path.
    ///
    /// A path under `<root>/.codegraph/` maps to `<root>`; anything else uses
    /// the last path component as the name so a handle is never anonymous.
    /// Both separators are accepted so a Windows dataset path resolves the same
    /// way as a Unix one.
    pub fn from_path(path: &str) -> Self {
        let stripped = path
            .strip_prefix("sqlite://")
            .or_else(|| path.strip_prefix("lmdb://"))
            .or_else(|| path.strip_prefix("file://"))
            .unwrap_or(path);
        let trimmed = stripped.trim_end_matches(['/', '\\']);
        if let Some(root) = codegraph_project_root(trimmed) {
            return Self::from_root(camino::Utf8Path::new(root));
        }
        let name = last_component(trimmed);
        Self {
            tenant: None,
            name: name.to_string(),
            root: None,
            repo_id: None,
        }
    }

    pub fn with_tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = Some(tenant.into());
        self
    }

    pub fn with_repo_id(mut self, repo_id: u64) -> Self {
        self.repo_id = Some(repo_id);
        self
    }
}

/// Which graph a plan belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphKind {
    Code,
    Docs,
    Binary,
}

impl GraphKind {
    pub const ALL: [GraphKind; 3] = [GraphKind::Code, GraphKind::Docs, GraphKind::Binary];

    pub fn as_str(self) -> &'static str {
        match self {
            GraphKind::Code => "codegraph",
            GraphKind::Docs => "docgraph",
            GraphKind::Binary => "bingraph",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "code" | "codegraph" => Some(GraphKind::Code),
            "docs" | "docgraph" | "document" => Some(GraphKind::Docs),
            "binary" | "bingraph" => Some(GraphKind::Binary),
            _ => None,
        }
    }
}

/// A dataset a module can be asked to open.
///
/// The code index, its name engine, the document graph and the binary graph are
/// separate datasets, so `open` runs once per dataset per repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dataset {
    Code,
    Names,
    Docs,
    Binary,
    Patterns,
}

impl Dataset {
    pub fn as_str(self) -> &'static str {
        match self {
            Dataset::Code => "code",
            Dataset::Names => "names",
            Dataset::Docs => "docs",
            Dataset::Binary => "binary",
            Dataset::Patterns => "patterns",
        }
    }

    /// Dataset that a graph's own storage serves.
    pub fn for_graph(graph: GraphKind) -> Self {
        match graph {
            GraphKind::Code => Dataset::Code,
            GraphKind::Docs => Dataset::Docs,
            GraphKind::Binary => Dataset::Binary,
        }
    }
}

/// Module-owned settings. CodeGraph never interprets these; each module reads
/// its own keys.
pub type Settings = BTreeMap<String, serde_json::Value>;

/// A declared module: built-in, dynlib, or a settings override for a built-in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModuleSpec {
    pub id: String,
    pub kind: ModuleKind,
    /// Disabled modules cannot be bound; the entry may stay for later.
    pub enabled: bool,
    /// `None` for a built-in.
    pub path: Option<Utf8PathBuf>,
    /// Roles this module needs, e.g. a flow module requires a solver.
    pub requires: Vec<ModuleKind>,
    /// Protocol version the config expects, checked when a dynlib loads.
    pub abi: Option<u32>,
    pub settings: Settings,
    /// True when the id is compiled into this binary.
    pub builtin: bool,
}

/// Which module serves one role, plus per-binding settings overrides.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ModuleBinding {
    /// `None` = the role's default module.
    pub module: Option<String>,
    #[serde(default)]
    pub settings: Settings,
}

impl ModuleBinding {
    pub fn with_module(module: impl Into<String>) -> Self {
        Self {
            module: Some(module.into()),
            settings: Settings::new(),
        }
    }
}

/// Flow binding: the analysis module plus the solver it depends on.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FlowBinding {
    /// `None` = the built-in flow module.
    pub module: Option<String>,
    /// `None` = `none`, i.e. no decision procedure.
    pub solver: Option<String>,
    #[serde(default)]
    pub settings: Settings,
}

impl FlowBinding {
    pub fn with_solver(solver: impl Into<String>) -> Self {
        Self {
            module: None,
            solver: Some(solver.into()),
            settings: Settings::new(),
        }
    }
}

/// Role bindings for one graph.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RoleBindings {
    #[serde(default)]
    pub storage: ModuleBinding,
    #[serde(default)]
    pub extractor: ModuleBinding,
    /// Present only for graphs that have flow analysis.
    #[serde(default)]
    pub flow: Option<FlowBinding>,
}

/// Resolved bindings for one graph, with defaults filled in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeaturePlan {
    pub graph: GraphKind,
    pub storage: ModuleBinding,
    pub extractor: ModuleBinding,
    /// `None` for graphs without flow.
    pub flow: Option<FlowBinding>,
}

/// What the running binary can provide. Kept explicit instead of reading
/// `cfg!` inside resolution so tests can exercise both builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities {
    /// The `z3` solver module is compiled in.
    pub solver_z3: bool,
    /// A dynlib host is compiled in, so `path = "…"` modules can load.
    pub dynamic_modules: bool,
}

/// Built-in module ids, per role.
pub mod builtin {
    use super::{GraphKind, ModuleKind};

    pub const STORAGE: &[&str] = &["sqlite", "lmdb", "redis", "postgres", "mysql", "memory"];
    pub const EXTRACTORS: &[&str] = &["tree-sitter", "docs", "binary"];
    pub const FLOW: &[&str] = &["symbolic"];
    pub const SOLVERS: &[&str] = &["none", "z3"];
    pub const TOOLS: &[&str] = &["grep", "rg", "find", "sed", "native-grep", "read"];

    pub fn ids(kind: ModuleKind) -> &'static [&'static str] {
        match kind {
            ModuleKind::Storage => STORAGE,
            ModuleKind::Extractor => EXTRACTORS,
            ModuleKind::Flow => FLOW,
            ModuleKind::Solver => SOLVERS,
            ModuleKind::Feature => &[],
            ModuleKind::Tool => TOOLS,
        }
    }

    pub fn is_builtin(kind: ModuleKind, id: &str) -> bool {
        ids(kind).contains(&id)
    }

    /// Default module for a role in a graph.
    pub fn default_for(kind: ModuleKind, graph: GraphKind) -> Option<&'static str> {
        match (kind, graph) {
            (ModuleKind::Storage, _) => Some("sqlite"),
            (ModuleKind::Extractor, GraphKind::Code) => Some("tree-sitter"),
            (ModuleKind::Extractor, GraphKind::Docs) => Some("docs"),
            (ModuleKind::Extractor, GraphKind::Binary) => Some("binary"),
            (ModuleKind::Flow, GraphKind::Code) => Some("symbolic"),
            (ModuleKind::Flow, _) => None,
            (ModuleKind::Solver, _) => Some("none"),
            (ModuleKind::Feature, _) => None,
            (ModuleKind::Tool, _) => None,
        }
    }
}

/// Resolve a graph's bindings into a plan, filling defaults and validating.
///
/// Errors are user-facing and name the offending module id.
pub fn resolve_plan(
    graph: GraphKind,
    bindings: &RoleBindings,
    modules: &BTreeMap<String, ModuleSpec>,
    capabilities: Capabilities,
) -> Result<FeaturePlan, String> {
    let storage = resolve_role(graph, ModuleKind::Storage, &bindings.storage, modules)?;
    let extractor = resolve_role(graph, ModuleKind::Extractor, &bindings.extractor, modules)?;

    let flow = match graph {
        GraphKind::Code => {
            let flow_binding = bindings.flow.clone().unwrap_or_default();
            let flow = resolve_role(graph, ModuleKind::Flow, &to_binding(&flow_binding), modules)?;
            let flow_id = flow.module.clone().unwrap_or_default();
            let solver_id = flow_binding
                .solver
                .clone()
                .unwrap_or_else(|| "none".to_string());
            let solver = resolve_solver(graph, &solver_id, modules, capabilities)?;
            if let Some(spec) = module_spec(modules, &flow) {
                if spec.requires.contains(&ModuleKind::Solver)
                    && solver.module.as_deref() == Some("none")
                {
                    return Err(format!(
                        "flow module `{flow_id}` requires a solver; bind one with \
                         `[codegraph.flow] solver = \"z3\"`"
                    ));
                }
            }
            Some(FlowBinding {
                module: Some(flow_id),
                solver: solver.module,
                settings: merge_settings(flow.settings, flow_binding.settings),
            })
        }
        GraphKind::Docs | GraphKind::Binary => {
            if bindings.flow.is_some() {
                return Err(format!(
                    "{} has no flow analysis; remove `flow` from its section",
                    graph.as_str()
                ));
            }
            None
        }
    };

    Ok(FeaturePlan {
        graph,
        storage,
        extractor,
        flow,
    })
}

fn to_binding(flow: &FlowBinding) -> ModuleBinding {
    ModuleBinding {
        module: flow.module.clone(),
        settings: flow.settings.clone(),
    }
}

fn module_spec<'a>(
    modules: &'a BTreeMap<String, ModuleSpec>,
    binding: &ModuleBinding,
) -> Option<&'a ModuleSpec> {
    binding.module.as_ref().and_then(|id| modules.get(id))
}

/// Fill an id, validate it against declared + built-in modules, and merge
/// binding settings over module settings.
fn resolve_role(
    graph: GraphKind,
    kind: ModuleKind,
    binding: &ModuleBinding,
    modules: &BTreeMap<String, ModuleSpec>,
) -> Result<ModuleBinding, String> {
    let id = match binding.module.clone() {
        Some(id) => id,
        None => builtin::default_for(kind, graph)
            .ok_or_else(|| format!("no default {} module for {}", kind.as_str(), graph.as_str()))?
            .to_string(),
    };

    let mut settings = Settings::new();
    if let Some(spec) = modules.get(&id) {
        if !spec.enabled {
            return Err(format!(
                "module `{id}` is disabled; remove `enabled = false` or bind another {} module",
                kind.as_str()
            ));
        }
        if spec.kind != kind {
            return Err(format!(
                "module `{id}` is declared as {} but is used as {}",
                spec.kind.as_str(),
                kind.as_str()
            ));
        }
        settings.extend(spec.settings.clone());
    } else if !builtin::is_builtin(kind, &id) {
        let mut known: Vec<String> = builtin::ids(kind).iter().map(|s| s.to_string()).collect();
        known.extend(
            modules
                .iter()
                .filter(|(_, spec)| spec.kind == kind)
                .map(|(id, _)| id.clone()),
        );
        known.sort();
        known.dedup();
        return Err(format!(
            "unknown {} module `{id}`; known modules: {}",
            kind.as_str(),
            known.join(", ")
        ));
    }
    settings.extend(binding.settings.clone());

    Ok(ModuleBinding {
        module: Some(id),
        settings,
    })
}

fn resolve_solver(
    graph: GraphKind,
    id: &str,
    modules: &BTreeMap<String, ModuleSpec>,
    capabilities: Capabilities,
) -> Result<ModuleBinding, String> {
    let binding = ModuleBinding::with_module(id);
    let resolved = resolve_role(graph, ModuleKind::Solver, &binding, modules)?;
    let id = resolved.module.clone().unwrap_or_else(|| "none".into());
    match id.as_str() {
        "none" => Ok(ModuleBinding::with_module("none")),
        "z3" if !capabilities.solver_z3 => Err(
            "solver `z3` is not compiled into this binary; rebuild with \
             `--features solver-z3` or set `[codegraph.flow] solver = \"none\"`"
                .to_string(),
        ),
        "z3" => Ok(resolved),
        _ => Ok(resolved),
    }
}

fn merge_settings(base: Settings, overlay: Settings) -> Settings {
    let mut merged = base;
    merged.extend(overlay);
    merged
}

/// Last path component, treating both separators as separators on every OS.
fn last_component(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

/// Project root for a path inside `<root>/.codegraph/…`, on either separator.
fn codegraph_project_root(path: &str) -> Option<&str> {
    const DIR: &str = ".codegraph";
    for (index, _) in path.match_indices(DIR) {
        let before = &path[..index];
        let after = &path[index + DIR.len()..];
        let before_is_separator = before.ends_with(['/', '\\']);
        let after_is_separator = after.is_empty() || after.starts_with(['/', '\\']);
        if !before_is_separator || !after_is_separator {
            continue;
        }
        let root = before.trim_end_matches(['/', '\\']);
        if !root.is_empty() {
            return Some(root);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_kind_tool_round_trips() {
        assert_eq!(ModuleKind::Tool.as_str(), "tool");
        assert_eq!(ModuleKind::parse("tool"), Some(ModuleKind::Tool));
        assert!(ModuleKind::ALL.contains(&ModuleKind::Tool));
        assert!(builtin::ids(ModuleKind::Tool).contains(&"grep"));
        assert_eq!(
            builtin::default_for(ModuleKind::Tool, GraphKind::Code),
            None
        );
    }

    #[test]
    fn resolve_plan_ignores_tool_modules() {
        let mut modules = BTreeMap::new();
        modules.insert(
            "grep".to_string(),
            ModuleSpec {
                id: "grep".to_string(),
                kind: ModuleKind::Tool,
                enabled: true,
                path: None,
                requires: Vec::new(),
                abi: None,
                settings: Default::default(),
                builtin: true,
            },
        );
        let bindings = RoleBindings {
            storage: ModuleBinding::default(),
            extractor: ModuleBinding::default(),
            flow: None,
        };
        let plan = resolve_plan(
            GraphKind::Code,
            &bindings,
            &modules,
            Capabilities {
                solver_z3: false,
                dynamic_modules: false,
            },
        )
        .unwrap();
        assert_eq!(plan.storage.module.as_deref(), Some("sqlite"));
        assert_eq!(plan.extractor.module.as_deref(), Some("tree-sitter"));
        assert_eq!(
            plan.flow.map(|f| f.module),
            Some(Some("symbolic".to_string()))
        );
    }

    #[test]
    fn repository_from_project_root() {
        let repo = RepositoryRef::from_root(camino::Utf8Path::new("/srv/acme/api"));
        assert_eq!(repo.name, "api");
        assert_eq!(
            repo.root.as_deref(),
            Some(camino::Utf8Path::new("/srv/acme/api"))
        );
        assert_eq!(repo.tenant, None);
    }

    #[test]
    fn repository_from_dataset_path_uses_the_project_root() {
        let repo = RepositoryRef::from_path("sqlite:///srv/acme/.codegraph/db.sqlite");
        assert_eq!(repo.name, "acme");
        assert_eq!(
            repo.root.as_deref(),
            Some(camino::Utf8Path::new("/srv/acme"))
        );

        let lmdb = RepositoryRef::from_path("lmdb:///srv/acme/.codegraph/docs.lmdb");
        assert_eq!(lmdb.name, "acme");
    }

    #[test]
    fn repository_from_windows_dataset_path() {
        let repo = RepositoryRef::from_path(r"C:\Users\me\repo\.codegraph\db.sqlite");
        assert_eq!(repo.name, "repo");
        assert_eq!(
            repo.root.as_deref(),
            Some(camino::Utf8Path::new(r"C:\Users\me\repo"))
        );
    }

    #[test]
    fn repository_tolerates_mixed_separators() {
        let repo = RepositoryRef::from_path(r"C:\Users\me\repo/.codegraph\db.sqlite");
        assert_eq!(repo.name, "repo");
        assert_eq!(
            repo.root.as_deref(),
            Some(camino::Utf8Path::new(r"C:\Users\me\repo"))
        );
    }

    #[test]
    fn repository_falls_back_to_the_last_component() {
        assert_eq!(
            RepositoryRef::from_path("/tmp/scratch.db").name,
            "scratch.db"
        );
        assert_eq!(RepositoryRef::from_path("redis://cache:6379/3").name, "3");
    }

    #[test]
    fn repository_carries_tenant_and_partition() {
        let repo = RepositoryRef::new("api")
            .with_tenant("acme")
            .with_repo_id(7);
        assert_eq!(repo.tenant.as_deref(), Some("acme"));
        assert_eq!(repo.repo_id, Some(7));
    }
}
