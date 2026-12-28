//! Native `Grep` / `grep` tool module.
//!
//! The agent's native Grep tool takes a structured input (`pattern`, `path`,
//! `output_mode`) and returns `path:line:content` text once normalized. This
//! module owns the `native-grep` config id so `enabled = false` on it no longer
//! has to disable shell `grep` as well. Parsing and enrichment are delegated to
//! [`crate::modules::GrepModule`].

use codegraph_api::GraphApi;

use crate::config::ToolModuleRaw;
use crate::enrich::Enrichment;
use crate::modules::{tools_from_raw, GrepModule, Normalized, ToolInvocation, ToolModule};

/// Native `Grep` / `grep`.
pub struct NativeGrepModule {
    inner: GrepModule,
    tools: Vec<String>,
}

impl NativeGrepModule {
    pub fn new() -> Self {
        Self {
            inner: GrepModule::new(),
            tools: default_tools(),
        }
    }

    pub fn from_raw(raw: &ToolModuleRaw) -> Self {
        Self {
            inner: GrepModule::from_raw(raw),
            tools: tools_from_raw(raw, &default_tools()),
        }
    }
}

impl Default for NativeGrepModule {
    fn default() -> Self {
        Self::new()
    }
}

fn default_tools() -> Vec<String> {
    vec!["Grep".to_string(), "grep".to_string()]
}

impl ToolModule for NativeGrepModule {
    fn id(&self) -> &str {
        "native-grep"
    }

    fn action(&self) -> &str {
        self.inner.action()
    }

    fn matches(&self, inv: &ToolInvocation) -> bool {
        inv.surface == crate::envelope::Surface::Tool
            && self.tools.iter().any(|t| t == &inv.program)
    }

    fn normalize(&self, inv: &ToolInvocation) -> anyhow::Result<Option<Normalized>> {
        self.inner.normalize(inv)
    }

    async fn enrich(
        &self,
        api: &GraphApi,
        inv: &ToolInvocation,
        output: &str,
    ) -> anyhow::Result<Option<Enrichment>> {
        self.inner.enrich(api, inv, output).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::Surface;

    fn tool_inv(name: &str) -> ToolInvocation {
        ToolInvocation {
            surface: Surface::Tool,
            program: name.to_string(),
            subcommand: None,
            argv: Vec::new(),
            tool_input: serde_json::json!({ "pattern": "foo", "path": "a.rs" }),
            cwd: None,
            workspace_root: None,
            raw: None,
        }
    }

    #[test]
    fn matches_native_grep_names() {
        let m = NativeGrepModule::new();
        assert!(m.matches(&tool_inv("Grep")));
        assert!(m.matches(&tool_inv("grep")));
        assert!(!m.matches(&tool_inv("read_file")));
    }

    #[test]
    fn does_not_match_shell_grep() {
        let m = NativeGrepModule::new();
        let mut inv = tool_inv("Grep");
        inv.surface = Surface::Shell;
        assert!(!m.matches(&inv));
    }
}
