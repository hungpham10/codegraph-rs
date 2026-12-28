//! Tool module host — exact program/tool matching and enrichment dispatch.
//!
//! Routing is exact: `argv[0]` for shell, `tool_name` for native tools. No
//! substring scanning, no Aho-Corasick.

pub mod find;
pub mod grep;
pub mod native_grep;
pub mod read;
pub mod rg;
pub mod sed;

use camino::Utf8PathBuf;
use codegraph_api::GraphApi;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ToolModuleRaw;
use crate::envelope::{HookPayload, Surface};
use crate::shell::{lex, ParsedCommand};
pub use find::FindModule;
pub use grep::GrepModule;
pub use native_grep::NativeGrepModule;
pub use read::ReadModule;
pub use rg::RgModule;
pub use sed::SedModule;

/// Number of routable modules; sizes the `disabled` table.
const MODULE_COUNT: usize = 6;

/// Which module matched an invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchedModule {
    Grep,
    Rg,
    Find,
    Sed,
    Read,
    NativeGrep,
}

impl MatchedModule {
    /// Slot in `ModuleHost::disabled`.
    pub fn index(self) -> usize {
        match self {
            MatchedModule::Grep => 0,
            MatchedModule::Rg => 1,
            MatchedModule::Find => 2,
            MatchedModule::Sed => 3,
            MatchedModule::Read => 4,
            MatchedModule::NativeGrep => 5,
        }
    }

    /// Module id from config (`[modules.<id>]`).
    fn from_id(id: &str) -> Option<Self> {
        match id {
            "grep" => Some(MatchedModule::Grep),
            "rg" => Some(MatchedModule::Rg),
            "find" => Some(MatchedModule::Find),
            "sed" => Some(MatchedModule::Sed),
            "read" => Some(MatchedModule::Read),
            "native-grep" => Some(MatchedModule::NativeGrep),
            _ => None,
        }
    }
}

/// `programs` setting for shell modules, lowercased. Falls back to `default`
/// when absent or empty.
pub(crate) fn programs_from_raw(raw: &ToolModuleRaw, default: &[&str]) -> Vec<String> {
    let configured = raw
        .settings
        .get("programs")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_ascii_lowercase())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if configured.is_empty() {
        default.iter().map(|s| s.to_string()).collect()
    } else {
        configured
    }
}

/// `tools` setting for native modules, case-sensitive (tool names are exact).
/// Falls back to `default` when absent or empty.
pub(crate) fn tools_from_raw(raw: &ToolModuleRaw, default: &[String]) -> Vec<String> {
    let configured = raw
        .settings
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if configured.is_empty() {
        default.to_vec()
    } else {
        configured
    }
}

/// One tool invocation to normalize or enrich.
#[derive(Debug, Clone)]
pub struct ToolInvocation {
    /// `Shell` or `Tool`.
    pub surface: Surface,
    /// Program for shell (`argv[0]`), tool name for native tools.
    pub program: String,
    /// Subcommand for multi-program tools (e.g. `grep` for `git grep`).
    pub subcommand: Option<String>,
    /// Full argv for shell invocations.
    pub argv: Vec<String>,
    /// Tool input for native tools.
    pub tool_input: Value,
    /// Resolved cwd / workspace root.
    pub cwd: Option<Utf8PathBuf>,
    pub workspace_root: Option<Utf8PathBuf>,
    /// The raw command string (shell only).
    pub raw: Option<String>,
}

