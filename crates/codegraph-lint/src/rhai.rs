//! Rhai rule engine: load rule scripts, build configured instances, run them.
//!
//! Every lint rule is a rhai script. Builtin scripts ship inside the
//! binary (see [`builtin_scripts`]); custom scripts live in rule dirs
//! (default `.codegraph/rules/`) and override builtins of the same id. A script
//! only runs when an `[[rhai.rule]]` entry in the policy references it, and the
//! entry's `params` are injected as the script's `params` map (template
//! pattern).
//!
//! A script may define up to five hooks:
//! - `check(sym)` — for any symbol (function, method, class, variable, ...).
//! - `check_ident(sym)` — variables and parameters only (identifier policy).
//! - `check_calls(sym, callees, callers)` — functions/methods only; `callees`
//!   and `callers` are arrays of `{ name, file }` maps.
//! - `check_flow(sym, markers)` — functions/methods only; `markers` is the
//!   ordered flow as an array of lowercase marker names (`"loop"`, `"if_true"`,
//!   ...).
//! - `describe(params)` — optional; produces the human line for `codegraph lint guide`.
//!
//! A hook returns `false`/`()` to pass, a `string` for a default violation, or
//! a `{ message, hint, severity }` map for a full one. `const ADVICE` (set at
//! rule-definition time) documents the rule for the LLM guide.

use codegraph_core::{marker_name, Symbol, SymbolKind};
use codegraph_graph::GraphIndex;
use rhai::{Array, Dynamic, Engine, Map, Scope, AST};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::engine::{collect_symbols, rel_path, CheckScope, Violation};
use crate::glob::GlobSet;
use crate::policy::{Policy, Severity};

const CHECK: &str = "check";
const CHECK_CALLS: &str = "check_calls";
const CHECK_FLOW: &str = "check_flow";
const CHECK_DIR: &str = "check_dir";
const CHECK_IDENT: &str = "check_ident";
const DESCRIBE: &str = "describe";

/// Symbol kinds handed to `check` (code-like decls; parameters, modules, files
/// and config are excluded as noise).
pub const RULE_SYMBOL_KINDS: &[SymbolKind] = &[
    SymbolKind::Function,
    SymbolKind::Method,
    SymbolKind::Class,
    SymbolKind::Interface,
    SymbolKind::Enum,
    SymbolKind::Module,
    SymbolKind::Variable,
    SymbolKind::Constant,
    SymbolKind::Field,
];

/// Symbol kinds for `check_calls` / `check_flow` (only symbols with a call graph).
pub(crate) const FN_KINDS: &[SymbolKind] = &[SymbolKind::Function, SymbolKind::Method];

#[derive(Default, Clone, Copy)]
struct HookSet {
    check: bool,
    check_calls: bool,
    check_flow: bool,
    check_dir: bool,
    /// Runs for variable and parameter symbols only.
    check_ident: bool,
    describe: bool,
}

/// A compiled rule script (by id).
pub struct RhaiRule {
    ast: AST,
    hooks: HookSet,
    /// `const ADVICE` captured at load.
    advice: String,
}

/// One enabled, configured rule: a compiled script + the policy entry's params,
/// scoping and severity.
pub struct RuleInstance {
    pub rule_id: String,
    pub use_script: String,
    pub advice: String,
    params: Map,
    paths: GlobSet,
    exclude: GlobSet,
    pub severity: Option<Severity>,
    hooks: HookSet,
}

/// Loaded set of rule scripts (builtins + user dirs) sharing one engine with
/// the `glob` / `regex_match` helper functions registered.
pub struct RhaiRuleLib {
    engine: Engine,
    rules: HashMap<String, RhaiRule>,
}

impl RhaiRuleLib {
    /// Load builtin scripts plus every `*.rhai` under `dirs` (relative to
    /// `root`); a user script overrides a builtin of the same id. A script that
    /// fails to compile aborts the whole lint — a silently inactive rule is a
    /// security hole, not a warning.
    pub fn load(root: &Path, dirs: &[String]) -> anyhow::Result<Self> {
        let engine = build_engine();
        let mut rules: HashMap<String, RhaiRule> = HashMap::new();
        let mut errors: Vec<String> = Vec::new();

        for (id, src) in builtin_scripts() {
            match compile_rule(&engine, id, src) {
                Ok(r) => {
                    rules.insert(id.to_string(), r);
                }
                Err(e) => errors.push(format!("builtin rule `{id}`: {e}")),
            }
        }
        for dir in dirs {
            let abs = if Path::new(dir).is_absolute() {
                PathBuf::from(dir)
            } else {
                root.join(dir)
            };
            let Ok(entries) = std::fs::read_dir(&abs) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|x| x.to_str()) != Some("rhai") {
                    continue;
                }
                let Some(id) = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
                else {
                    continue;
                };
                let Ok(src) = std::fs::read_to_string(&path) else {
                    continue;
                };
                match compile_rule(&engine, &id, &src) {
                    Ok(r) => {
                        rules.insert(id.clone(), r);
                    }
                    Err(e) => errors.push(format!("{}: {e}", path.display())),
                }
            }
        }

        if !errors.is_empty() {
            anyhow::bail!("failed to compile rule script(s):\n{}", errors.join("\n"));
        }
        Ok(RhaiRuleLib { engine, rules })
    }

    /// Build the enabled instances from the policy. Entries whose `use` does
    /// not resolve to a loaded script are reported loudly (not silently) so a
    /// typo'd security rule cannot hide.
    pub fn instances(&self, policy: &Policy) -> Vec<RuleInstance> {
        let mut out = Vec::new();
        for e in &policy.rhai.rules {
            if e.use_script.is_empty() {
                eprintln!("codegraph lint: warning: [[rhai.rule]] with empty `use` — skipped");
                continue;
            }
            match self.rules.get(&e.use_script) {
                None => eprintln!(
                    "codegraph lint: warning: [[rhai.rule]] use = \"{}\" — no such rule in rule dirs; skipped",
                    e.use_script
                ),
                Some(r) => {
                    let params = e.params.as_ref().map(toml_to_map).unwrap_or_default();
                    out.push(RuleInstance {
                        rule_id: e.id.clone().unwrap_or_else(|| e.use_script.clone()),
                        use_script: e.use_script.clone(),
                        advice: r.advice.clone(),
                        params,
                        paths: GlobSet::new(&e.paths),
                        exclude: GlobSet::new(&e.exclude),
                        severity: e.severity,
                        hooks: r.hooks,
                    });
                }
            }
        }
        out
    }

    /// Human-facing description for `codegraph lint guide` (from `describe(params)`),
    /// if the script defines one; `None` falls back to `advice`.
    pub fn describe(&self, inst: &RuleInstance) -> Option<String> {
        if !inst.hooks.describe {
            return None;
        }
        let mut scope = Scope::new();
        self.engine
            .call_fn::<String>(
                &mut scope,
                &self.rules[&inst.use_script].ast,
                DESCRIBE,
                (inst.params.clone(),),
            )
            .ok()
    }

    /// Evaluate `instance`'s `hook` with `args` (each arg is a `Dynamic`).
    /// Returns `None` to pass (or on a runtime error, reported to stderr);
    /// otherwise the returned value the script flagged with.
    pub(crate) fn invoke(
        &self,
        inst: &RuleInstance,
        hook: &str,
        label: &str,
        args: impl rhai::FuncArgs,
    ) -> Option<Dynamic> {
        let mut scope = Scope::new();
        scope.push_constant("params", inst.params.clone());
        match self.engine.call_fn::<Dynamic>(
            &mut scope,
            &self.rules[&inst.use_script].ast,
            hook,
            args,
        ) {
            Ok(d) => {
                if d.is_unit() || matches!(d.clone().try_cast::<bool>(), Some(false)) {
                    None
                } else {
                    Some(d)
                }
            }
            Err(e) => {
                eprintln!(
                    "codegraph lint: warning: rule `{}` failed on `{}`: {e}",
                    inst.rule_id, label
                );
                None
            }
        }
    }
}

