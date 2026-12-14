//! Exploration budget and statistics.

/// Hard caps for exploration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExplorationBudget {
    pub max_states: usize,
    pub max_steps: usize,
    pub max_depth: usize,
    pub max_loop_iter: usize,
}

impl Default for ExplorationBudget {
    fn default() -> Self {
        ExplorationBudget {
            max_states: 20_000,
            max_steps: 50_000,
            max_depth: 32,
            max_loop_iter: 2,
        }
    }
}

impl ExplorationBudget {
    pub fn new(
        max_states: usize,
        max_steps: usize,
        max_depth: usize,
        max_loop_iter: usize,
    ) -> Self {
        ExplorationBudget {
            max_states,
            max_steps,
            max_depth,
            max_loop_iter,
        }
    }
}

/// Statistics collected during exploration.
#[derive(Debug, Clone, Default)]
#[expect(dead_code)]
pub struct ExplorationStats {
    pub states_explored: usize,
    pub states_deduped: usize,
    pub steps_total: usize,
    pub frames_peak: usize,
    pub memory_bytes: u64,
}

/// Error when budget is exceeded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("exploration budget exceeded: {0}")]
#[expect(dead_code)]
pub struct BudgetExceeded(pub String);

#[expect(dead_code)]
impl BudgetExceeded {
    pub fn states() -> Self {
        BudgetExceeded("max states reached".to_string())
    }
    pub fn steps() -> Self {
        BudgetExceeded("max steps reached".to_string())
    }
    pub fn depth() -> Self {
        BudgetExceeded("max depth reached".to_string())
    }
}