impl ToolInvocation {
    /// Build from a normalized hook payload. Returns `None` when there is
    /// nothing to route (no command / no tool input).
    pub fn from_payload(p: &HookPayload) -> Option<Self> {
        match p.surface {
            Surface::Shell => {
                let raw = p.command.as_ref()?;
                let lexed = lex(raw).ok()?;
                let ParsedCommand { argv, .. } = match lexed {
                    crate::shell::LexedCommand::Command(c) => c,
                    crate::shell::LexedCommand::Unroutable { .. } => return None,
                };
                if argv.is_empty() {
                    return None;
                }
                let program = crate::shell::program_of(&argv)?;
                Some(Self {
                    surface: Surface::Shell,
                    program,
                    subcommand: None,
                    argv,
                    tool_input: p.tool_input.clone(),
                    cwd: p.cwd.clone(),
                    workspace_root: p.workspace_root.clone(),
                    raw: Some(raw.clone()),
                })
            }
            Surface::Tool => {
                if p.tool_input.is_null() {
                    return None;
                }
                Some(Self {
                    surface: Surface::Tool,
                    program: p.tool_name.clone(),
                    subcommand: None,
                    argv: Vec::new(),
                    tool_input: p.tool_input.clone(),
                    cwd: p.cwd.clone(),
                    workspace_root: p.workspace_root.clone(),
                    raw: None,
                })
            }
        }
    }

    pub fn root(&self) -> Option<&Utf8PathBuf> {
        self.workspace_root.as_ref().or(self.cwd.as_ref())
    }
}

/// Normalized replacement for a tool invocation (updatedInput).
#[derive(Debug, Clone, Default)]
pub struct Normalized {
    /// New command string (shell). If None, no normalization needed.
    pub command: Option<String>,
    /// New tool input value (native tools). If None, no normalization needed.
    pub tool_input: Option<Value>,
    /// Human-readable decision trace for `--explain`.
    pub explain: Vec<String>,
}

/// Append-only enrichment result.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Enrichment {
    /// Block of text to append to the tool result.
    pub block: Option<String>,
    /// JSON payload for `format = "json"` consumers.
    pub json: Option<Value>,
    /// Decision trace for `--explain`.
    pub explain: Vec<String>,
}

/// Trait implemented by each tool module (grep, rg, find, sed, …).
pub trait ToolModule: Send + Sync {
    fn id(&self) -> &str;
    /// `action` setting: `"enrich"` (append), `"hijack"` (replace the
    /// model-facing output), or `"off"`.
    fn action(&self) -> &str {
        "enrich"
    }
    /// Does this module match this invocation?
    fn matches(&self, inv: &ToolInvocation) -> bool;
    /// Normalize output flags so the real command emits `file:line:content`.
    /// Returns `None` when nothing to change.
    fn normalize(&self, inv: &ToolInvocation) -> anyhow::Result<Option<Normalized>>;
    /// Enrich the real command's output. Returns `None` when nothing safe to
    /// add.
    #[allow(async_fn_in_trait)]
    async fn enrich(
        &self,
        api: &GraphApi,
        inv: &ToolInvocation,
        output: &str,
    ) -> anyhow::Result<Option<crate::enrich::Enrichment>>;
}

/// Holds all configured modules and dispatches by exact match.
pub struct ModuleHost {
    pub grep: GrepModule,
    pub rg: RgModule,
    pub find: FindModule,
    pub sed: SedModule,
    pub read: ReadModule,
    pub native_grep: NativeGrepModule,
    /// Indexed by `MatchedModule::index`; disabled modules never route.
    disabled: [bool; MODULE_COUNT],
}

impl ModuleHost {
    pub fn new() -> Self {
        Self {
            grep: GrepModule::new(),
            rg: RgModule::new(),
            find: FindModule::new(),
            sed: SedModule::new(),
            read: ReadModule::new(),
            native_grep: NativeGrepModule::new(),
            disabled: [false; MODULE_COUNT],
        }
    }

    /// Is `module` disabled by config (`enabled = false`)?
    pub fn is_disabled(&self, module: MatchedModule) -> bool {
        self.disabled[module.index()]
    }

