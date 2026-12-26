//! Feature extraction for the adaptive hook decision model.
//!
//! Pulls signals from the hook payload, the real tool result, the session
//! state, and the CodeGraph graph into a flat feature vector. No graph
//! structure is assumed beyond what `GraphApi` exposes; missing data is
//! simply encoded as zero / false so the model keeps running.

use camino::Utf8Path;
use codegraph_api::GraphApi;

use crate::envelope::HookPayload;
use crate::hmm::{HmmModel, observation_for, Phase as HmmPhase};
use crate::state::SessionState;

/// Extracted feature vector, ordered deliberately so downstream models can
/// rely on column positions without re-reading docs.
#[derive(Debug, Clone, Default)]
pub struct Features {
    /// Task group inferred from behavior / harness label.
    pub task_category: u8, // 0=unknown 1=lookup 2=unittest 3=debug 4=refactor 5=trace
    /// Source of the task label.
    pub task_source: u8, // 0=heuristic 1=harness

    /// Tool being enriched.
    pub tool_grep: u8,
    pub tool_rg: u8,
    pub tool_read: u8,
    pub tool_shell: u8,
    pub tool_find: u8,
    pub tool_sed: u8,
    pub tool_native_grep: u8,

    /// Search signals.
    pub hits: f64,
    pub files: f64,
    pub unique_symbols: f64,
    pub query_seen_n: f64,
    pub repeat_search: f64,
    pub search_expansion: f64,

    /// Graph signals.
    pub fan_in: f64,
    pub fan_out: f64,
    pub ambiguous: f64,
    pub ambiguous_candidates: f64,
    pub branchiness: f64,
    pub unresolved_files: f64,

    /// Code signals.
    pub mock_count: f64,
    pub fixture_count: f64,
    pub impl_count: f64,
    pub test_file_ratio: f64,

    /// Session signals.
    pub phase_explore: f64,
    pub phase_understand: f64,
    pub phase_implement: f64,
    pub phase_verify: f64,
    pub phase_debug: f64,
    /// HMM posterior over hidden phases (P3). Only nonzero when
    /// [intel] state_model = "hmm".
    pub phase_posterior_explore: f64,
    pub phase_posterior_understand: f64,
    pub phase_posterior_implement: f64,
    pub phase_posterior_verify: f64,
    pub phase_posterior_debug: f64,
    pub edits: f64,
    pub edits_unread: f64,
    pub reads_after_edit: f64,
    pub test_failure: f64,
    pub tool_calls_in_episode: f64,

    /// Cost signals (candidates, not emitted bytes).
    pub candidate_bytes_l1: f64,
    pub candidate_bytes_l2: f64,
    pub graph_ms: f64,
    pub freshness_ms: f64,
}

impl Features {
    /// Total number of feature columns.
    pub const LEN: usize = 44;

    /// Flatten into `f64` vector in the documented order.
    pub fn as_vec(&self) -> Vec<f64> {
        vec![
            self.task_category as f64,
            self.task_source as f64,
            self.tool_grep as f64,
            self.tool_rg as f64,
            self.tool_read as f64,
            self.tool_shell as f64,
            self.tool_find as f64,
            self.tool_sed as f64,
            self.tool_native_grep as f64,
            self.hits,
            self.files,
            self.unique_symbols,
            self.query_seen_n,
            self.repeat_search,
            self.search_expansion,
            self.fan_in,
            self.fan_out,
            self.ambiguous,
            self.ambiguous_candidates,
            self.branchiness,
            self.unresolved_files,
            self.mock_count,
            self.fixture_count,
            self.impl_count,
            self.test_file_ratio,
            self.phase_explore,
            self.phase_understand,
            self.phase_implement,
            self.phase_verify,
            self.phase_debug,
            self.phase_posterior_explore,
            self.phase_posterior_understand,
            self.phase_posterior_implement,
            self.phase_posterior_verify,
            self.phase_posterior_debug,
            self.edits,
            self.edits_unread,
            self.reads_after_edit,
            self.test_failure,
            self.tool_calls_in_episode,
            self.candidate_bytes_l1,
            self.candidate_bytes_l2,
            self.graph_ms,
            self.freshness_ms,
        ]
    }
}

