//! V2 config layout: `version = 2` plus role modules per graph.
//!
//! The file shape mirrors the runtime plans: `[modules.<id>]` declares an
//! implementation, and `codegraph` / `docgraph` / `bingraph` each bind the
//! roles they use. A V2 file normalizes into the same [`ExtractConfig`] as V1.

use std::collections::BTreeMap;

use camino::Utf8PathBuf;
use serde::Deserialize;

use super::{
    build_classifiers, parse_header_language, resolve_source_settings, BinGraphSection,
    DocGraphSection, DocGraphStorageSection, EffectRuleRaw, EmbeddingSection, ExtractConfig,
    JevSection, LanguagesSection, LintConfig, ProofConfig, SourceSectionRaw, StorageConfig,
    StorageKind,
};
use codegraph_core::{
    FlowBinding, GraphKind, ModuleBinding, ModuleKind, ModuleSpec, RoleBindings, Settings,
};

#[derive(Debug, Default, Deserialize)]
pub(super) struct ConfigV2 {
    #[serde(default)]
    version: Option<i32>,
    #[serde(default)]
    modules: BTreeMap<String, ModuleConfig>,
    #[serde(default)]
    codegraph: Option<Codegraph>,
    #[serde(default)]
    docgraph: Option<Docgraph>,
    #[serde(default)]
    bingraph: Option<Bingraph>,
    #[serde(default)]
    attributes: BTreeMap<String, String>,
    /// Tool-enrichment hook settings (`[hooks]`), consumed by `codegraph-hook`
    /// rather than the graph runtime. Declared here so the section is not
    /// reported as unknown.
    #[serde(default)]
    #[allow(dead_code)]
    hooks: Option<toml::Value>,
    /// Hook telemetry settings (`[telemetry]`), owned by `codegraph-hook`.
    #[serde(default)]
    #[allow(dead_code)]
    telemetry: Option<toml::Value>,
    /// Hook learning-engine settings (`[intel]`), owned by `codegraph-hook`.
    #[serde(default)]
    #[allow(dead_code)]
    intel: Option<toml::Value>,
    /// Sections this version does not know (a V1 table left behind, or another
    /// tool's). Preserved and warned about instead of rejecting the file.
    #[serde(default, flatten)]
    extra: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModuleConfig {
    kind: ModuleKind,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    path: Option<Utf8PathBuf>,
    #[serde(default)]
    requires: Vec<ModuleKind>,
    #[serde(default)]
    abi: Option<u32>,
    #[serde(default)]
    settings: toml::Table,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Codegraph {
    #[serde(default)]
    storage: Option<StorageRef>,
    #[serde(default)]
    extractor: Option<ExtractorRef>,
    #[serde(default)]
    flow: Option<FlowRef>,
    #[serde(default)]
    source: BTreeMap<String, SourceSectionRaw>,
    #[serde(default)]
    languages: Option<LanguagesSection>,
    #[serde(default)]
    effect_rules: Vec<EffectRuleRaw>,
    #[serde(default)]
    embedding: Option<EmbeddingSection>,
    #[serde(default)]
    jev: Option<JevSection>,
    #[serde(default)]
    lint: Option<LintConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Docgraph {
    #[serde(default)]
    storage: Option<StorageRef>,
    #[serde(default)]
    extractor: Option<ExtractorRef>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    aliases: Vec<(String, String)>,
    #[serde(default)]
    doc_base: Option<u64>,
    #[serde(default)]
    pattern_base: Option<u64>,
    #[serde(default)]
    bloom_cap: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bingraph {
    #[serde(default)]
    storage: Option<StorageRef>,
    #[serde(default)]
    extractor: Option<ExtractorRef>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    bin_base: Option<u64>,
    #[serde(default)]
    binary: Option<codegraph_binary::BinaryConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageRef {
    #[serde(default)]
    module: Option<String>,
    #[serde(default)]
    settings: toml::Table,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtractorRef {
    #[serde(default)]
    module: Option<String>,
    #[serde(default)]
    settings: toml::Table,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowRef {
    #[serde(default)]
    module: Option<String>,
    #[serde(default)]
    solver: Option<String>,
    #[serde(default)]
    settings: toml::Table,
}

impl ConfigV2 {
    pub(super) fn normalize(self, mode: super::AttributeMode) -> Result<ExtractConfig, String> {
        if let Some(version) = self.version {
            if version != 2 {
                return Err(format!(
                    "unsupported config version {version}; this binary reads 1 and 2"
                ));
            }
        }

        for section in self.extra.keys() {
            tracing::warn!(
                "config: unknown top-level section `{section}` is ignored; \
                 graph settings live under [codegraph], [docgraph] or [bingraph]"
            );
        }

        let attributes = super::resolve_attributes(self.attributes, mode)?;

        let mut modules = BTreeMap::new();
        for (id, module) in self.modules {
            if let Some(path) = &module.path {
                if !path.is_absolute() {
                    return Err(format!("module `{id}`: path `{path}` must be absolute"));
                }
            }
            let builtin =
                module.path.is_none() && codegraph_core::builtin::is_builtin(module.kind, &id);
            modules.insert(
                id.clone(),
                ModuleSpec {
                    id,
                    kind: module.kind,
                    enabled: module.enabled.unwrap_or(true),
                    path: module.path,
                    requires: module.requires,
                    abi: module.abi,
                    settings: table_to_settings(&module.settings),
                    builtin,
                },
            );
        }

        let code = self.codegraph.unwrap_or_default();
        let docs = self.docgraph.unwrap_or_default();
        let binary = self.bingraph.unwrap_or_default();

        let (storage, code_storage) = match &code.storage {
            Some(reference) => storage_config(reference),
            None => (StorageConfig::default(), ModuleBinding::default()),
        };
        let code_bindings = RoleBindings {
            storage: code_storage,
            extractor: extractor_binding(code.extractor.as_ref()),
            flow: Some(match &code.flow {
                Some(flow) => FlowBinding {
                    module: flow.module.clone(),
                    solver: flow.solver.clone(),
                    settings: table_to_settings(&flow.settings),
                },
                None => FlowBinding::default(),
            }),
        };

        let (_, doc_binding) = match &docs.storage {
            Some(reference) => storage_config(reference),
            None => (StorageConfig::default(), ModuleBinding::default()),
        };
        let doc_section = DocGraphSection {
            enabled: docs.enabled,
            paths: docs.paths,
            storage: docs
                .storage
                .as_ref()
                .map(|reference| DocGraphStorageSection {
                    type_: reference.module.clone(),
                    dsn: setting_string(&reference.settings, "dsn"),
                    module: reference.module.clone(),
                    settings: table_to_settings(&reference.settings),
                }),
            doc_base: docs.doc_base,
            pattern_base: docs.pattern_base,
            bloom_cap: docs.bloom_cap,
            aliases: docs.aliases,
        };

        #[cfg(feature = "binary")]
        let bin_section = BinGraphSection {
            enabled: binary.enabled,
            storage: binary
                .storage
                .as_ref()
                .map(|reference| DocGraphStorageSection {
                    type_: reference.module.clone(),
                    dsn: setting_string(&reference.settings, "dsn"),
                    module: reference.module.clone(),
                    settings: table_to_settings(&reference.settings),
                }),
            bin_base: binary.bin_base,
        };

        let (effect_classifier, flow_classifier) = build_classifiers(code.effect_rules);
        let proof = proof_from_flow(code.flow.as_ref());

        let mut bindings = BTreeMap::new();
        bindings.insert(GraphKind::Code, code_bindings);
        bindings.insert(
            GraphKind::Docs,
            RoleBindings {
                storage: doc_binding,
                extractor: extractor_binding(docs.extractor.as_ref()),
                flow: None,
            },
        );
        bindings.insert(
            GraphKind::Binary,
            RoleBindings {
                storage: bingraph_storage_binding(binary.storage.as_ref()),
                extractor: extractor_binding(binary.extractor.as_ref()),
                flow: None,
            },
        );

        Ok(ExtractConfig {
            config_version: 2,
            header_language: parse_header_language(
                code.languages
                    .as_ref()
                    .and_then(|languages| languages.headers.as_deref()),
            ),
            effect_classifier,
            flow_classifier,
            storage,
            embedding: super::embedding_config(&code.embedding.unwrap_or_default()),
            jev: super::jev_config(&code.jev.unwrap_or_default()),
            docgraph: doc_section,
            #[cfg(feature = "binary")]
            bingraph: bin_section,
            #[cfg(feature = "binary")]
            binary: binary.binary.unwrap_or_default(),
            proof,
            lint: code.lint.unwrap_or_default(),
            source: resolve_source_settings(code.source),
            modules,
            bindings,
            attributes,
        })
    }
}

fn extractor_binding(reference: Option<&ExtractorRef>) -> ModuleBinding {
    match reference {
        Some(reference) => ModuleBinding {
            module: reference.module.clone(),
            settings: table_to_settings(&reference.settings),
        },
        None => ModuleBinding::default(),
    }
}

fn bingraph_storage_binding(reference: Option<&StorageRef>) -> ModuleBinding {
    match reference {
        Some(reference) => ModuleBinding {
            module: reference.module.clone(),
            settings: table_to_settings(&reference.settings),
        },
        None => ModuleBinding::default(),
    }
}

/// A `[codegraph.storage]` reference → legacy `StorageConfig` + a module binding.
fn storage_config(reference: &StorageRef) -> (StorageConfig, ModuleBinding) {
    let settings = table_to_settings(&reference.settings);
    let kind = reference
        .module
        .as_deref()
        .map(StorageKind::parse)
        .unwrap_or_default();
    let config = StorageConfig {
        kind,
        module: reference.module.clone(),
        dsn: setting_string(&reference.settings, "dsn"),
        repo_id: setting_u64(&reference.settings, "repo_id"),
        dsns: setting_strings(&reference.settings, "dsns"),
    };
    (
        config,
        ModuleBinding {
            module: reference.module.clone(),
            settings,
        },
    )
}

/// `[codegraph.flow]` → the runtime proof settings.
///
/// Settings use the short names (`timeout_ms`, `rlimit`); the legacy
/// `solver_timeout_ms` / `solver_rlimit` spellings are accepted too.
fn proof_from_flow(flow: Option<&FlowRef>) -> ProofConfig {
    let Some(flow) = flow else {
        return ProofConfig::default();
    };
    let settings = &flow.settings;
    let proof = ProofConfig {
        solver: flow.solver.clone(),
        solver_timeout_ms: setting_u64(settings, "timeout_ms")
            .or_else(|| setting_u64(settings, "solver_timeout_ms")),
        solver_rlimit: setting_u64(settings, "rlimit")
            .or_else(|| setting_u64(settings, "solver_rlimit")),
        replay_mode: setting_string(settings, "replay_mode"),
        theories: setting_strings_opt(settings, "theories"),
        theory_defs: settings
            .get("theory_defs")
            .and_then(|value| value.as_array())
            .cloned(),
        theory_files: setting_strings_opt(settings, "theory_files"),
    };
    proof
}

fn table_to_settings(table: &toml::Table) -> Settings {
    let mut settings = Settings::new();
    for (key, value) in table {
        let value = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
        settings.insert(key.clone(), value);
    }
    settings
}

fn setting_string(table: &toml::Table, key: &str) -> Option<String> {
    table
        .get(key)
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

fn setting_u64(table: &toml::Table, key: &str) -> Option<u64> {
    table
        .get(key)
        .and_then(|value| value.as_integer())
        .and_then(|value| u64::try_from(value).ok())
}

fn setting_strings_opt(table: &toml::Table, key: &str) -> Option<Vec<String>> {
    table
        .get(key)
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
}

fn setting_strings(table: &toml::Table, key: &str) -> Vec<String> {
    table
        .get(key)
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_owned_sections_are_not_unknown() {
        // `[hooks]`, `[telemetry]` and `[intel]` are consumed by codegraph-hook;
        // the graph runtime must parse them without warning about unknown keys.
        let text = r#"
version = 2
[hooks]
enabled = true
mode = "adaptive"
[telemetry]
enabled = true
[intel]
epsilon = 0.05
"#;
        let cfg: ConfigV2 = toml::from_str(text).expect("config parses");
        assert!(
            cfg.extra.is_empty(),
            "unexpected unknown sections: {:?}",
            cfg.extra.keys().collect::<Vec<_>>()
        );
    }
}