    /// Route an invocation to the matching, enabled module, or None.
    pub fn route(&self, inv: &ToolInvocation) -> Option<MatchedModule> {
        let candidates = [
            (MatchedModule::Grep, self.grep.matches(inv)),
            (MatchedModule::Rg, self.rg.matches(inv)),
            (MatchedModule::Find, self.find.matches(inv)),
            (MatchedModule::Sed, self.sed.matches(inv)),
            (MatchedModule::Read, self.read.matches(inv)),
            (MatchedModule::NativeGrep, self.native_grep.matches(inv)),
        ];
        candidates
            .into_iter()
            .find(|(module, matched)| *matched && !self.disabled[module.index()])
            .map(|(module, _)| module)
    }

    /// `action` of the matched module (`enrich` | `hijack` | `off`).
    pub fn action_of(&self, module: MatchedModule) -> &str {
        match module {
            MatchedModule::Grep => self.grep.action(),
            MatchedModule::Rg => self.rg.action(),
            MatchedModule::Find => self.find.action(),
            MatchedModule::Sed => self.sed.action(),
            MatchedModule::Read => self.read.action(),
            MatchedModule::NativeGrep => self.native_grep.action(),
        }
    }

    /// Normalize through the named module.
    pub fn normalize(
        &self,
        module: MatchedModule,
        inv: &ToolInvocation,
    ) -> anyhow::Result<Option<Normalized>> {
        match module {
            MatchedModule::Grep => self.grep.normalize(inv),
            MatchedModule::Rg => self.rg.normalize(inv),
            MatchedModule::Find => self.find.normalize(inv),
            MatchedModule::Sed => self.sed.normalize(inv),
            MatchedModule::Read => self.read.normalize(inv),
            MatchedModule::NativeGrep => self.native_grep.normalize(inv),
        }
    }

    /// Enrich through the named module.
    pub async fn enrich_module(
        &self,
        module: MatchedModule,
        api: &GraphApi,
        inv: &ToolInvocation,
        output: &str,
    ) -> anyhow::Result<Option<crate::enrich::Enrichment>> {
        match module {
            MatchedModule::Grep => self.grep.enrich(api, inv, output).await,
            MatchedModule::Rg => self.rg.enrich(api, inv, output).await,
            MatchedModule::Find => self.find.enrich(api, inv, output).await,
            MatchedModule::Sed => self.sed.enrich(api, inv, output).await,
            MatchedModule::Read => self.read.enrich(api, inv, output).await,
            MatchedModule::NativeGrep => self.native_grep.enrich(api, inv, output).await,
        }
    }

    pub fn ids(&self) -> Vec<String> {
        vec![
            self.grep.id().to_string(),
            self.rg.id().to_string(),
            self.find.id().to_string(),
            self.sed.id().to_string(),
            self.read.id().to_string(),
            self.native_grep.id().to_string(),
        ]
    }

    pub fn apply_settings(&mut self, id: &str, raw: &ToolModuleRaw) {
        let Some(module) = MatchedModule::from_id(id) else {
            return;
        };
        self.disabled[module.index()] = raw.enabled == Some(false);
        match module {
            MatchedModule::Grep => self.grep = GrepModule::from_raw(raw),
            MatchedModule::Rg => self.rg = RgModule::from_raw(raw),
            MatchedModule::Find => self.find = FindModule::from_raw(raw),
            MatchedModule::Sed => self.sed = SedModule::from_raw(raw),
            MatchedModule::Read => self.read = ReadModule::from_raw(raw),
            MatchedModule::NativeGrep => self.native_grep = NativeGrepModule::from_raw(raw),
        }
    }
}

