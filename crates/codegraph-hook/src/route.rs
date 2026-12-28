//! Rule-based adaptive router for the hook.
//!
//! Decides, per PostToolUse, whether to skip enrichment (L0), emit a compact
//! pointer (L1), or emit a structured evidence object (L2). Pure Rust, no LLM,
//! fail-open: any graph error falls back to "no decision" so the caller keeps
//! the previous behavior.

use camino::Utf8Path;
use codegraph_api::GraphApi;

use crate::envelope::HookPayload;
use crate::features::Features;

/// Routing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Skip enrichment entirely.
    L0,
    /// Emit a compact pointer (id, location, counts).
    L1,
    /// Emit a structured evidence object (JSON).
    L2,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::L0 => "L0",
            Level::L1 => "L1",
            Level::L2 => "L2",
        }
    }
}

/// Outcome of the rule evaluation.
#[derive(Debug, Clone)]
pub struct Decision {
    pub level: Level,
    pub reasons: Vec<String>,
    /// Estimated bytes if emitted at this level (before budget cap).
    pub est_bytes: u64,
}

/// Evaluate the rule table for one PostToolUse.
///
/// `features` are pre-computed so this function is cheap and deterministic.
pub fn decide(
    _api: &GraphApi,
    _root: &Utf8Path,
    payload: &HookPayload,
    _output: &str,
    features: &Features,
    budget_bytes: usize,
    shadow: bool,
) -> Decision {
    let decision = decide_table(features, budget_bytes);
    let _ = (payload, shadow);
    decision
}

/// Pure rule table — extracted so unit tests don't need a `GraphApi`.
fn decide_table(features: &Features, budget_bytes: usize) -> Decision {
    let mut reasons: Vec<String> = Vec::new();
    let mut level = Level::L2;
    let unique_low_fan_in = features.unique_symbols <= 1.0 && features.fan_in <= 1.0;
    let no_signal = features.ambiguous == 0.0
        && features.mock_count == 0.0
        && features.fixture_count == 0.0
        && features.branchiness < 2.0
        && features.repeat_search == 0.0
        && features.search_expansion == 0.0
        && features.test_failure == 0.0
        && features.unresolved_files == 0.0;
    if unique_low_fan_in && no_signal {
        level = Level::L0;
        reasons.push("unique_low_fan_in".to_string());
    }
    if features.ambiguous > 0.0 {
        level = Level::L2;
        reasons.push("ambiguous".to_string());
    }
    if features.mock_count > 0.0 || features.fixture_count > 0.0 {
        level = Level::L2;
        reasons.push("mock_or_fixture".to_string());
    }
    if features.branchiness >= 2.0 {
        level = Level::L2;
        reasons.push("branchiness".to_string());
    }
    if features.repeat_search > 0.0 {
        level = Level::L2;
        reasons.push("repeat_search".to_string());
    }
    if features.search_expansion > 0.0 {
        level = Level::L2;
        reasons.push("search_expansion".to_string());
    }
    if features.test_failure > 0.0 {
        level = Level::L2;
        reasons.push("test_failure".to_string());
    }
    if features.unresolved_files > 0.0 {
        level = Level::L2;
        reasons.push("unresolved".to_string());
    }
    if level == Level::L2
        && features.fan_in + features.fan_out <= 10.0
        && features.ambiguous == 0.0
        && features.mock_count == 0.0
        && features.fixture_count == 0.0
        && features.branchiness < 2.0
        && features.repeat_search == 0.0
        && features.search_expansion == 0.0
        && features.test_failure == 0.0
        && features.unresolved_files == 0.0
    {
        level = Level::L1;
        reasons.push("cheap_graph_pointer".to_string());
    }
    // A short shell search the agent could have read from the command's own
    // output: the enclosing symbol is in those lines, and a block repeating it
    // plus its callers goes unused. Branchiness and a repeat search alone do
    // not change that — they describe the code and the agent's loop, not a
    // reason the block answers the question. Ambiguity, mock/fixture hits, a
    // failing test, and unresolved paths still earn a block.
    let shell_search = features.tool_shell > 0 && (features.tool_grep > 0 || features.tool_rg > 0);
    let strong_signal = features.ambiguous > 0.0
        || features.mock_count > 0.0
        || features.fixture_count > 0.0
        || features.test_failure > 0.0
        || features.unresolved_files > 0.0;
    if shell_search && features.hits <= 3.0 && features.unique_symbols <= 1.0 && !strong_signal {
        level = Level::L0;
        reasons.push("trivial_shell_search".to_string());
    }
    let est_bytes = match level {
        Level::L0 => 0,
        Level::L1 => features.candidate_bytes_l1 as u64,
        Level::L2 => features.candidate_bytes_l2 as u64,
    };
    if budget_bytes > 0 && est_bytes > budget_bytes as u64 && level == Level::L2 {
        let l1_bytes = features.candidate_bytes_l1 as u64;
        if l1_bytes <= budget_bytes as u64 {
            level = Level::L1;
            reasons.push("budget_l2_too_big".to_string());
        } else {
            level = Level::L0;
            reasons.push("budget_exceeded".to_string());
        }
    }
    Decision {
        level,
        reasons,
        est_bytes,
    }
}

