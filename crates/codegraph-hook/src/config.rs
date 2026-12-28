//! Hook / tool module configuration.
//!
//! Reads `[hooks]` and `[modules.<id>]` (kind = "tool") from
//! `.codegraph/config.toml`, merged over `DEFAULT_MODULES`. Kept deliberately
//! small: PreToolUse only loads this table, never the full `ExtractConfig` or
//! its classifiers.

use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Defaults shipped with every fresh init. Kept in sync with
/// `crates/codegraph-extract/src/config/default_tool_modules.toml` by test.
pub const DEFAULT_MODULES: &str = codegraph_extract::config::DEFAULT_TOOL_MODULES_TOML;

/// Global hook settings.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct HooksConfig {
    pub enabled: bool,
    pub freshness: String,
    pub max_matches: usize,
    /// Run `codegraph lint check --lint --fail-on required` on changed files
    /// when a `Stop` hook fires. Opt-in; defaults to `false`.
    pub lint_on_stop: bool,
    /// Block a Stop when `.codegraph/policy.toml` or `config.toml` changed this
    /// turn, so the agent cannot silently weaken the lint gate. Default `true`.
    pub protect_lint_config: bool,
    /// Hook mode: `off` = pass-through, `minimal` = Level 1 only,
    /// `full` = current behavior, `adaptive` = rule-based router (P1).
    pub mode: String,
    /// In adaptive mode: compute the shadow decision and log it, but still emit
    /// output as `full`. Used to measure what adaptive would have done.
    pub shadow: bool,
    /// Hard byte cap on one enrichment block (0 = unlimited, keeps old behavior).
    pub budget_bytes: usize,
    /// Hard cap on enrichment emissions per session (0 = unlimited).
    pub max_per_session: usize,
    /// Skip a shell `grep`/`rg` whose result is a few lines of one file: the
    /// block repeats the line the command already printed, and answering it
    /// costs a full index load. Default `true`.
    pub skip_trivial_shell: bool,
    /// Whether modules may replace the tool result instead of only appending
    /// to it. `"enrich"` (default) appends the call-graph block; `"hijack"`
    /// replaces the model-facing output with a compact summary when the output
    /// is large enough; `"off"` keeps the old enrich-only behaviour.
    pub hijack_action: String,
    /// Minimum original output bytes before hijack is considered.
    pub hijack_min_bytes: usize,
    /// Maximum replacement text bytes.
    pub hijack_max_bytes: usize,
    /// Number of excerpt lines to keep in a hijack replacement.
    pub hijack_excerpt_lines: usize,
    /// Max symbols listed in a hijack replacement.
    pub hijack_max_symbols: usize,
    /// Hard cap on an `enrich` block (bytes). 0 = unlimited. A block that
    /// exceeds it is cut at a line boundary with a pointer to the query tools.
    pub max_block_bytes: usize,
    /// Rewrite a plain `rg` invocation to `grep -rn` when ripgrep is not
    /// installed. Unsupported rg flags are left untouched.
    pub rewrite_rg: bool,
}

/// Telemetry settings.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TelemetryConfig {
    pub enabled: bool,
    pub dir: String,
    pub log_queries: bool,
    pub max_file_bytes: u64,
    pub keep_days: u64,
    pub sink: String,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: ".codegraph/telemetry".to_string(),
            log_queries: false,
            max_file_bytes: 8 * 1024 * 1024,
            keep_days: 14,
            sink: "file".to_string(),
        }
    }
}

/// Intelligence / learning settings.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct IntelConfig {
    pub epsilon: f64,
    pub epsilon_cap_per_session: u32,
    pub explore_window: String,
    pub p_min: f64,
    /// State estimation model: "fsm" (heuristic, default) or "hmm".
    pub state_model: String,
}

impl HooksConfig {
    pub fn defaults() -> Self {
        let Ok(value) = toml::from_str::<toml::Value>(DEFAULT_MODULES) else {
            return Self {
                enabled: true,
                freshness: "strict".to_string(),
                max_matches: 200,
                lint_on_stop: false,
                protect_lint_config: true,
                mode: "adaptive".to_string(),
                shadow: true,
                budget_bytes: 800,
                max_per_session: 0,
                skip_trivial_shell: true,
                hijack_action: "module".to_string(),
                hijack_min_bytes: 4000,
                hijack_max_bytes: 2000,
                hijack_excerpt_lines: 10,
                hijack_max_symbols: 12,
                max_block_bytes: 0,
                rewrite_rg: false,
            };
        };
        parse_hooks(&value).unwrap_or(Self {
            enabled: true,
            freshness: "strict".to_string(),
            max_matches: 200,
            lint_on_stop: false,
            protect_lint_config: true,
            mode: "adaptive".to_string(),
            shadow: true,
            budget_bytes: 800,
            max_per_session: 0,
            skip_trivial_shell: true,
            hijack_action: "module".to_string(),
            hijack_min_bytes: 4000,
            hijack_max_bytes: 2000,
            hijack_excerpt_lines: 10,
            hijack_max_symbols: 12,
            max_block_bytes: 0,
            rewrite_rg: false,
        })
    }
}

