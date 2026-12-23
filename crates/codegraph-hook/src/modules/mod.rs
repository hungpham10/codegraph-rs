//! Tool module host — exact program/tool matching and enrichment dispatch.
//!
//! Routing is exact: `argv[0]` for shell, `tool_name` for native tools. No
//! substring scanning, no Aho-Corasick.

pub mod find;
pub mod grep;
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
pub use rg::RgModule;
pub use sed::SedModule;

/// Which module matched an invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchedModule {
    Grep,
    Rg,
    Find,
    Sed,
}

impl MatchedModule {
    /// Slot in `ModuleHost::disabled`.
    pub fn index(self) -> usize {
        match self {
            MatchedModule::Grep => 0,
            MatchedModule::Rg => 1,
            MatchedModule::Find => 2,
            MatchedModule::Sed => 3,
        }
    }

    /// Module id from config (`[modules.<id>]`).
    fn from_id(id: &str) -> Option<Self> {
        match id {
            "grep" => Some(MatchedModule::Grep),
            "rg" => Some(MatchedModule::Rg),
            "find" => Some(MatchedModule::Find),
            "sed" => Some(MatchedModule::Sed),
            _ => None,
        }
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
    /// Indexed by `MatchedModule::index`; disabled modules never route.
    disabled: [bool; 4],
}

impl ModuleHost {
    pub fn new() -> Self {
        Self {
            grep: GrepModule::new(),
            rg: RgModule::new(),
            find: FindModule::new(),
            sed: SedModule::new(),
            disabled: [false; 4],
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
        ];
        candidates
            .into_iter()
            .find(|(module, matched)| *matched && !self.disabled[module.index()])
            .map(|(module, _)| module)
    }

    pub fn ids(&self) -> Vec<String> {
        vec![
            self.grep.id().to_string(),
            self.rg.id().to_string(),
            self.find.id().to_string(),
            self.sed.id().to_string(),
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
}
