//! Per-session state for the adaptive hook.
//!
//! Persisted as `.codegraph/sessions/<key>.state.json`. The key is derived
//! from the harness-provided `session_id` when present, otherwise from
//! `CODEGRAPH_RUN_ID`, otherwise a hashed `cwd` bucketed by 10-minute window
//! so two concurrent sessions in the same repo are not merged silently.
//!
//! All writes are atomic (temp file + rename) and fail-open: state is a
//! signal for decisions, never a requirement for the tool result.

use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

const STATE_VERSION: u64 = 1;
/// Cap on the rolling search history so the state file stays small.
const MAX_SEARCH_HISTORY: usize = 50;
/// Fallback session bucket length (10 minutes) so restarts in the same window
/// share state naturally, but long-lived sessions don't bleed into each other.
const FALLBACK_WINDOW_SEC: u64 = 600;

/// One search observation recorded by the hook.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchEntry {
    /// `sha256` of the normalized query (text never stored by default).
    pub q: String,
    /// `grep` / `rg` / `read_file` / `Read` / …
    pub prog: String,
    /// Number of distinct files hit.
    pub files: u32,
    /// Number of distinct symbols resolved.
    pub sym: u32,
    /// Decision level emitted for this search (0 / 1 / 2).
    pub lvl: u32,
    pub at: u64,
}

/// Current running test failure, if any.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastTest {
    pub cmd: String,
    pub exit: i32,
    pub at: u64,
}

/// Aggregate counters for the current episode.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Counters {
    pub emit: u32,
    pub skip: u32,
    pub bytes: u64,
    pub tool_calls: u32,
}

/// Full session state persisted between hook invocations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionState {
    pub v: u64,
    pub key: String,
    pub source: String,
    pub episode: u64,
    pub search: Vec<SearchEntry>,
    pub reads: Vec<String>,
    pub edits: Vec<String>,
    pub edits_unread: Vec<String>,
    pub last_test: Option<LastTest>,
    pub c: Counters,
    /// Recent decisions (action, level, bytes, outcome) used as reward labels
    /// for the learning engine at P2.
    pub decision_history: Vec<DecisionRecord>,
}

/// One hook decision used as a reward-label sample.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub action: u32, // 0=L0, 1=L1, 2=L2
    pub level: String,
    pub block_bytes: u64,
    /// Outcome label set when the next decision for the same session fires:
    /// `true` if the block was used (agent refetched same symbol / read same
    /// region without follow-up search), `false` if insufficient.
    pub used: Option<bool>,
}

/// Cap on the rolling decision history so the state file stays small.
const MAX_DECISION_HISTORY: usize = 50;

impl SessionState {
    pub fn new(key: String, source: String) -> Self {
        Self {
            v: STATE_VERSION,
            key,
            source,
            episode: 1,
            ..Default::default()
        }
    }

    /// Record a hook decision for later reward labeling.
    pub fn record_decision(&mut self, action: u32, level: &str, block_bytes: u64) {
        self.decision_history.push(DecisionRecord {
            action,
            level: level.to_string(),
            block_bytes,
            used: None,
        });
        if self.decision_history.len() > MAX_DECISION_HISTORY {
            self.decision_history
                .drain(0..self.decision_history.len() - MAX_DECISION_HISTORY);
        }
    }

    /// Mark the most recent unresolved decision as used/not used by the agent.
    pub fn mark_decision_used(&mut self, used: bool) {
        if let Some(rec) = self.decision_history.last_mut() {
            if rec.used.is_none() {
                rec.used = Some(used);
            }
        }
    }

    pub fn record_search(&mut self, q: &str, prog: &str, files: u32, sym: u32, lvl: u32) {
        let mut h = Sha256::new();
        h.update(q.as_bytes());
        let digest = h.finalize();
        let q_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        self.search.push(SearchEntry {
            q: q_hex,
            prog: prog.to_string(),
            files,
            sym,
            lvl,
            at: now_ms(),
        });
        if self.search.len() > MAX_SEARCH_HISTORY {
            self.search.drain(0..self.search.len() - MAX_SEARCH_HISTORY);
        }
    }

    pub fn record_read(&mut self, path: &str) {
        if !self.reads.iter().any(|p| p == path) {
            self.reads.push(path.to_string());
        }
    }

    pub fn record_edit(&mut self, path: &str) {
        if !self.edits.iter().any(|p| p == path) {
            self.edits.push(path.to_string());
            self.edits_unread.push(path.to_string());
        }
    }

    /// Mark an edit as read so `edits_unread` shrinks again.
    pub fn mark_edit_read(&mut self, path: &str) {
        self.edits_unread.retain(|p| p != path);
    }

    pub fn record_test(&mut self, cmd: &str, exit: i32) {
        self.last_test = Some(LastTest {
            cmd: cmd.to_string(),
            exit,
            at: now_ms(),
        });
    }

    pub fn inc_emit(&mut self) {
        self.c.emit += 1;
    }
    pub fn inc_skip(&mut self) {
        self.c.skip += 1;
    }
    pub fn inc_bytes(&mut self, bytes: u64) {
        self.c.bytes = self.c.bytes.saturating_add(bytes);
    }
    pub fn inc_tool_calls(&mut self) {
        self.c.tool_calls += 1;
    }

    pub fn next_episode(&mut self) {
        self.episode += 1;
        self.search.clear();
        self.reads.clear();
        self.edits.clear();
        self.edits_unread.clear();
        self.last_test = None;
        self.c = Counters::default();
    }