/// One tool module's raw settings (before validation).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ToolModuleRaw {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
}

/// Default tool modules shipped with every init.
pub fn default_modules() -> BTreeMap<String, ToolModuleRaw> {
    let Ok(value) = toml::from_str::<toml::Value>(DEFAULT_MODULES) else {
        return BTreeMap::new();
    };
    let mut modules = BTreeMap::new();
    parse_modules(&value, &mut modules);
    modules
}

/// Load `[hooks]` + tool `[modules.*]` from `.codegraph/config.toml`, merged
/// over defaults. Malformed tables are skipped with a warning.
pub fn load(root: &Utf8PathBuf) -> (HooksConfig, BTreeMap<String, ToolModuleRaw>) {
    let mut hooks = HooksConfig::defaults();
    let mut modules = default_modules();

    // Emergency pass-through for one session.
    if let Ok(raw) = std::env::var("CODEGRAPH_HOOKS") {
        if matches!(raw.to_ascii_lowercase().as_str(), "off" | "0" | "false") {
            hooks.enabled = false;
            return (hooks, modules);
        }
    }

    let config_path = root.join(".codegraph").join("config.toml");
    let Ok(text) = std::fs::read_to_string(&config_path) else {
        return (hooks, modules);
    };
    let Ok(value) = toml::from_str::<toml::Value>(&text) else {
        tracing::warn!("hook config: {config_path} is not valid TOML — using defaults");
        return (hooks, modules);
    };

    if let Some(parsed) = parse_hooks(&value) {
        hooks = parsed;
    }
    parse_modules(&value, &mut modules);

    (hooks, modules)
}