/// Max bytes for a single L1 block (cheap pointer).
pub const L1_MAX_BYTES: u64 = 200;
/// Max bytes for a single L2 block before budget may force downgrade.
pub const L2_MAX_BYTES: u64 = 600;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::Features;

    fn base_features() -> Features {
        Features {
            unique_symbols: 1.0,
            fan_in: 1.0,
            ..Default::default()
        }
    }

    fn decide_stub(f: &Features, budget_bytes: usize) -> Decision {
        decide_table(f, budget_bytes)
    }

    #[test]
    fn unique_low_fan_in_is_l0() {
        let f = base_features();
        let d = decide_stub(&f, 0);
        assert_eq!(d.level, Level::L0);
        assert!(d.reasons.iter().any(|r| r == "unique_low_fan_in"));
    }

    #[test]
    fn ambiguous_escalates_to_l2() {
        let mut f = base_features();
        f.ambiguous = 1.0;
        let d = decide_stub(&f, 0);
        assert_eq!(d.level, Level::L2);
        assert!(d.reasons.iter().any(|r| r == "ambiguous"));
    }

    #[test]
    fn mock_or_fixture_escalates_to_l2() {
        let mut f = base_features();
        f.mock_count = 1.0;
        let d = decide_stub(&f, 0);
        assert_eq!(d.level, Level::L2);
        let mut f2 = base_features();
        f2.fixture_count = 1.0;
        let d2 = decide_stub(&f2, 0);
        assert_eq!(d2.level, Level::L2);
    }

    #[test]
    fn repeat_search_escalates_to_l2() {
        let mut f = base_features();
        f.repeat_search = 1.0;
        let d = decide_stub(&f, 0);
        assert_eq!(d.level, Level::L2);
    }

    #[test]
    fn budget_downgrades_l2_to_l0() {
        let mut f = base_features();
        f.ambiguous = 1.0;
        f.candidate_bytes_l2 = 5000.0;
        f.candidate_bytes_l1 = 5000.0;
        let d = decide_stub(&f, 100);
        assert_eq!(d.level, Level::L0);
        assert!(d.reasons.iter().any(|r| r == "budget_exceeded"));
    }

    #[test]
    fn budget_downgrades_l2_to_l1_when_l1_fits() {
        let mut f = base_features();
        f.ambiguous = 1.0;
        f.candidate_bytes_l2 = 5000.0;
        f.candidate_bytes_l1 = 100.0;
        let d = decide_stub(&f, 600);
        assert_eq!(d.level, Level::L1);
    }

    #[test]
    fn short_shell_search_is_skipped() {
        // `grep -n into_data report.rs` answers itself: the line is in the
        // output, so a block naming the enclosing function goes unused.
        let mut f = Features {
            tool_shell: 1,
            tool_grep: 1,
            hits: 2.0,
            unique_symbols: 1.0,
            fan_in: 4.0,
            branchiness: 3.0,
            repeat_search: 1.0,
            ..Default::default()
        };
        let d = decide_stub(&f, 0);
        assert_eq!(d.level, Level::L0);
        assert!(d.reasons.iter().any(|r| r == "trivial_shell_search"));

        // A mock hit is exactly the case where the block earns its bytes.
        f.mock_count = 1.0;
        let d = decide_stub(&f, 0);
        assert_eq!(d.level, Level::L2);
    }

    #[test]
    fn wide_shell_search_is_not_trivial() {
        let f = Features {
            tool_shell: 1,
            tool_grep: 1,
            hits: 40.0,
            unique_symbols: 9.0,
            ..Default::default()
        };
        let d = decide_stub(&f, 0);
        assert_ne!(d.level, Level::L0, "{d:?}");
    }

    #[test]
    fn sed_range_read_is_not_a_shell_search() {
        // `sed -n '40,44p'` prints the lines the agent asked for; the module's
        // block is the file's symbol list, which stays useful.
        let f = Features {
            tool_shell: 1,
            tool_sed: 1,
            hits: 2.0,
            unique_symbols: 1.0,
            fan_in: 2.0,
            ..Default::default()
        };
        let d = decide_stub(&f, 0);
        assert_ne!(d.level, Level::L0, "{d:?}");
    }
}