    /// Source of truth used as the telemetry `run_id`: `key` when harness or
    /// env provided, otherwise the fallback bucket.
    pub fn run_id(&self) -> &str {
        &self.key
    }
}

/// Where the session key came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionSource {
    Harness,
    Env,
    Fallback,
}

/// Load or create session state for `root`.
pub fn load(root: &Utf8Path, key: &str, source: SessionSource) -> SessionState {
    let path = state_path(root, key);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<SessionState>(&text)
            .unwrap_or_else(|_| SessionState::new(key.to_string(), source_str(source).to_string())),
        Err(_) => SessionState::new(key.to_string(), source_str(source).to_string()),
    }
}

/// Save state atomically. Fail-open: returns `Err` but does not panic; the
/// caller should ignore the error and continue without state.
pub fn save(root: &Utf8Path, state: &SessionState) -> anyhow::Result<()> {
    let dir = root.join(".codegraph").join("sessions");
    std::fs::create_dir_all(&dir)?;
    let path = state_path(root, &state.key);
    let tmp = path.with_extension("tmp");
    let text = serde_json::to_string(state)?;
    std::fs::write(tmp.as_std_path(), &text)?;
    std::fs::rename(tmp.as_std_path(), path.as_std_path())?;
    Ok(())
}

/// Resolve the session key from the payload root and harness ids.
pub fn session_key(
    _root: &Utf8Path,
    cwd: &Utf8Path,
    session_id: Option<&str>,
    run_id_env: Option<&str>,
) -> (String, SessionSource) {
    if let Some(id) = session_id.filter(|s| !s.is_empty()) {
        return (id.to_string(), SessionSource::Harness);
    }
    if let Some(id) = run_id_env.filter(|s| !s.is_empty()) {
        return (id.to_string(), SessionSource::Env);
    }
    // Fallback: hash cwd + 10-minute bucket.
    let bucket = now_ms() / (FALLBACK_WINDOW_SEC * 1000);
    let mut h = Sha256::new();
    h.update(cwd.as_str().as_bytes());
    let digest = h.finalize();
    let short: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    (format!("anon-{short}-{bucket}"), SessionSource::Fallback)
}

fn state_path(root: &Utf8Path, key: &str) -> Utf8PathBuf {
    // Slashes in a key (e.g. a raw cwd) would escape `.codegraph/sessions/`;
    // hex keys are safe, but guard anyway.
    let safe: String = key
        .chars()
        .map(|c| if c == '/' || c == '\\' { '_' } else { c })
        .collect();
    root.join(".codegraph")
        .join("sessions")
        .join(format!("{safe}.json"))
}

fn source_str(s: SessionSource) -> String {
    match s {
        SessionSource::Harness => "harness".to_string(),
        SessionSource::Env => "env".to_string(),
        SessionSource::Fallback => "fallback".to_string(),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;

    #[test]
    fn save_and_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let mut st = SessionState::new("s1".to_string(), "harness".to_string());
        st.record_search("grep foo", "grep", 2, 1, 0);
        st.record_read("src/a.rs");
        st.record_edit("src/b.rs");
        st.inc_emit();
        st.inc_bytes(123);
        save(&root, &st).unwrap();
        let loaded = load(&root, "s1", SessionSource::Harness);
        assert_eq!(loaded.search.len(), 1);
        assert_eq!(loaded.reads, vec!["src/a.rs"]);
        assert_eq!(loaded.edits, vec!["src/b.rs"]);
        assert_eq!(loaded.c.emit, 1);
        assert_eq!(loaded.c.bytes, 123);
    }

    #[test]
    fn search_history_is_capped() {
        let _dir = tempfile::tempdir().unwrap();
        let mut st = SessionState::new("s2".to_string(), "fallback".to_string());
        for i in 0..MAX_SEARCH_HISTORY + 5 {
            st.record_search(&format!("q{i}"), "grep", 1, 1, 0);
        }
        assert_eq!(st.search.len(), MAX_SEARCH_HISTORY);
        // oldest dropped, newest kept.
        let expect = sha256_hex(&format!("q{}", 5));
        assert_eq!(st.search[0].q, expect);
    }

    #[test]
    fn fallback_key_is_deterministic() {
        let root = Utf8Path::new("/repo");
        let cwd = Utf8Path::new("/repo");
        let (k1, s1) = session_key(root, cwd, None, None);
        let (k2, s2) = session_key(root, cwd, None, None);
        assert_eq!(k1, k2);
        assert_eq!(s1, SessionSource::Fallback);
        assert_eq!(s2, SessionSource::Fallback);
        assert!(k1.starts_with("anon-"));
    }

    #[test]
    fn harness_session_wins_over_env() {
        let root = Utf8Path::new("/repo");
        let cwd = Utf8Path::new("/repo");
        let (k, s) = session_key(root, cwd, Some("sess"), Some("env"));
        assert_eq!(k, "sess");
        assert_eq!(s, SessionSource::Harness);
    }

    #[test]
    fn missing_state_file_loads_default() {
        let dir = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let st = load(&root, "nope", SessionSource::Env);
        assert_eq!(st.key, "nope");
        assert_eq!(st.source, "env");
        assert_eq!(st.episode, 1);
    }

    #[allow(dead_code)]
    fn sha256_hex(s: &str) -> String {
        use sha2::Digest;
        let mut h = Sha256::new();
        h.update(s.as_bytes());
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}