// ==================== Engine + helpers ====================

fn build_engine() -> Engine {
    let mut engine = Engine::new();
    // Map literals use rhai's `#{ ... }` syntax; keep expression nesting unlimited
    // so realistic rule bodies (long string concatenations, nested `if`) compile.
    engine.set_max_expr_depths(0, 0);
    engine.register_fn("glob", glob_match);
    engine.register_fn("regex_match", regex_match);
    engine
}

thread_local! {
    static RX: RefCell<HashMap<String, Option<regex::Regex>>> = RefCell::new(HashMap::new());
}

/// `regex_match(pattern, text)` — cached per pattern.
fn regex_match(pattern: &str, text: &str) -> bool {
    RX.with(|c| {
        let mut cache = c.borrow_mut();
        let re = cache
            .entry(pattern.to_string())
            .or_insert_with(|| regex::Regex::new(pattern).ok());
        re.as_ref().map(|r| r.is_match(text)).unwrap_or(false)
    })
}

/// `glob(pattern, text)` — glob match (wraps the crate `glob` helper).
fn glob_match(pattern: &str, text: &str) -> bool {
    crate::glob::glob_matches(pattern, text)
}

fn compile_rule(engine: &Engine, _id: &str, src: &str) -> anyhow::Result<RhaiRule> {
    let ast = engine.compile(src).map_err(|e| anyhow::anyhow!("{e}"))?;
    // Run top-level statements so `const ADVICE` is defined in the scope;
    // function definitions are collected into the AST library regardless.
    let mut scope = Scope::new();
    engine
        .run_ast_with_scope(&mut scope, &ast)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let advice = scope
        .get("ADVICE")
        .and_then(|d| d.clone().try_cast::<String>())
        .unwrap_or_default();
    let mut hooks = HookSet::default();
    for f in ast.iter_functions() {
        #[allow(clippy::borrow_deref_ref)]
        match &*f.name {
            CHECK => hooks.check = true,
            CHECK_CALLS => hooks.check_calls = true,
            CHECK_FLOW => hooks.check_flow = true,
            CHECK_DIR => hooks.check_dir = true,
            CHECK_IDENT => hooks.check_ident = true,
            DESCRIBE => hooks.describe = true,
            _ => {}
        }
    }
    Ok(RhaiRule { ast, hooks, advice })
}

// ==================== Symbol → rhai value conversion ====================