/// Extract all features for one PostToolUse decision.
pub async fn extract(
    api: &GraphApi,
    _root: &Utf8Path,
    payload: &HookPayload,
    output: &str,
    state: &SessionState,
    started_at: std::time::Instant,
    state_model: &str,
) -> Features {
    let mut f = Features::default();

    // Task.
    let (cat, src) = classify_task(payload, output, state);
    f.task_category = cat;
    f.task_source = src;

    // Tool.
    match payload.surface {
        crate::envelope::Surface::Shell => {
            f.tool_shell = 1;
            if let Some(cmd) = &payload.command {
                let first = cmd.split_whitespace().next().unwrap_or("");
                match first {
                    "grep" => f.tool_grep = 1,
                    "rg" => f.tool_rg = 1,
                    "find" => f.tool_find = 1,
                    "sed" => f.tool_sed = 1,
                    _ => {}
                }
            }
        }
        crate::envelope::Surface::Tool => match payload.tool_name.as_str() {
            "Grep" | "grep" => f.tool_native_grep = 1,
            "read_file" | "Read" => f.tool_read = 1,
            _ => {}
        },
    }

    // Search signals from output text.
    let hits = count_hits(output);
    let files = count_distinct_files(output);
    f.hits = hits as f64;
    f.files = files as f64;

    // Graph signals: resolve each unique hit line to a symbol.
    let matches = parse_grep_lines(output);
    let mut unique_symbols: Vec<u64> = Vec::new();
    let mut fan_in: f64 = 0.0;
    let mut fan_out: f64 = 0.0;
    let mut ambiguous_count: f64 = 0.0;
    let mut ambiguous_candidates: f64 = 0.0;
    let mut branchiness: f64 = 0.0;
    let mut unresolved_files: f64 = 0.0;

    for (path, line) in &matches {
        match api.symbol_at(path, *line).await {
            Some(sym) => {
                if !unique_symbols.contains(&sym.id) {
                    unique_symbols.push(sym.id);
                }
                // caller / callee counts (bounded so outliers don't dominate).
                if let Ok(c) = api.callers(sym.id, 1).await {
                    fan_in += c.len().min(50) as f64;
                }
                if let Ok(callees) = api.callees(sym.id).await {
                    fan_out += callees.len().min(50) as f64;
                }
                if let Ok(flow) = api.flow(sym.id).await {
                    branchiness += count_branch_markers(&flow.chain) as f64;
                }
                // Ambiguity: resolve by name to see if several candidates exist.
                if let Ok(res) = api.resolve(&sym.name, sym.id).await {
                    if res.ambiguous {
                        ambiguous_count += 1.0;
                        ambiguous_candidates += res.matches.len() as f64;
                    }
                }
            }
            None => {
                unresolved_files += 1.0;
            }
        }
    }
    f.unique_symbols = unique_symbols.len() as f64;
    f.fan_in = fan_in;
    f.fan_out = fan_out;
    f.ambiguous = if ambiguous_count > 0.0 { 1.0 } else { 0.0 };
    f.ambiguous_candidates = ambiguous_candidates;
    f.branchiness = branchiness;
    f.unresolved_files = unresolved_files;

    // Code signals: mock / fixture / implementation by path name.
    let mut mock_count: f64 = 0.0;
    let mut fixture_count: f64 = 0.0;
    let mut impl_count: f64 = 0.0;
    let mut test_files: f64 = 0.0;
    let total_files: f64 = files.max(1) as f64;

    let paths: Vec<String> = output.lines().filter_map(path_of).collect();
    for path in paths {
        let low = path.to_ascii_lowercase();
        if low.contains("mock") || low.contains("fake") || low.contains("stub") {
            mock_count += 1.0;
        }
        if low.contains("fixture") || low.contains("test_") || low.contains("_test") {
            fixture_count += 1.0;
            test_files += 1.0;
        } else if low.contains("impl") || low.contains("impl_") {
            impl_count += 1.0;
        }
    }
    f.mock_count = mock_count;
    f.fixture_count = fixture_count;
    f.impl_count = impl_count;
    f.test_file_ratio = if total_files > 0.0 {
        test_files / total_files
    } else {
        0.0
    };

    // Session signals.
    let n_search = state.search.len() as f64;
    let query_hex = sha256_hex(&query_of(output));
    let query_seen_n = state.search.iter().filter(|e| e.q == query_hex).count() as f64;
    let repeat_search = if query_seen_n > 0.0 { 1.0 } else { 0.0 };
    let search_expansion = if n_search > 0.0 && hits > 0 {
        // heuristic: current hits exceed previous max hits for this query.
        let prev_max = state
            .search
            .iter()
            .filter(|e| e.q == query_hex)
            .map(|e| e.files as f64)
            .fold(0.0f64, f64::max);
        if hits as f64 > prev_max {
            1.0
        } else {
            0.0
        }
    } else {
        0.0
    };
    f.query_seen_n = query_seen_n;
    f.repeat_search = repeat_search;
    f.search_expansion = search_expansion;

    let phase = classify_phase(state, payload);
    match phase {
        Phase::Explore => f.phase_explore = 1.0,
        Phase::Understand => f.phase_understand = 1.0,
        Phase::Implement => f.phase_implement = 1.0,
        Phase::Verify => f.phase_verify = 1.0,
        Phase::Debug => f.phase_debug = 1.0,
    }
    f.edits = state.edits.len() as f64;
    f.edits_unread = state.edits_unread.len() as f64;
    f.reads_after_edit = state.reads.len() as f64;
    f.test_failure = if let Some(t) = &state.last_test {
        if t.exit != 0 {
            1.0
        } else {
            0.0
        }
    } else {
        0.0
    };
    f.tool_calls_in_episode = state.c.tool_calls as f64;

    // HMM posterior over hidden phases (P3).
    if state_model == "hmm" {
        let mut obs: Vec<usize> = Vec::new();
        for s in &state.search {
            obs.push(observation_for(&s.prog, state.edits.len()));
        }
        obs.push(observation_for(&payload.tool_name, state.edits.len()));
        let model = HmmModel::default();
        let post = model.forward(&obs);
        f.phase_posterior_explore = post[HmmPhase::Explore.index()];
        f.phase_posterior_understand = post[HmmPhase::Understand.index()];
        f.phase_posterior_implement = post[HmmPhase::Implement.index()];
        f.phase_posterior_verify = post[HmmPhase::Verify.index()];
        f.phase_posterior_debug = post[HmmPhase::Debug.index()];
    }

    // Cost signals.
    f.graph_ms = 0.0; // filled by caller if it times graph calls
    f.freshness_ms = started_at.elapsed().as_millis() as f64;

    // Candidate block sizes (bytes) estimated from the enriched symbols.
    // Caller supplies these after rendering; default to a rough estimate here.
    f.candidate_bytes_l1 = estimate_l1_bytes(&matches, &unique_symbols);
    f.candidate_bytes_l2 = estimate_l2_bytes(&matches, &unique_symbols, fan_in, fan_out);

    f
}