impl Default for ModuleHost {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert a Normalized shell command into a POSIX-quoted command string.
pub fn quote_command(argv: &[String]) -> String {
    argv.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    if s.as_bytes().iter().all(|b| {
        matches!(
            b,
            b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'_'
                | b'-'
                | b'.'
                | b'/'
                | b','
                | b':'
                | b'%'
                | b'='
        )
    }) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ToolModuleRaw;

    fn shell(argv: &[&str]) -> ToolInvocation {
        ToolInvocation {
            surface: Surface::Shell,
            program: argv[0].to_string(),
            subcommand: None,
            argv: argv.iter().map(|a| a.to_string()).collect(),
            tool_input: serde_json::Value::Null,
            cwd: None,
            workspace_root: None,
            raw: Some(argv.join(" ")),
        }
    }

    fn raw(enabled: Option<bool>) -> ToolModuleRaw {
        ToolModuleRaw {
            kind: "tool".to_string(),
            enabled,
            settings: Default::default(),
        }
    }

    #[test]
    fn quote_command_handles_spaces() {
        assert_eq!(
            quote_command(&["grep".to_string(), "-n".to_string()]),
            "grep -n"
        );
        assert_eq!(
            quote_command(&["grep".to_string(), "foo bar".to_string()]),
            "grep 'foo bar'"
        );
    }

    #[test]
    fn disabled_module_does_not_route() {
        let mut host = ModuleHost::new();
        host.apply_settings("rg", &raw(Some(false)));

        assert_eq!(host.route(&shell(&["rg", "foo"])), None);
        assert_eq!(
            host.route(&shell(&["grep", "foo"])),
            Some(MatchedModule::Grep)
        );
    }

    #[test]
    fn absent_enabled_keeps_module_active() {
        let mut host = ModuleHost::new();
        host.apply_settings("grep", &raw(None));

        assert_eq!(
            host.route(&shell(&["grep", "foo"])),
            Some(MatchedModule::Grep)
        );
    }

    #[test]
    fn re_enabling_restores_routing() {
        let mut host = ModuleHost::new();
        host.apply_settings("rg", &raw(Some(false)));
        host.apply_settings("rg", &raw(Some(true)));

        assert_eq!(host.route(&shell(&["rg", "foo"])), Some(MatchedModule::Rg));
    }

    fn tool(name: &str) -> ToolInvocation {
        ToolInvocation {
            surface: Surface::Tool,
            program: name.to_string(),
            subcommand: None,
            argv: Vec::new(),
            tool_input: serde_json::json!({ "target_file": "a.rs" }),
            cwd: None,
            workspace_root: None,
            raw: None,
        }
    }

    #[test]
    fn read_and_native_grep_route_on_tool_surface() {
        let host = ModuleHost::new();
        assert_eq!(host.route(&tool("read_file")), Some(MatchedModule::Read));
        assert_eq!(host.route(&tool("Read")), Some(MatchedModule::Read));
        assert_eq!(host.route(&tool("Grep")), Some(MatchedModule::NativeGrep));
        assert_eq!(host.route(&tool("unknown")), None);
    }

    #[test]
    fn shell_grep_no_longer_routes_native_surface() {
        let host = ModuleHost::new();
        assert_eq!(
            host.route(&shell(&["grep", "foo"])),
            Some(MatchedModule::Grep)
        );
    }

    #[test]
    fn disabling_native_grep_keeps_shell_grep() {
        let mut host = ModuleHost::new();
        host.apply_settings("native-grep", &raw(Some(false)));

        assert_eq!(host.route(&tool("Grep")), None);
        assert_eq!(
            host.route(&shell(&["grep", "foo"])),
            Some(MatchedModule::Grep)
        );
    }

    #[test]
    fn disabling_read_does_not_affect_grep() {
        let mut host = ModuleHost::new();
        host.apply_settings("read", &raw(Some(false)));

        assert_eq!(host.route(&tool("read_file")), None);
        assert_eq!(host.route(&tool("Grep")), Some(MatchedModule::NativeGrep));
    }

    #[test]
    fn host_lists_all_six_modules() {
        let host = ModuleHost::new();
        let ids = host.ids();
        for id in ["grep", "rg", "find", "sed", "read", "native-grep"] {
            assert!(ids.iter().any(|i| i == id), "missing {id} in {ids:?}");
        }
    }
}
