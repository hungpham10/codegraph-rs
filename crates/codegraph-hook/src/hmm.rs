#![allow(clippy::indexing_slicing, clippy::manual_range_contains)]

//! Hidden Markov Model for agent phase estimation.
//!
//! 5 hidden states: Explore, Understand, Implement, Verify, Debug.
//! Observations are tool types derived from hook payload / session behavior.
//! Forward algorithm computes P(S_t | O_1..O_t) — the posterior over hidden
//! states given the observed tool sequence. Transition/emission matrices can
//! be learned from session history (telemetry JSONL); with no history they
//! fall back to sensible heuristics.
//!
//! HMM does NOT replace the decision model — it only adds a
//! `phase_posterior_*` feature to the feature vector.

/// Hidden agent phases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    Explore = 0,
    Understand = 1,
    Implement = 2,
    Verify = 3,
    Debug = 4,
}

impl Phase {
    pub const ALL: [Phase; 5] = [
        Phase::Explore,
        Phase::Understand,
        Phase::Implement,
        Phase::Verify,
        Phase::Debug,
    ];
    pub fn index(self) -> usize {
        self as usize
    }
}

/// Observation types derived from tool calls / session behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Observation {
    Grep = 0,       // grep/rg/native-grep — searching identifiers
    Read = 1,       // read_file/Read — understanding code
    ShellEdit = 2,  // write/edit — implementing
    TestRun = 3,    // test/build — verifying
    ShellOther = 4, // other shell — general exploration
    Other = 5,      // unknown
}

impl Observation {
    pub const COUNT: usize = 6;
    pub fn index(self) -> usize {
        self as usize
    }
}

/// HMM model: 5 hidden states × N observations.
#[derive(Debug, Clone)]
pub struct HmmModel {
    /// Initial state distribution (length 5), sums to 1.
    pub pi: [f64; 5],
    /// Transition matrix A[i][j] = P(S_{t+1}=j | S_t=i), rows sum to 1.
    pub a: [[f64; 5]; 5],
    /// Emission matrix B[i][k] = P(O_t=k | S_t=i), rows sum to 1.
    pub b: [[f64; Observation::COUNT]; 5],
}

impl Default for HmmModel {
    fn default() -> Self {
        // Heuristic priors: sessions usually start exploring.
        let pi = [
            0.6,  // Explore (0)
            0.2,  // Understand (1)
            0.1,  // Implement (2)
            0.05, // Verify (3)
            0.05, // Debug (4)
        ];

        // Default transitions: mostly stay in same phase.
        let stay = 0.7f64;
        let move_p = (1.0 - stay) / 4.0;
        let mut a = [[0.0f64; 5]; 5];
        a[0] = [stay, move_p, move_p, move_p, move_p];
        a[1] = [move_p, stay, move_p, move_p, move_p];
        a[2] = [move_p, move_p, stay, move_p, move_p];
        a[3] = [move_p, move_p, move_p, stay, move_p];
        a[4] = [move_p, move_p, move_p, move_p, stay];
        // Implement (2) -> Verify (3) more likely.
        a[2][3] = 0.4;
        a[2][2] = 0.4;
        let rest = 0.2 / 3.0;
        a[2][0] = rest; // Explore
        a[2][1] = rest; // Understand
        a[2][4] = rest; // Debug
                        // Debug (4) -> Explore (0)/Understand (1) more likely.
        a[4][0] = 0.3;
        a[4][1] = 0.3;
        a[4][4] = 0.2;
        let rest = 0.1 / 2.0;
        a[4][2] = rest; // Implement
        a[4][3] = rest; // Verify

        // Default emissions: each phase prefers certain observations.
        let mut b = [[0.1f64; Observation::COUNT]; 5];
        // Explore (0): likes Grep (0)/ShellOther (4).
        b[0][Observation::Grep.index()] = 0.5;
        b[0][Observation::ShellOther.index()] = 0.3;
        b[0][Observation::Read.index()] = 0.1;
        b[0][Observation::Other.index()] = 0.1;
        // Understand (1): likes Read (1).
        b[1][Observation::Read.index()] = 0.6;
        b[1][Observation::Grep.index()] = 0.2;
        b[1][Observation::Other.index()] = 0.2;
        // Implement (2): likes ShellEdit (2).
        b[2][Observation::ShellEdit.index()] = 0.7;
        b[2][Observation::Other.index()] = 0.3;
        // Verify (3): likes TestRun (3).
        b[3][Observation::TestRun.index()] = 0.7;
        b[3][Observation::Read.index()] = 0.2;
        b[3][Observation::Other.index()] = 0.1;
        // Debug (4): likes TestRun (3) + ShellOther (4).
        b[4][Observation::TestRun.index()] = 0.4;
        b[4][Observation::ShellOther.index()] = 0.4;
        b[4][Observation::Read.index()] = 0.1;
        b[4][Observation::Other.index()] = 0.1;

        Self { pi, a, b }
    }
}

