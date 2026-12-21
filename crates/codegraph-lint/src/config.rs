//! Read `[lint]` from a project's `.codegraph/config.toml`.
//!
//! This lets a project keep the coverage threshold + selectors/test paths in
//! the same config file the indexer uses, instead of a second
//! `.codegraph/policy.toml`. Returns `None` when the section is absent or
//! disabled.

use codegraph_extract::ExtractConfig;

/// Coverage config from `.codegraph/config.toml` `[lint]`, if set.
pub fn load_coverage(root: &camino::Utf8Path) -> Option<crate::policy::CoverageConfig> {
    let cfg = ExtractConfig::load(root);
    let c = cfg.lint.coverage.as_ref()?;
    Some(crate::policy::CoverageConfig {
        line: c.line,
        test_paths: c.test_paths.clone(),
        layers: c
            .layers
            .iter()
            .map(|l| crate::policy::LayerSpec {
                name: l.name.clone(),
                paths: l.paths.clone(),
            })
            .collect(),
        selectors: c
            .selectors
            .iter()
            .map(|s| crate::policy::SelectorSpec {
                layers: s.layers.clone(),
                min_lines: s.min_lines,
            })
            .collect(),
    })
}