fn parse_hooks(value: &toml::Value) -> Option<HooksConfig> {
    let table = value.get("hooks")?.as_table()?;
    Some(HooksConfig {
        enabled: table
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        freshness: table
            .get("freshness")
            .and_then(|v| v.as_str())
            .unwrap_or("strict")
            .to_string(),
        max_matches: table
            .get("max_matches")
            .and_then(|v| v.as_integer())
            .unwrap_or(200)
            .max(0) as usize,
        lint_on_stop: table
            .get("lint_on_stop")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        protect_lint_config: table
            .get("protect_lint_config")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        mode: table
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("adaptive")
            .to_string(),
        shadow: table
            .get("shadow")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        budget_bytes: table
            .get("budget_bytes")
            .and_then(|v| v.as_integer())
            .unwrap_or(800)
            .max(0) as usize,
        max_per_session: table
            .get("max_per_session")
            .and_then(|v| v.as_integer())
            .unwrap_or(0)
            .max(0) as usize,
        skip_trivial_shell: table
            .get("skip_trivial_shell")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        hijack_action: table
            .get("hijack_action")
            .and_then(|v| v.as_str())
            .unwrap_or("module")
            .to_string(),
        hijack_min_bytes: table
            .get("hijack_min_bytes")
            .and_then(|v| v.as_integer())
            .unwrap_or(4000)
            .max(0) as usize,
        hijack_max_bytes: table
            .get("hijack_max_bytes")
            .and_then(|v| v.as_integer())
            .unwrap_or(2000)
            .max(0) as usize,
        hijack_excerpt_lines: table
            .get("hijack_excerpt_lines")
            .and_then(|v| v.as_integer())
            .unwrap_or(10)
            .max(0) as usize,
        hijack_max_symbols: table
            .get("hijack_max_symbols")
            .and_then(|v| v.as_integer())
            .unwrap_or(12)
            .max(1) as usize,
        max_block_bytes: table
            .get("max_block_bytes")
            .and_then(|v| v.as_integer())
            .unwrap_or(0)
            .max(0) as usize,
        rewrite_rg: table
            .get("rewrite_rg")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

pub fn load_telemetry(root: &Utf8PathBuf) -> TelemetryConfig {
    let mut cfg = TelemetryConfig::default();
    let Ok(text) = std::fs::read_to_string(root.join(".codegraph").join("config.toml")) else {
        return cfg;
    };
    let Ok(value) = toml::from_str::<toml::Value>(&text) else {
        return cfg;
    };
    let Some(table) = value.get("telemetry").and_then(|v| v.as_table()) else {
        return cfg;
    };
    cfg.enabled = table
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    cfg.dir = table
        .get("dir")
        .and_then(|v| v.as_str())
        .unwrap_or(".codegraph/telemetry")
        .to_string();
    cfg.log_queries = table
        .get("log_queries")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    cfg.max_file_bytes = table
        .get("max_file_bytes")
        .and_then(|v| v.as_integer())
        .unwrap_or(8 * 1024 * 1024)
        .max(0) as u64;
    cfg.keep_days = table
        .get("keep_days")
        .and_then(|v| v.as_integer())
        .unwrap_or(14)
        .max(0) as u64;
    cfg.sink = table
        .get("sink")
        .and_then(|v| v.as_str())
        .unwrap_or("file")
        .to_string();
    cfg
}

pub fn load_intel(root: &Utf8PathBuf) -> IntelConfig {
    let mut cfg = IntelConfig::default();
    let Ok(text) = std::fs::read_to_string(root.join(".codegraph").join("config.toml")) else {
        return cfg;
    };
    let Ok(value) = toml::from_str::<toml::Value>(&text) else {
        return cfg;
    };
    let Some(table) = value.get("intel").and_then(|v| v.as_table()) else {
        return cfg;
    };
    cfg.epsilon = table
        .get("epsilon")
        .and_then(|v| v.as_float())
        .unwrap_or(0.05);
    cfg.epsilon_cap_per_session = table
        .get("epsilon_cap_per_session")
        .and_then(|v| v.as_integer())
        .unwrap_or(2)
        .max(0) as u32;
    cfg.explore_window = table
        .get("explore_window")
        .and_then(|v| v.as_str())
        .unwrap_or("adjacent")
        .to_string();
    cfg.p_min = table.get("p_min").and_then(|v| v.as_float()).unwrap_or(0.9);
    cfg.state_model = table
        .get("state_model")
        .and_then(|v| v.as_str())
        .unwrap_or("fsm")
        .to_string();
    cfg
}

fn parse_modules(value: &toml::Value, modules: &mut BTreeMap<String, ToolModuleRaw>) {
    let Some(mods) = value.get("modules").and_then(|v| v.as_table()) else {
        return;
    };
    for (id, m) in mods {
        let Ok(raw) = toml::from_str::<ToolModuleRaw>(&toml::to_string(m).unwrap_or_default())
        else {
            tracing::warn!("hook config: module {id} is malformed — skipping");
            continue;
        };
        if raw.kind != "tool" && !modules.contains_key(id) {
            continue;
        }
        // Merge over the default module key-by-key so a partial override keeps
        // the other shipped settings.
        if let Some(existing) = modules.get_mut(id) {
            if let Some(enabled) = raw.enabled {
                existing.enabled = Some(enabled);
            }
            for (k, v) in raw.settings {
                existing.settings.insert(k, v);
            }
        } else {
            modules.insert(id.clone(), raw);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8Path;

    #[test]
    fn defaults_parse() {
        let hooks = HooksConfig::defaults();
        assert!(hooks.enabled);
        assert_eq!(hooks.freshness, "strict");
        assert_eq!(hooks.max_matches, 200);
        assert_eq!(hooks.mode, "adaptive");
        assert_eq!(hooks.hijack_action, "module");
        assert_eq!(hooks.hijack_max_symbols, 12);
        assert_eq!(hooks.max_block_bytes, 0);
        assert!(!hooks.rewrite_rg);
        assert!(!hooks.lint_on_stop);
        let modules = default_modules();
        assert!(modules.contains_key("grep"));
        assert!(modules.contains_key("rg"));
        assert!(modules.contains_key("find"));
        assert!(modules.contains_key("sed"));
        assert!(modules.contains_key("native-grep"));
        assert!(modules.contains_key("read"));
    }

    #[test]
    fn read_module_defaults() {
        let modules = default_modules();
        let read = modules.get("read").expect("read module");
        assert_eq!(
            read.settings.get("tools"),
            Some(&serde_json::json!(["read_file", "Read"]))
        );
        assert_eq!(
            read.settings.get("include_flow"),
            Some(&serde_json::json!(false))
        );
    }

    #[test]
    fn load_from_config() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".codegraph")).unwrap();
        std::fs::write(
            root.join(".codegraph").join("config.toml"),
            r#"
[modules.grep.settings]
include_flow = false
callers_depth = 2
[hooks]
enabled = false
"#,
        )
        .unwrap();
        let (hooks, modules) = load(&root.to_path_buf());
        assert!(!hooks.enabled);
        // Config overrides the default grep settings key-by-key.
        let grep = modules.get("grep").unwrap();
        assert_eq!(
            grep.settings.get("callers_depth"),
            Some(&serde_json::json!(2))
        );
        assert_eq!(
            grep.settings.get("include_flow"),
            Some(&serde_json::json!(false))
        );
        // Other defaults survive.
        assert!(modules.contains_key("rg"));
    }
}