/// Candidate block size for L1 pointer: one compact line per symbol.
fn estimate_l1_bytes(matches: &[(String, u32)], _syms: &[u64]) -> f64 {
    // ~120 bytes per symbol header + caller/callee counts.
    (matches.len().min(10) as f64) * 120.0
}

/// Candidate block size for L2 evidence: compact JSON per symbol + evidence.
fn estimate_l2_bytes(matches: &[(String, u32)], _syms: &[u64], fan_in: f64, fan_out: f64) -> f64 {
    // ~250 bytes per symbol + edges + evidence entries.
    let syms = matches.len().min(10) as f64;
    syms * 250.0 + (fan_in + fan_out) * 8.0
}

/// Extract the normalized query text from output for repeat detection.
fn query_of(output: &str) -> String {
    // Best effort: first identifier-ish token in the output, else whole output
    // truncated. Caller is expected to pass the real query separately in P1+;
    // here we just hash the first line for session dedupe.
    output
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string()
}

/// Heuristic task category from the behavior observed so far.
fn classify_task(_payload: &HookPayload, _output: &str, state: &SessionState) -> (u8, u8) {
    // Default: lookup.
    let mut cat: u8 = 1;
    let src: u8 = 0;
    if !state.edits.is_empty() && !state.reads.is_empty() {
        cat = 3; // debug
    }
    // Test files present and last test failed => debug.
    if state
        .last_test
        .as_ref()
        .map(|t| t.exit != 0)
        .unwrap_or(false)
    {
        cat = 3;
    }
    // Many reads after edits with no new edits => understand / refactor.
    if state.reads.len() > 3 && state.edits.is_empty() {
        cat = 4; // refactor
    }
    // Many writes / test files => unittest.
    if state.edits.iter().any(|p| {
        let low = p.to_ascii_lowercase();
        low.contains("test") || low.contains("spec")
    }) {
        cat = 2;
    }

    (cat, src)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum Phase {
    Explore,
    Understand,
    Implement,
    Verify,
    Debug,
}

fn classify_phase(state: &SessionState, _payload: &HookPayload) -> Phase {
    if let Some(t) = &state.last_test {
        if t.exit != 0 {
            return Phase::Debug;
        }
        return Phase::Verify;
    }
    if !state.edits.is_empty() {
        return Phase::Implement;
    }
    if state.reads.len() > 2 {
        return Phase::Understand;
    }
    Phase::Explore
}

/// Count unique file paths in `path:line:content` output.
fn count_hits(output: &str) -> u32 {
    output.lines().filter(|l| path_of(l).is_some()).count() as u32
}

/// Count distinct files in output.
fn count_distinct_files(output: &str) -> u32 {
    let mut seen = std::collections::HashSet::new();
    for l in output.lines() {
        if let Some(p) = path_of(l) {
            seen.insert(p);
        }
    }
    seen.len() as u32
}

/// Parse `path:line` pairs from grep/rg-style output.
fn parse_grep_lines(output: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    for l in output.lines() {
        if let Some((p, ln)) = split_path_line(l) {
            out.push((p, ln));
        }
    }
    out
}

/// Split a single `path:line:…` line into (path, line).
fn split_path_line(s: &str) -> Option<(String, u32)> {
    let start = if s.len() >= 2 && s.as_bytes()[1] == b':' {
        2
    } else {
        0
    };
    let colon = s[start..].find(':')?;
    let colon = start + colon;
    let path = &s[..colon];
    let rest = &s[colon + 1..];
    let line_colon = rest.find(':')?;
    let ln = rest[..line_colon].parse::<u32>().ok()?;
    Some((path.to_string(), ln))
}

/// Extract a candidate file path from a line (best effort).
fn path_of(line: &str) -> Option<String> {
    split_path_line(line).map(|(p, _)| p)
}

/// Count branch markers (if / loop / switch) in a flow chain.
fn count_branch_markers(chain: &[u64]) -> u32 {
    const BRANCH: &[u64] = &[
        3,  // IF_TRUE
        4,  // IF_FALSE
        5,  // BRANCH_END
        1,  // LOOP
        7,  // LOOP_BACK
        8,  // SWITCH_CASE
        20, // SWITCH_START
        19, // SWITCH_CLOSE
    ];
    chain.iter().filter(|&&id| BRANCH.contains(&id)).count() as u32
}

/// sha256 hex of a string (deterministic, never stores raw text).
pub fn sha256_hex(s: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_path_line_basic() {
        assert_eq!(
            split_path_line("src/a.rs:42:fn foo() {}"),
            Some(("src/a.rs".to_string(), 42))
        );
        assert_eq!(
            split_path_line("a.rs:7:x = foo()"),
            Some(("a.rs".to_string(), 7))
        );
        assert_eq!(split_path_line("no colon here"), None);
        assert_eq!(split_path_line(":bad"), None);
    }

    #[test]
    fn count_branch_markers_detects_if_and_loop() {
        let chain = vec![100, 3, 200, 1, 300, 5, 400];
        assert_eq!(count_branch_markers(&chain), 3); // IF_TRUE, LOOP, BRANCH_END
    }

    #[test]
    fn features_len_matches_as_vec() {
        let f = Features::default();
        assert_eq!(f.as_vec().len(), Features::LEN);
        let mut nonzero = Features {
            tool_grep: 1,
            ..Default::default()
        };
        nonzero.hits = 5.0;
        nonzero.ambiguous = 1.0;
        let v = nonzero.as_vec();
        assert_eq!(v.len(), Features::LEN);
        assert_eq!(v[2], 1.0); // tool_grep
        assert_eq!(v[9], 5.0); // hits
        assert_eq!(v[17], 1.0); // ambiguous
    }

    #[test]
    fn query_seen_n_uses_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let _root = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let mut st = SessionState::new("s".to_string(), "harness".to_string());
        st.record_search("grep check_closeness", "grep", 1, 1, 0);
        // feature extraction isn't async here; just confirm sha256 matches.
        let expect = sha256_hex("grep check_closeness");
        assert_eq!(st.search[0].q, expect);
    }

    #[test]
    fn l1_bytes_scales_with_matches() {
        let empty: Vec<(String, u32)> = Vec::new();
        let many: Vec<(String, u32)> = (0..10).map(|i| (format!("f{i}.rs",), i as u32)).collect();
        assert!(estimate_l1_bytes(&many, &[]) > estimate_l1_bytes(&empty, &[]));
    }
}