/// Heuristic used by layout/naming rules: a symbol is exported when its name
/// starts with an uppercase letter (Go, Rust, Java, C#).
fn is_exported(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

/// Base name of a type reference: strips pointer/reference markers, generic
/// arguments and a path prefix (`*pkg.Foo<T>` -> `Foo`).
fn base_type_name(raw: &str) -> &str {
    let t = raw.trim().trim_start_matches(['*', '&']).trim();
    let t = t.split('<').next().unwrap_or(t);
    let t = t.rsplit('.').next().unwrap_or(t);
    t.trim()
}

/// Where class-like symbols are declared, keyed by (directory, type name).
///
/// Lets a method rule ask where its receiver type is declared without a second
/// index query — the question "is this method on a type that exists only in a
/// test file" cannot be answered from the method symbol alone.
#[derive(Default)]
pub(crate) struct TypeDecls {
    by_key: HashMap<(String, String), Vec<String>>,
}

impl TypeDecls {
    fn from_symbols(symbols: &[Symbol], root: &Path) -> Self {
        let mut by_key: HashMap<(String, String), Vec<String>> = HashMap::new();
        for s in symbols {
            if !matches!(
                s.kind,
                SymbolKind::Class | SymbolKind::Interface | SymbolKind::Enum
            ) {
                continue;
            }
            let file = rel_path(&s.file, root);
            by_key
                .entry((parent_dir(&file), s.name.clone()))
                .or_default()
                .push(file);
        }
        Self { by_key }
    }

    /// Repo-relative file declaring `s`'s receiver type. Empty when the type is
    /// unknown or ambiguous within the directory.
    fn type_file(&self, s: &Symbol, root: &Path) -> String {
        let Some(raw) = s.type_name.as_deref() else {
            return String::new();
        };
        let ty = base_type_name(raw);
        if ty.is_empty() {
            return String::new();
        }
        let file = rel_path(&s.file, root);
        let Some(candidates) = self.by_key.get(&(parent_dir(&file), ty.to_string())) else {
            return String::new();
        };
        // Prefer a declaration in the method's own file, then a unique match.
        if candidates.contains(&file) {
            return file;
        }
        match candidates.as_slice() {
            [only] => only.clone(),
            _ => String::new(),
        }
    }
}

/// Contract declarations declared in `[proof] theory_files`.
///
/// Lets a rule ask "does this function have a spec" without parsing the theory
/// files itself. Empty when no theory files are configured, which callers treat
/// as "spec coverage is not being tracked" rather than "nothing is specified".
#[derive(Default)]
pub(crate) struct SpecDecls {
    decls: Vec<SpecDecl>,
    configured: bool,
}

struct SpecDecl {
    target: codegraph_proof::contract::ContractTarget,
    signature: Option<String>,
    summary: codegraph_proof::ContractSummary,
}

impl SpecDecls {
    fn load(root: &Path) -> Self {
        let Some(root) = camino::Utf8Path::from_path(root) else {
            return Self::default();
        };
        let files = codegraph_extract::ExtractConfig::load(root)
            .proof
            .theory_files;
        let Some(files) = files.filter(|f| !f.is_empty()) else {
            return Self::default();
        };
        let mut decls = Vec::new();
        for rel in &files {
            let path = root.join(rel);
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(parsed) = codegraph_proof::theory::parse_file(&source) {
                for c in parsed.contracts {
                    decls.push(SpecDecl {
                        target: c.target.clone(),
                        signature: c.signature.clone(),
                        summary: codegraph_proof::summarize(&c),
                    });
                }
            }
        }
        Self {
            decls,
            configured: true,
        }
    }

    fn matching(&self, s: &Symbol) -> Option<&SpecDecl> {
        self.decls.iter().find(|d| target_matches(d, s))
    }

    fn has_spec(&self, s: &Symbol) -> bool {
        self.matching(s).is_some()
    }

    fn summary(&self, s: &Symbol) -> Option<&codegraph_proof::ContractSummary> {
        self.matching(s).map(|d| &d.summary)
    }
}

/// Match a contract target against a symbol using the same identity rules as
/// `codegraph lint check --spec`: name, file anchor, module suffix, optional
/// owner type, optional `sig_key` overload selector.
fn target_matches(decl: &SpecDecl, s: &Symbol) -> bool {
    let path = &decl.target.path;
    if path.is_empty() || path.last().map(String::as_str) != Some(s.name.as_str()) {
        return false;
    }
    if let Some(file) = &decl.target.file {
        let rel = file.replace('\\', "/");
        if !s.file.ends_with(&rel) {
            return false;
        }
    }

    let module_prefix_match = |prefix: &[&str]| -> bool {
        s.module_path.as_deref().is_some_and(|mp| {
            let comps: Vec<&str> = mp.split("::").collect();
            comps.len() >= prefix.len() && comps[comps.len() - prefix.len()..] == prefix[..]
        }) || {
            let fm = file_module_path(&s.file);
            let comps: Vec<&str> = fm.split("::").collect();
            comps.len() >= prefix.len() && comps[comps.len() - prefix.len()..] == prefix[..]
        }
    };

    // Module-only: path[:-1] is the module prefix.
    let module_only: Vec<&str> = path[..path.len() - 1].iter().map(String::as_str).collect();
    let path_ok = if module_prefix_match(&module_only) {
        true
    } else if path.len() >= 3 {
        let module_prefix: Vec<&str> = path[..path.len() - 2].iter().map(String::as_str).collect();
        if !module_prefix_match(&module_prefix) {
            false
        } else {
            let owner = &path[path.len() - 2];
            s.type_name.as_deref() == Some(owner.as_str())
        }
    } else {
        false
    };
    if !path_ok {
        return false;
    }

    if let Some(sig) = &decl.signature {
        let want = sig.replace([' ', '\t', '\n', '\r'], "");
        let have = s.sig_key.as_deref().unwrap_or("");
        if want != have {
            return false;
        }
    }
    true
}

/// Đồ án module từ path file: `crates/codegraph-lint/src/rhai.rs` →
/// `codegraph_lint::rhai`.
fn file_module_path(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').collect();
    let mut parts: Vec<String> = Vec::new();
    for seg in segments.iter().rev() {
        if seg.is_empty()
            || *seg == "src"
            || *seg == "lib.rs"
            || *seg == "main.rs"
            || *seg == "mod.rs"
        {
            continue;
        }
        if parts.is_empty() {
            let name = seg.trim_end_matches(".rs").replace('-', "_");
            parts.push(name);
        } else {
            parts.push(seg.replace('-', "_"));
        }
    }
    parts.reverse();
    parts.join("::")
}

/// Build the `sym` map passed to `check` hooks. `pub(crate)` so tests can craft
/// synthetic symbols without a real index.
pub(crate) fn symbol_map(s: &Symbol, root: &Path) -> Map {
    let mut m = Map::new();
    m.insert("name".into(), Dynamic::from(s.name.clone()));
    m.insert("kind".into(), Dynamic::from(s.kind.as_str().to_string()));
    m.insert("scope".into(), Dynamic::from(s.scope.as_str().to_string()));
    m.insert("file".into(), Dynamic::from(rel_path(&s.file, root)));
    m.insert("line".into(), Dynamic::from(s.line as i64));
    m.insert("end_line".into(), Dynamic::from(s.end_line as i64));
    m.insert(
        "signature".into(),
        Dynamic::from(s.signature.clone().unwrap_or_default()),
    );
    m.insert(
        "doc".into(),
        Dynamic::from(s.doc.clone().unwrap_or_default()),
    );
    m.insert("language".into(), Dynamic::from(s.language.clone()));
    m.insert("exported".into(), Dynamic::from(is_exported(&s.name)));
    // Receiver/owner type for methods (Go `func (f *File) Write` -> "File"), so
    // rules can target methods on specific types. Empty when unavailable.
    m.insert(
        "type_name".into(),
        Dynamic::from(s.type_name.clone().unwrap_or_default()),
    );
    let anns: Array = s
        .annotations
        .iter()
        .map(|a| {
            let mut am = Map::new();
            am.insert("name".into(), Dynamic::from(a.name.clone()));
            am.insert("line".into(), Dynamic::from(a.line as i64));
            Dynamic::from(am)
        })
        .collect();
    m.insert("annotations".into(), Dynamic::from(anns));
    m
}

/// As `symbol_map`, plus fields only the engine can answer:
/// `type_file` (where a method's receiver type is declared), `has_spec`
/// (whether a contract names the symbol, when theory files are configured),
/// `param_count` (non-self parameter count), and `has_loop` (whether the chain
/// has a LOOP marker).
fn symbol_map_in(
    s: &Symbol,
    root: &Path,
    decls: &TypeDecls,
    specs: &SpecDecls,
    param_count: usize,
    has_loop: bool,
) -> Map {
    let mut m = symbol_map(s, root);
    if matches!(s.kind, SymbolKind::Method) {
        m.insert("type_file".into(), Dynamic::from(decls.type_file(s, root)));
    }
    if specs.configured && matches!(s.kind, SymbolKind::Function | SymbolKind::Method) {
        m.insert("has_spec".into(), Dynamic::from(specs.has_spec(s)));
        if let Some(summary) = specs.summary(s) {
            m.insert("spec_clauses".into(), Dynamic::from(summary.clauses as i64));
            m.insert(
                "spec_requires".into(),
                Dynamic::from(summary.requires as i64),
            );
            m.insert("spec_ensures".into(), Dynamic::from(summary.ensures as i64));
            m.insert(
                "spec_invariants".into(),
                Dynamic::from(summary.invariants as i64),
            );
            m.insert("spec_all_true".into(), Dynamic::from(summary.all_true));
            m.insert("spec_tautology".into(), Dynamic::from(summary.tautology));
            m.insert(
                "spec_contradictory".into(),
                Dynamic::from(summary.contradictory_requires),
            );
            m.insert(
                "spec_coverage_only".into(),
                Dynamic::from(summary.coverage_only),
            );
        }
        m.insert("param_count".into(), Dynamic::from(param_count as i64));
        m.insert("has_loop".into(), Dynamic::from(has_loop));
    }
    m
}

fn callee_maps(callees: &[Symbol], root: &Path) -> Array {
    callees
        .iter()
        .map(|c| {
            let mut m = Map::new();
            m.insert("name".into(), Dynamic::from(c.name.clone()));
            m.insert("file".into(), Dynamic::from(rel_path(&c.file, root)));
            Dynamic::from(m)
        })
        .collect()
}

/// Lowercase marker names from a flow chain — the `markers` array passed to
/// `check_flow`.
fn marker_names(chain: &[u64]) -> Array {
    chain
        .iter()
        .filter_map(|&id| marker_name(id).map(|n| Dynamic::from(n.to_lowercase())))
        .collect()
}

// ==================== Result interpretation ====================

/// A rule's answer for one candidate. `file`/`line`/`symbol` let a rule point
/// the violation somewhere more specific than the candidate itself (directory
/// rules use it to blame the file that contains the offending symbol).
struct Outcome {
    message: String,
    hint: String,
    severity: Option<Severity>,
    file: Option<String>,
    line: Option<u32>,
    symbol: Option<String>,
}

/// Interpret a flagged value into an [`Outcome`].
fn interpret_result(d: &Dynamic, sym_name: &str, rule_id: &str) -> Outcome {
    if let Some(s) = d.clone().try_cast::<String>() {
        return Outcome {
            message: s,
            hint: default_hint(sym_name, rule_id),
            severity: None,
            file: None,
            line: None,
            symbol: None,
        };
    }
    if let Some(m) = d.clone().try_cast::<Map>() {
        let msg = map_str(&m, "message");
        let hint = map_str(&m, "hint");
        let sev = m
            .get("severity")
            .and_then(|v| v.clone().try_cast::<String>())
            .and_then(|s| Severity::parse_label(&s));
        return Outcome {
            message: if msg.is_empty() {
                format!("rule `{rule_id}` flagged `{sym_name}`")
            } else {
                msg
            },
            hint: if hint.is_empty() {
                default_hint(sym_name, rule_id)
            } else {
                hint
            },
            severity: sev,
            file: m
                .get("file")
                .and_then(|v| v.clone().try_cast::<String>())
                .filter(|s| !s.is_empty()),
            line: m
                .get("line")
                .and_then(|v| v.clone().try_cast::<i64>())
                .and_then(|n| u32::try_from(n).ok()),
            symbol: m
                .get("symbol")
                .and_then(|v| v.clone().try_cast::<String>())
                .filter(|s| !s.is_empty()),
        };
    }
    Outcome {
        message: format!("rule `{rule_id}` flagged `{sym_name}`"),
        hint: default_hint(sym_name, rule_id),
        severity: None,
        file: None,
        line: None,
        symbol: None,
    }
}

fn default_hint(sym_name: &str, rule_id: &str) -> String {
    format!("adjust `{sym_name}` to satisfy rule `{rule_id}`")
}

fn map_str(m: &Map, k: &str) -> String {
    m.get(k)
        .and_then(|v| v.clone().try_cast::<String>())
        .unwrap_or_default()
}

// ==================== Run ====================

/// Evaluate every enabled rule instance over the repository and return the
/// violations. Returns an empty report (and no work) when the policy enables no
/// rules.
pub async fn run(
    index: &GraphIndex,
    scope: &CheckScope,
    policy: &Policy,
    root: &Path,
) -> anyhow::Result<Vec<Violation>> {
    if policy.rhai.rules.is_empty() {
        return Ok(Vec::new());
    }
    let lib = RhaiRuleLib::load(root, &policy.rhai.rule_dirs)?;
    let insts = lib.instances(policy);
    if insts.is_empty() {
        return Ok(Vec::new());
    }

    let needs_all = insts.iter().any(|i| i.hooks.check);
    let needs_calls = insts.iter().any(|i| i.hooks.check_calls);
    let needs_flow = insts.iter().any(|i| i.hooks.check_flow);
    let needs_dir = insts.iter().any(|i| i.hooks.check_dir);
    let needs_ident = insts.iter().any(|i| i.hooks.check_ident);

    let mut violations: Vec<Violation> = Vec::new();

    let all_symbols = collect_symbols(index, RULE_SYMBOL_KINDS, &CheckScope::All, root);
    // Declaring files for class-like symbols, so a method rule can tell whether
    // its receiver type lives only in a test file.
    let type_decls = TypeDecls::from_symbols(&all_symbols, root);
    // Contract names from `[proof] theory_files`, so a rule can require one.
    let specs = SpecDecls::load(root);

    if needs_all {
        for s in collect_symbols(index, RULE_SYMBOL_KINDS, scope, root) {
            let param_count = index
                .list_symbols_by_kind(SymbolKind::Parameter, 0, 0)
                .0
                .iter()
                .filter(|p| p.scope_id == s.id && p.name != "self")
                .count();
            let has_loop = index
                .flow(s.id)
                .await
                .is_ok_and(|f| f.chain.contains(&codegraph_core::MARKER_LOOP));
            let sym = symbol_map_in(&s, root, &type_decls, &specs, param_count, has_loop);
            for inst in &insts {
                if !inst.hooks.check || !in_scope(inst, &s, root) {
                    continue;
                }
                if let Some(d) = lib.invoke(inst, CHECK, &s.name, (sym.clone(),)) {
                    emit(&mut violations, inst, &s, root, policy, &d);
                }
            }
        }
    }

    if needs_calls || needs_flow {
        for s in collect_symbols(index, FN_KINDS, scope, root) {
            let param_count = index
                .list_symbols_by_kind(SymbolKind::Parameter, 0, 0)
                .0
                .iter()
                .filter(|p| p.scope_id == s.id && p.name != "self")
                .count();
            let has_loop = index
                .flow(s.id)
                .await
                .is_ok_and(|f| f.chain.contains(&codegraph_core::MARKER_LOOP));
            let mut callees: Option<Vec<Symbol>> = None;
            let mut callers: Option<Vec<Symbol>> = None;
            let mut markers: Option<Array> = None;
            for inst in &insts {
                if !in_scope(inst, &s, root) {
                    continue;
                }
                if inst.hooks.check_calls {
                    if callees.is_none() {
                        callees = Some(index.callees(s.id).await.unwrap_or_default());
                    }
                    if callers.is_none() {
                        callers = Some(index.callers(s.id, 1).await.unwrap_or_default());
                    }
                    let args = (
                        symbol_map_in(&s, root, &type_decls, &specs, param_count, has_loop),
                        callee_maps(callees.as_ref().unwrap(), root),
                        callee_maps(callers.as_ref().unwrap(), root),
                    );
                    if let Some(d) = lib.invoke(inst, CHECK_CALLS, &s.name, args) {
                        emit(&mut violations, inst, &s, root, policy, &d);
                    }
                }
                if inst.hooks.check_flow {
                    if markers.is_none() {
                        markers = Some(match index.flow(s.id).await {
                            Ok(f) => marker_names(&f.chain),
                            Err(_) => Vec::new(),
                        });
                    }
                    let args = (
                        symbol_map_in(&s, root, &type_decls, &specs, param_count, has_loop),
                        markers.clone().unwrap(),
                    );
                    if let Some(d) = lib.invoke(inst, CHECK_FLOW, &s.name, args) {
                        emit(&mut violations, inst, &s, root, policy, &d);
                    }
                }
            }
        }
    }

    if needs_ident {
        // Variable and parameter symbols carry their own source location, so a
        // rule can judge identifiers without re-parsing the file.
        for s in collect_symbols(
            index,
            &[SymbolKind::Variable, SymbolKind::Parameter],
            scope,
            root,
        ) {
            let sym = symbol_map(&s, root);
            for inst in &insts {
                if !inst.hooks.check_ident || !in_scope(inst, &s, root) {
                    continue;
                }
                if let Some(d) = lib.invoke(inst, CHECK_IDENT, &s.name, (sym.clone(),)) {
                    emit(&mut violations, inst, &s, root, policy, &d);
                }
            }
        }
    }

    if needs_dir {
        for (dir, files) in dir_context(index, scope, root, &type_decls, &specs) {
            let files_dyn: Dynamic = Dynamic::from(
                files
                    .iter()
                    .map(|m| Dynamic::from(m.clone()))
                    .collect::<Array>(),
            );
            for inst in &insts {
                if !inst.hooks.check_dir || !in_scope_dir(inst, &dir) {
                    continue;
                }
                if let Some(d) = lib.invoke(inst, CHECK_DIR, &dir, (dir.clone(), files_dyn.clone()))
                {
                    emit_dir(&mut violations, inst, &dir, &files, policy, &d);
                }
            }
        }
    }

    Ok(violations)
}

/// Group every file in the index by its directory and attach that file's
/// symbols, so `check_dir` rules can reason about a package as a whole.
///
/// Directories are only returned when `scope` selects at least one file in
/// them, but the file list handed to the rule always covers the whole
/// directory — otherwise a `--diff` run would report "missing test file" just
/// because the test file was not part of the diff.
fn dir_context(
    index: &GraphIndex,
    scope: &CheckScope,
    root: &Path,
    decls: &TypeDecls,
    specs: &SpecDecls,
) -> std::collections::BTreeMap<String, Vec<Map>> {
    use std::collections::{BTreeMap, HashMap, HashSet};

    let mut by_file: HashMap<String, Vec<codegraph_core::Symbol>> = HashMap::new();
    for s in collect_symbols(index, RULE_SYMBOL_KINDS, &CheckScope::All, root) {
        by_file.entry(rel_path(&s.file, root)).or_default().push(s);
    }
    let mut by_file_maps: HashMap<String, Array> = HashMap::new();
    for (rel, mut syms) in by_file {
        syms.sort_by(|a, b| (a.line, &a.name).cmp(&(b.line, &b.name)));
        by_file_maps.insert(
            rel,
            syms.iter()
                .map(|s| Dynamic::from(symbol_map_in(s, root, decls, specs, 0, false)))
                .collect(),
        );
    }

    let mut all: BTreeMap<String, Vec<Map>> = BTreeMap::new();
    let mut in_scope: HashSet<String> = HashSet::new();
    for f in index.files() {
        let rel = rel_path(&f.path, root);
        let dir = parent_dir(&rel);
        let mut m = Map::new();
        m.insert("path".into(), Dynamic::from(rel.clone()));
        m.insert("language".into(), Dynamic::from(f.language.clone()));
        m.insert(
            "symbols".into(),
            Dynamic::from(by_file_maps.get(&rel).cloned().unwrap_or_default()),
        );
        if file_in_scope(&rel, scope, root) {
            in_scope.insert(dir.clone());
        }
        all.entry(dir).or_default().push(m);
    }
    all.retain(|dir, _| in_scope.contains(dir));
    for files in all.values_mut() {
        files.sort_by_key(|m| {
            m.get("path")
                .and_then(|v| v.clone().try_cast::<String>())
                .unwrap_or_default()
        });
    }
    all
}

/// Repo-relative parent directory ("" for files at the root), always using `/`.
fn parent_dir(rel_file: &str) -> String {
    match rel_file.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

/// Whether a repo-relative file is selected by `scope`.
fn file_in_scope(rel: &str, scope: &CheckScope, root: &Path) -> bool {
    match scope {
        CheckScope::All => true,
        CheckScope::Paths(paths) => {
            let target = Path::new(root).join(rel);
            paths
                .iter()
                .any(|p| target.starts_with(Path::new(root).join(p)))
        }
        CheckScope::Diff(parsed) => parsed
            .files
            .iter()
            .any(|fd| fd.path.trim_start_matches("a/").trim_start_matches("b/") == rel),
    }
}

fn in_scope(inst: &RuleInstance, s: &Symbol, root: &Path) -> bool {
    let rel = rel_path(&s.file, root);
    if inst.exclude.matches(&rel) {
        return false;
    }
    inst.paths.is_empty() || inst.paths.matches(&rel)
}

fn emit(
    violations: &mut Vec<Violation>,
    inst: &RuleInstance,
    s: &Symbol,
    root: &Path,
    policy: &Policy,
    d: &Dynamic,
) {
    let out = interpret_result(d, &s.name, &inst.rule_id);
    let severity = out
        .severity
        .or(inst.severity)
        .unwrap_or_else(|| policy.severity_of(&inst.rule_id));
    violations.push(Violation {
        rule: inst.rule_id.clone(),
        severity,
        file: out.file.unwrap_or_else(|| rel_path(&s.file, root)),
        line: out.line.unwrap_or(s.line),
        symbol: out.symbol.unwrap_or_else(|| s.name.clone()),
        message: out.message,
        fix_hint: out.hint,
    });
}

/// Directory scoping: `paths`/`exclude` match the repo-relative directory.
/// Both the bare path and its trailing-slash form are tried so `pkgs/**`
/// behaves the same whether the pattern expects a file or a directory.
fn in_scope_dir(inst: &RuleInstance, dir: &str) -> bool {
    let slashed = format!("{dir}/");
    let hit = |set: &GlobSet| set.matches(dir) || set.matches(&slashed);
    if hit(&inst.exclude) {
        return false;
    }
    inst.paths.is_empty() || hit(&inst.paths)
}

/// Emit a directory-level violation: point at the directive's `file`/`line`
/// when the rule supplied one, else at the first file in the directory.
fn emit_dir(
    violations: &mut Vec<Violation>,
    inst: &RuleInstance,
    dir: &str,
    files: &[Map],
    policy: &Policy,
    d: &Dynamic,
) {
    let out = interpret_result(d, dir, &inst.rule_id);
    let first_file = files
        .first()
        .and_then(|m| m.get("path"))
        .and_then(|v| v.clone().try_cast::<String>())
        .unwrap_or_else(|| dir.to_string());
    let severity = out
        .severity
        .or(inst.severity)
        .unwrap_or_else(|| policy.severity_of(&inst.rule_id));
    violations.push(Violation {
        rule: inst.rule_id.clone(),
        severity,
        file: out.file.unwrap_or(first_file),
        line: out.line.unwrap_or(1),
        symbol: out.symbol.unwrap_or_else(|| dir.to_string()),
        message: out.message,
        fix_hint: out.hint,
    });
}

// ==================== toml::Value → rhai Map ====================

fn toml_to_map(v: &toml::Value) -> Map {
    let mut m = Map::new();
    if let Some(t) = v.as_table() {
        for (k, val) in t {
            m.insert(k.clone().into(), toml_to_dynamic(val));
        }
    }
    m
}

fn toml_to_dynamic(v: &toml::Value) -> Dynamic {
    match v {
        toml::Value::String(s) => Dynamic::from(s.clone()),
        toml::Value::Integer(i) => Dynamic::from(*i),
        toml::Value::Float(f) => Dynamic::from(*f),
        toml::Value::Boolean(b) => Dynamic::from(*b),
        toml::Value::Array(a) => Dynamic::from(a.iter().map(toml_to_dynamic).collect::<Array>()),
        toml::Value::Table(t) => Dynamic::from(toml_to_map_table(t)),
        _ => Dynamic::from(()),
    }
}

fn toml_to_map_table(t: &toml::map::Map<String, toml::Value>) -> Map {
    let mut m = Map::new();
    for (k, val) in t {
        m.insert(k.clone().into(), toml_to_dynamic(val));
    }
    m
}

// ==================== Builtin rule scripts ====================

/// Builtin rule scripts shipped in the binary (rule templates). A user script
/// with the same id overrides these. Ids equal the legacy rule ids so the
/// `[severity]` map and existing docs keep working.
pub fn builtin_scripts() -> &'static [(&'static str, &'static str)] {
    &[
        (
            crate::policy::RULE_MAX_LINES,
            include_str!("../rules_builtin/style.function.max_lines.rhai"),
        ),
        (
            crate::policy::RULE_MAX_PARAMS,
            include_str!("../rules_builtin/style.function.max_parameters.rhai"),
        ),
        (
            crate::policy::RULE_MAX_NESTING,
            include_str!("../rules_builtin/style.function.max_nesting.rhai"),
        ),
        (
            crate::policy::RULE_MAX_COMPLEXITY,
            include_str!("../rules_builtin/style.function.max_complexity.rhai"),
        ),
        (
            crate::policy::RULE_NAMING,
            include_str!("../rules_builtin/style.naming.rhai"),
        ),
        (
            crate::policy::RULE_NO_UNDERSCORE_PREFIX,
            include_str!("../rules_builtin/style.no_underscore_prefix.rhai"),
        ),
        (
            crate::policy::RULE_BOUNDARY,
            include_str!("../rules_builtin/architecture.boundary.rhai"),
        ),
        (
            crate::policy::RULE_MISSING_TEST,
            include_str!("../rules_builtin/testing.missing_test.rhai"),
        ),
        (
            crate::policy::RULE_MISSING_SPEC,
            include_str!("../rules_builtin/proof.missing_spec.rhai"),
        ),
        (
            crate::policy::RULE_VACUOUS_SPEC,
            include_str!("../rules_builtin/proof.vacuous_spec.rhai"),
        ),
        (
            crate::policy::RULE_DENY_CALL,
            include_str!("../rules_builtin/security.deny_call.rhai"),
        ),
        (
            crate::policy::RULE_DENY_SYMBOL,
            include_str!("../rules_builtin/security.deny_symbol.rhai"),
        ),
        (
            crate::policy::RULE_NO_PUBLIC_MODULE,
            include_str!("../rules_builtin/modules.no_public.rhai"),
        ),
    ]
}

#[allow(dead_code)]
fn _assert_path_exists() {
    // Compile-time guard that the builtin script files are reachable.
    const _: &str = include_str!("../rules_builtin/style.function.max_lines.rhai");
}

/// Test helper: build a minimal `RuleInstance` for a builtin script with params.
#[cfg(test)]
pub(crate) fn test_instance(use_script: &str, params: Map) -> RuleInstance {
    let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
    let r = lib.rules.get(use_script).expect("builtin script exists");
    RuleInstance {
        rule_id: use_script.to_string(),
        use_script: use_script.to_string(),
        advice: r.advice.clone(),
        params,
        paths: GlobSet::new(&[]),
        exclude: GlobSet::new(&[]),
        severity: None,
        hooks: r.hooks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{
        RULE_DENY_CALL, RULE_DENY_SYMBOL, RULE_MAX_LINES, RULE_MAX_PARAMS, RULE_NO_PUBLIC_MODULE,
        RULE_NO_UNDERSCORE_PREFIX,
    };
    use codegraph_core::ScopeLevel;

    fn fake_sym(name: &str, kind: SymbolKind, line: u32, end_line: u32, sig: &str) -> Symbol {
        fake_sym_typed(name, kind, line, end_line, sig, None)
    }

    /// As `fake_sym`, with an explicit receiver/owner type for method tests.
    fn fake_sym_typed(
        name: &str,
        kind: SymbolKind,
        line: u32,
        end_line: u32,
        sig: &str,
        type_name: Option<&str>,
    ) -> Symbol {
        Symbol {
            id: 0,
            name: name.to_string(),
            kind,
            scope: ScopeLevel::Global,
            scope_id: 0,
            type_ref: 0,
            type_name: type_name.map(str::to_string),
            file: "src/x.rs".to_string(),
            line,
            end_line,
            signature: Some(sig.to_string()),
            doc: None,
            annotations: vec![],
            language: "rust".to_string(),
            impl_trait: None,
            sig_key: None,
            module_path: None,
        }
    }

    fn param_map(entries: &[(&str, i64)]) -> Map {
        let mut m = Map::new();
        for (k, v) in entries {
            m.insert((*k).into(), Dynamic::from(*v));
        }
        m
    }

    fn arr(items: &[&str]) -> Array {
        items.iter().map(|s| Dynamic::from(s.to_string())).collect()
    }

    #[test]
    fn type_file_resolves_receiver_declaration() {
        let decl = |name: &str, file: &str| {
            let mut s = fake_sym(name, SymbolKind::Class, 1, 1, "");
            s.file = file.to_string();
            s
        };
        let method = |name: &str, file: &str, ty: &str| {
            let mut s = fake_sym_typed(name, SymbolKind::Method, 5, 6, "", Some(ty));
            s.file = file.to_string();
            s
        };

        let root = Path::new(".");
        let symbols = vec![
            decl("fakeConn", "pkgs/pool/fake_test.go"),
            decl("cursor", "pkgs/index/idx.go"),
            decl("Store", "pkgs/store/store.go"),
        ];
        let decls = TypeDecls::from_symbols(&symbols, root);

        // Declared in a test file → resolved, so the rule can exempt it.
        let m = method("Close", "pkgs/pool/fake_test.go", "fakeConn");
        assert_eq!(decls.type_file(&m, root), "pkgs/pool/fake_test.go");

        // Declared in a production file → resolved, so the rule still flags it.
        let m = method("Reset", "pkgs/index/idx_test.go", "cursor");
        assert_eq!(decls.type_file(&m, root), "pkgs/index/idx.go");

        // Pointer and generic decoration is stripped before the lookup.
        let m = method("Get", "pkgs/store/store.go", "*Store<int>");
        assert_eq!(decls.type_file(&m, root), "pkgs/store/store.go");

        // An external type (driver.Conn) has no declaration in the index.
        let m = method("Open", "pkgs/pool/driver_test.go", "Conn");
        assert_eq!(decls.type_file(&m, root), "");
    }

    #[test]
    fn symbol_map_exposes_type_name_for_methods() {
        let s = fake_sym_typed(
            "Write",
            SymbolKind::Method,
            10,
            40,
            "func (f *File) Write()",
            Some("File"),
        );
        let m = symbol_map(&s, Path::new("."));
        assert_eq!(m.get("type_name").unwrap().to_string(), "File");
        // Functions carry no type_name, so rules must tolerate the empty string.
        let f = fake_sym("helper", SymbolKind::Function, 1, 3, "fn helper() {}");
        let m2 = symbol_map(&f, Path::new("."));
        assert_eq!(m2.get("type_name").unwrap().to_string(), "");
    }

    #[test]
    fn builtin_scripts_compile_and_are_unique() {
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        assert_eq!(builtin_scripts().len(), lib.rules.len());
        let ids: std::collections::HashSet<&str> =
            builtin_scripts().iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), builtin_scripts().len(), "duplicate builtin ids");
    }

    #[test]
    fn max_lines_flags_over_limit() {
        let inst = test_instance(RULE_MAX_LINES, param_map(&[("max", 5)]));
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        let s = fake_sym("big", SymbolKind::Function, 1, 10, "fn big() {}");
        let sym = symbol_map(&s, Path::new("."));
        let d = lib.invoke(&inst, CHECK, &s.name, (sym,)).unwrap();
        let msg = interpret_result(&d, &s.name, RULE_MAX_LINES).message;
        assert!(msg.contains("lines"), "msg was: {msg}");
    }

    #[test]
    fn max_parameters_counts_real_params_and_skips_self() {
        let inst = test_instance(RULE_MAX_PARAMS, param_map(&[("max", 3)]));
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        // 4 real params (self excluded) → violation; nested parens in a default value must not miscount
        let s = fake_sym(
            "f",
            SymbolKind::Method,
            1,
            2,
            "pub fn f(&self, a: i32, b: i32, c: Option<(i32, i32)>, d: i32) -> i32",
        );
        let sym = symbol_map(&s, Path::new("."));
        let d = lib.invoke(&inst, CHECK, &s.name, (sym,)).unwrap();
        let msg = interpret_result(&d, &s.name, RULE_MAX_PARAMS).message;
        assert!(msg.contains("parameters"), "msg was: {msg}");
    }

    #[test]
    fn params_default_via_null_coalesce() {
        // No max in params → script default (60) applies; a 5-line fn passes.
        let inst = test_instance(RULE_MAX_LINES, Map::new());
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        let s = fake_sym("small", SymbolKind::Function, 1, 5, "fn small() {}");
        let sym = symbol_map(&s, Path::new("."));
        assert!(lib.invoke(&inst, CHECK, &s.name, (sym,)).is_none());
    }

    #[test]
    fn deny_call_flags_dangerous_sink() {
        let mut params = Map::new();
        params.insert("deny".into(), Dynamic::from(arr(&["eval"])));
        let inst = test_instance(RULE_DENY_CALL, params);
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        let s = fake_sym("run", SymbolKind::Function, 1, 2, "fn run() {}");
        let callees = vec![fake_sym("eval", SymbolKind::Function, 1, 1, "fn eval() {}")];
        let args = (
            symbol_map(&s, Path::new(".")),
            callee_maps(&callees, Path::new(".")),
            Array::new(),
        );
        let d = lib.invoke(&inst, CHECK_CALLS, &s.name, args).unwrap();
        let msg = interpret_result(&d, &s.name, RULE_DENY_CALL).message;
        assert!(msg.contains("eval"), "msg was: {msg}");
    }

    #[test]
    fn no_underscore_prefix_flags_param_and_variable() {
        let inst = test_instance(RULE_NO_UNDERSCORE_PREFIX, Map::new());
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();

        let param = fake_sym("_unused", SymbolKind::Parameter, 3, 3, "_unused: i32");
        let d = lib
            .invoke(
                &inst,
                CHECK_IDENT,
                &param.name,
                (symbol_map(&param, Path::new(".")),),
            )
            .expect("underscore param is flagged");
        let msg = interpret_result(&d, &param.name, RULE_NO_UNDERSCORE_PREFIX).message;
        assert!(msg.contains("_unused"), "msg was: {msg}");

        let var = fake_sym("_guard", SymbolKind::Variable, 5, 5, "let _guard = g;");
        assert!(
            lib.invoke(
                &inst,
                CHECK_IDENT,
                &var.name,
                (symbol_map(&var, Path::new(".")),)
            )
            .is_some(),
            "underscore variable is flagged"
        );
    }

    #[test]
    fn no_underscore_prefix_allows_plain_wildcard_and_allow_list() {
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();

        let plain = test_instance(RULE_NO_UNDERSCORE_PREFIX, Map::new());
        let name = fake_sym("value", SymbolKind::Variable, 1, 1, "let value = 1;");
        assert!(lib
            .invoke(
                &plain,
                CHECK_IDENT,
                &name.name,
                (symbol_map(&name, Path::new(".")),)
            )
            .is_none());
        let wildcard = fake_sym("_", SymbolKind::Variable, 1, 1, "let _ = f();");
        assert!(lib
            .invoke(
                &plain,
                CHECK_IDENT,
                &wildcard.name,
                (symbol_map(&wildcard, Path::new(".")),)
            )
            .is_none());

        let mut params = Map::new();
        params.insert("allow".into(), Dynamic::from(arr(&["_guard"])));
        let allowed = test_instance(RULE_NO_UNDERSCORE_PREFIX, params);
        let guard = fake_sym("_guard", SymbolKind::Variable, 2, 2, "let _guard = g;");
        assert!(
            lib.invoke(
                &allowed,
                CHECK_IDENT,
                &guard.name,
                (symbol_map(&guard, Path::new(".")),)
            )
            .is_none(),
            "allow glob exempts `_guard`"
        );
    }

    #[test]
    fn deny_symbol_flags_secret_const() {
        let mut params = Map::new();
        params.insert("kind".into(), Dynamic::from("constant".to_string()));
        params.insert(
            "name_re".into(),
            Dynamic::from(arr(&["(?i)^(PASSWORD|SECRET)$"])),
        );
        let inst = test_instance(RULE_DENY_SYMBOL, params);
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        let s = fake_sym("PASSWORD", SymbolKind::Constant, 1, 1, "PASSWORD = \"x\"");
        let sym = symbol_map(&s, Path::new("."));
        let d = lib.invoke(&inst, CHECK, &s.name, (sym,)).unwrap();
        let msg = interpret_result(&d, &s.name, RULE_DENY_SYMBOL).message;
        assert!(msg.contains("PASSWORD"), "msg was: {msg}");
    }

    #[test]
    fn deny_call_symbol_filter_uses_glob_helper() {
        // script uses `glob()` to match the caller name; "do_eval" matches *Async? no,
        // but it proves the glob helper is reachable inside a script.
        let mut params = Map::new();
        params.insert("deny".into(), Dynamic::from(arr(&["eval"])));
        params.insert("symbols".into(), Dynamic::from(arr(&["do_*"]))); // glob filter
        let inst = test_instance(RULE_DENY_CALL, params);
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        // caller "do_eval" matches symbols glob → flagged
        let s = fake_sym("do_eval", SymbolKind::Function, 1, 2, "fn do_eval() {}");
        let callees = vec![fake_sym("eval", SymbolKind::Function, 1, 1, "fn eval() {}")];
        let args = (
            symbol_map(&s, Path::new(".")),
            callee_maps(&callees, Path::new(".")),
            Array::new(),
        );
        assert!(lib.invoke(&inst, CHECK_CALLS, &s.name, args).is_some());
        // caller "other" does NOT match symbols glob → not flagged
        let s2 = fake_sym("other", SymbolKind::Function, 1, 2, "fn other() {}");
        let args2 = (
            symbol_map(&s2, Path::new(".")),
            callee_maps(&callees, Path::new(".")),
            Array::new(),
        );
        assert!(lib.invoke(&inst, CHECK_CALLS, &s2.name, args2).is_none());
    }

    #[test]
    fn no_public_flags_public_module() {
        let s = fake_sym(
            "public_mod",
            SymbolKind::Module,
            1,
            2,
            "pub mod public_mod;",
        );
        let inst = test_instance(RULE_NO_PUBLIC_MODULE, Map::new());
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        let sym = symbol_map(&s, Path::new("."));
        let d = lib.invoke(&inst, CHECK, &s.name, (sym,)).unwrap();
        assert!(d.is_map(), "result should be a map, got {:?}", d);
        let v = interpret_result(&d, &s.name, RULE_NO_PUBLIC_MODULE);
        assert!(v.message.contains("public_mod"), "msg was: {}", v.message);
        assert_eq!(
            v.severity,
            Some(Severity::Required),
            "message: {}",
            v.message
        );
    }

    #[test]
    fn no_public_flags_rust_pub_mod_and_ignores_private_mod() {
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        let inst = test_instance(RULE_NO_PUBLIC_MODULE, Map::new());

        let public = fake_sym("api", SymbolKind::Module, 1, 1, "pub mod api;");
        let d = lib
            .invoke(
                &inst,
                CHECK,
                &public.name,
                (symbol_map(&public, Path::new(".")),),
            )
            .expect("pub mod must be flagged");
        assert!(interpret_result(&d, &public.name, RULE_NO_PUBLIC_MODULE)
            .message
            .contains("module `api`"));

        // Restricted visibility (`pub(crate)`) is also a `pub` declaration.
        let restricted = fake_sym(
            "internal",
            SymbolKind::Module,
            2,
            2,
            "pub(crate) mod internal;",
        );
        assert!(
            lib.invoke(
                &inst,
                CHECK,
                &restricted.name,
                (symbol_map(&restricted, Path::new(".")),)
            )
            .is_some(),
            "pub(crate) mod must be flagged"
        );

        // Nested inline modules still count as module declarations.
        let mut nested = fake_sym("nested", SymbolKind::Module, 3, 3, "pub mod nested;");
        nested.scope = ScopeLevel::ObjectField;
        assert!(lib
            .invoke(
                &inst,
                CHECK,
                &nested.name,
                (symbol_map(&nested, Path::new(".")),)
            )
            .is_some());

        // Private modules and public non-module items pass.
        let private_mod = fake_sym("private_mod", SymbolKind::Module, 4, 4, "mod private_mod;");
        assert!(lib
            .invoke(
                &inst,
                CHECK,
                &private_mod.name,
                (symbol_map(&private_mod, Path::new(".")),)
            )
            .is_none());

        for (name, kind, sig) in [
            ("exposed", SymbolKind::Function, "pub fn exposed() {}"),
            ("PublicType", SymbolKind::Class, "pub struct PublicType;"),
        ] {
            let s = fake_sym(name, kind, 5, 5, sig);
            assert!(
                lib.invoke(&inst, CHECK, &s.name, (symbol_map(&s, Path::new(".")),))
                    .is_none(),
                "public non-module {name} must pass"
            );
        }
    }

    #[test]
    fn no_public_allows_private_module() {
        let s = fake_sym(
            "private_helper",
            SymbolKind::Module,
            1,
            2,
            "mod private_helper;",
        );
        let inst = test_instance(RULE_NO_PUBLIC_MODULE, Map::new());
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        assert!(lib
            .invoke(&inst, CHECK, &s.name, (symbol_map(&s, Path::new(".")),))
            .is_none());
    }

    #[test]
    fn no_public_ignores_non_global_scope() {
        // Local variable inside a function: not a module declaration.
        let mut s = fake_sym("LocalBuf", SymbolKind::Variable, 1, 1, "buf");
        s.scope = ScopeLevel::Local;
        let inst = test_instance(RULE_NO_PUBLIC_MODULE, Map::new());
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        assert!(lib
            .invoke(&inst, CHECK, &s.name, (symbol_map(&s, Path::new(".")),))
            .is_none());
    }

    #[test]
    fn no_public_respects_allow_and_ignore_paths() {
        let s = fake_sym("VERSION", SymbolKind::Module, 1, 1, "pub mod VERSION;");
        let mut params = Map::new();
        params.insert("allow".into(), arr(&["VERSION"]).into());
        let inst = test_instance(RULE_NO_PUBLIC_MODULE, params);
        let lib = RhaiRuleLib::load(Path::new("."), &[]).unwrap();
        assert!(
            lib.invoke(&inst, CHECK, &s.name, (symbol_map(&s, Path::new(".")),))
                .is_none(),
            "allow should exempt VERSION"
        );

        let mut params2 = Map::new();
        params2.insert("ignore_paths".into(), arr(&["generated/**"]).into());
        let inst2 = test_instance(RULE_NO_PUBLIC_MODULE, params2);
        let mut s2 = fake_sym("generated", SymbolKind::Module, 1, 1, "pub mod generated;");
        s2.file = "generated/thing.rs".to_string();
        assert!(
            lib.invoke(&inst2, CHECK, &s2.name, (symbol_map(&s2, Path::new(".")),))
                .is_none(),
            "ignore_paths should exempt generated files"
        );
    }
}