impl HmmModel {
    /// Forward algorithm: compute P(S_t | O_1..O_t) for the last observation.
    /// Returns posterior distribution over the 5 phases (sums to 1).
    pub fn forward(&self, observations: &[usize]) -> [f64; 5] {
        if observations.is_empty() {
            return self.pi;
        }

        let mut alpha = [0.0f64; 5];
        let o0 = observations[0].clamp(0, Observation::COUNT - 1);
        for i in 0..5 {
            alpha[i] = self.pi[i] * self.b[i][o0];
        }
        normalize(&mut alpha);

        for &o in &observations[1..] {
            let o = o.clamp(0, Observation::COUNT - 1);
            let mut next = [0.0f64; 5];
            for j in 0..5 {
                let mut trans = 0.0f64;
                for i in 0..5 {
                    trans += alpha[i] * self.a[i][j];
                }
                next[j] = trans * self.b[j][o];
            }
            alpha = next;
            normalize(&mut alpha);
        }
        alpha
    }

    /// Train transition/emission from labeled observation sequences.
    pub fn train_supervised(&mut self, sequences: &[(&[usize], &[usize])]) {
        let mut pi_count = [0.0f64; 5];
        let mut a_count = [[0.0f64; 5]; 5];
        let mut b_count = [[0.0f64; Observation::COUNT]; 5];

        for (obs, states) in sequences {
            let n = obs.len().min(states.len());
            if n == 0 {
                continue;
            }
            pi_count[states[0]] += 1.0;
            for t in 0..n {
                let s = states[t];
                let o = obs[t].clamp(0, Observation::COUNT - 1);
                b_count[s][o] += 1.0;
                if t + 1 < n {
                    a_count[s][states[t + 1]] += 1.0;
                }
            }
        }

        let pi_sum: f64 = pi_count.iter().sum();
        if pi_sum > 0.0 {
            for i in 0..5 {
                self.pi[i] = pi_count[i] / pi_sum;
            }
        }
        for i in 0..5 {
            let row_sum: f64 = a_count[i].iter().sum();
            if row_sum > 0.0 {
                for j in 0..5 {
                    self.a[i][j] = a_count[i][j] / row_sum;
                }
            }
        }
        for i in 0..5 {
            let row_sum: f64 = b_count[i].iter().sum();
            if row_sum > 0.0 {
                for k in 0..Observation::COUNT {
                    self.b[i][k] = b_count[i][k] / row_sum;
                }
            }
        }
    }
}

fn normalize(v: &mut [f64]) {
    let sum: f64 = v.iter().sum();
    if sum > 0.0 {
        for x in v.iter_mut() {
            *x /= sum;
        }
    }
}

/// Map a tool name to an observation.
pub fn observation_for(tool_name: &str, _session_edits: usize) -> usize {
    let t = tool_name.to_ascii_lowercase();
    if t == "grep" || t == "rg" || t == "native-grep" {
        return Observation::Grep.index();
    }
    if t == "read_file" || t == "read" {
        return Observation::Read.index();
    }
    if t == "write" || t == "search_replace" || t == "edit" || t == "mledit" {
        return Observation::ShellEdit.index();
    }
    if t == "run_terminal_command" {
        return Observation::ShellOther.index();
    }
    Observation::Other.index()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_sums_to_one() {
        let model = HmmModel::default();
        let obs = vec![
            Observation::Grep.index(),
            Observation::Read.index(),
            Observation::ShellEdit.index(),
            Observation::TestRun.index(),
        ];
        let post = model.forward(&obs);
        let sum: f64 = post.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6, "sum={sum}");
        for p in post {
            assert!((0.0..=1.0).contains(&p));
        }
    }

    #[test]
    fn empty_observations_returns_prior() {
        let model = HmmModel::default();
        let post = model.forward(&[]);
        assert!((post[0] - 0.6).abs() < 1e-6);
    }

    #[test]
    fn test_run_pushes_verify_debug() {
        let model = HmmModel::default();
        let post = model.forward(&[Observation::TestRun.index()]);
        assert!(post[Phase::Verify.index()] > model.pi[Phase::Verify.index()]);
        assert!(post[Phase::Debug.index()] > model.pi[Phase::Debug.index()]);
    }

    #[test]
    fn train_supervised_changes_model() {
        let mut model = HmmModel::default();
        let before = model.b[Phase::Implement.index()][Observation::ShellEdit.index()];
        let obs = vec![
            Observation::ShellEdit.index(),
            Observation::ShellEdit.index(),
        ];
        let states = vec![Phase::Implement.index(), Phase::Implement.index()];
        model.train_supervised(&[(&obs, &states)]);
        let after = model.b[Phase::Implement.index()][Observation::ShellEdit.index()];
        assert!(after > before);
    }
}
