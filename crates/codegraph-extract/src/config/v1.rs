//! V1 config layout: the flat sections that existed before module bindings.
//!
//! Kept as a serde target so existing `.codegraph/config.toml` files keep
//! loading. Everything here normalizes into [`ExtractConfig`]; nothing outside
//! this module should depend on these shapes.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::{
    build_classifiers, normalize_storage_id, parse_header_language, resolve_source_settings,
    storage_settings_value, BinGraphSection, DocGraphSection, DocGraphStorageSection,
    EffectRuleRaw, EmbeddingSection, ExtractConfig, JevSection, LanguagesSection, LintConfig,
    ProofConfig, SourceSectionRaw, StorageConfig, StorageKind,
};
use codegraph_core::{FlowBinding, GraphKind, ModuleBinding, RoleBindings, Settings};

/// The pre-module file layout.
#[derive(Debug, Default, Deserialize)]
pub(super) struct ConfigV1 {
    #[serde(default)]
    languages: LanguagesSection,
    #[serde(default)]
    source: BTreeMap<String, SourceSectionRaw>,
    #[serde(default)]
    effect_rules: Vec<EffectRuleRaw>,
    #[serde(default)]
    storage: StorageSection,
    #[serde(default)]
    embedding: EmbeddingSection,
    #[serde(default)]
    jev: JevSection,
    #[serde(default)]
    docgraph: DocGraphSection,
    #[cfg(feature = "binary")]
    #[serde(default)]
    bingraph: BinGraphSection,
    #[cfg(feature = "binary")]
    #[serde(default)]
    binary: Option<codegraph_binary::BinaryConfig>,
    #[serde(default)]
    proof: ProofConfig,
    #[serde(default)]
    lint: LintConfig,
    #[serde(default)]
    attributes: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
struct StorageSection {
    /// `"sqlite"`, `"lmdb"`, `"redis"`, `"memory"`, `"postgres"`, `"mysql"`.
    #[serde(default, rename = "type")]
    type_: Option<String>,
    #[serde(default)]
    dsn: Option<String>,
    #[serde(default)]
    repo_id: Option<u64>,
    #[serde(default)]
    dsns: Vec<String>,
}

impl ConfigV1 {
    /// Normalize into the runtime config and the module bindings it implies.
    pub(super) fn normalize(self, mode: super::AttributeMode) -> Result<ExtractConfig, String> {
        let attributes = super::resolve_attributes(self.attributes, mode)?;
        let (effect_classifier, flow_classifier) = build_classifiers(self.effect_rules);

        let storage_module =
            normalize_storage_id(self.storage.type_.as_deref().unwrap_or("sqlite"));
        let storage_kind = StorageKind::parse(&storage_module);
        let storage_settings = storage_settings_value(
            self.storage.dsn.clone(),
            self.storage.repo_id,
            self.storage.dsns.clone(),
        );

        let code = RoleBindings {
            storage: ModuleBinding {
                module: Some(storage_module.clone()),
                settings: storage_settings.clone(),
            },
            flow: Some(FlowBinding {
                module: Some("symbolic".into()),
                solver: self.proof.solver.clone(),
                settings: proof_settings_value(&self.proof),
            }),
            ..RoleBindings::default()
        };

        let docs = RoleBindings {
            storage: self
                .docgraph
                .storage
                .as_ref()
                .map(doc_storage_binding)
                .unwrap_or_default(),
            ..RoleBindings::default()
        };
        #[cfg(feature = "binary")]
        let binary = RoleBindings {
            storage: self
                .bingraph
                .storage
                .as_ref()
                .map(doc_storage_binding)
                .unwrap_or_default(),
            ..RoleBindings::default()
        };
        #[cfg(not(feature = "binary"))]
        let binary = RoleBindings::default();

        let mut bindings = BTreeMap::new();
        bindings.insert(GraphKind::Code, code);
        bindings.insert(GraphKind::Docs, docs);
        bindings.insert(GraphKind::Binary, binary);

        Ok(ExtractConfig {
            config_version: 1,
            header_language: parse_header_language(self.languages.headers.as_deref()),
            effect_classifier,
            flow_classifier,
            storage: StorageConfig {
                kind: storage_kind,
                module: Some(storage_module),
                dsn: self.storage.dsn,
                repo_id: self.storage.repo_id,
                dsns: self.storage.dsns,
            },
            embedding: super::embedding_config(&self.embedding),
            jev: super::jev_config(&self.jev),
            docgraph: self.docgraph,
            #[cfg(feature = "binary")]
            bingraph: self.bingraph,
            #[cfg(feature = "binary")]
            binary: self.binary.unwrap_or_default(),
            proof: self.proof,
            lint: self.lint,
            source: resolve_source_settings(self.source),
            modules: BTreeMap::new(),
            bindings,
            attributes,
        })
    }
}

/// `[docgraph.storage]` / `[bingraph.storage]` → a module binding.
fn doc_storage_binding(section: &DocGraphStorageSection) -> ModuleBinding {
    let module = section
        .module
        .clone()
        .or_else(|| section.type_.as_deref().map(normalize_storage_id));
    let mut settings = section.settings.clone();
    if let Some(dsn) = &section.dsn {
        settings
            .entry("dsn".to_string())
            .or_insert_with(|| serde_json::Value::String(dsn.clone()));
    }
    ModuleBinding { module, settings }
}

/// `[proof]` → the flow module's settings.
pub(super) fn proof_settings_value(proof: &ProofConfig) -> Settings {
    let mut settings = Settings::new();
    if let Some(value) = proof.solver_timeout_ms {
        settings.insert("timeout_ms".into(), serde_json::json!(value));
    }
    if let Some(value) = proof.solver_rlimit {
        settings.insert("rlimit".into(), serde_json::json!(value));
    }
    if let Some(value) = &proof.replay_mode {
        settings.insert("replay_mode".into(), serde_json::json!(value));
    }
    if let Some(value) = &proof.theories {
        settings.insert("theories".into(), serde_json::json!(value));
    }
    if let Some(value) = &proof.theory_defs {
        settings.insert("theory_defs".into(), serde_json::json!(value));
    }
    if let Some(value) = &proof.theory_files {
        settings.insert("theory_files".into(), serde_json::json!(value));
    }
    settings
}
