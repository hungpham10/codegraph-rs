//! Learning engine: online logistic regression utility model + champion management
//! + epsilon-greedy explorer.
//!
//! Tất cả chạy trên CPU, không thêm dependency nặng. Champion được lưu atomically
//! vào `.codegraph/intel/champion.json` (local-only, không commit).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const CHAMPION_FILE: &str = "champion.json";
#[allow(dead_code)]
const DEFAULT_EPSILON: f64 = 0.05;
#[allow(dead_code)]
const DEFAULT_EPSILON_CAP: u32 = 2;
#[allow(dead_code)]
const DEFAULT_P_MIN: f64 = 0.9;

/// Mô hình logistic regression online: trọng số cho mỗi action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Champion {
    pub version: String,
    pub trained_at: u64,
    /// Trọng số: action_id → vector (độ dài = số features). action_id: 0=L0, 1=L1, 2=L2.
    pub weights: HashMap<u32, Vec<f64>>,
    /// Metric holdout dùng để so sánh (cost per successful task).
    pub holdout_cost_per_success: Option<f64>,
    /// Số episode đã dùng để train.
    pub episodes: u64,
}

/// Quyền khám phá (epsilon-greedy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm {
    Champion,
    Explore,
}

/// Kết quả chọn action.
#[derive(Debug, Clone, Copy)]
pub struct DecisionPick {
    pub action: u32,   // 0=L0, 1=L1, 2=L2
    pub arm: Arm,
    pub propensity: f64,
    pub scores: [f64; 3],
}

/// Explorer epsilon-greedy (chỉ đổi giữa mức kề nhau).
pub struct Explorer {
    pub epsilon: f64,
    pub cap_per_session: u32,
    pub used_this_session: u32,
    pub rng_seed: u64,
}

impl Explorer {
    pub fn new(epsilon: f64, cap_per_session: u32) -> Self {
        Self {
            epsilon,
            cap_per_session,
            used_this_session: 0,
            rng_seed: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(1),
        }
    }

    /// Chọn action dựa trên điểm champion + exploration.
    /// `adjacent` cho biết các action kề với action champion (dùng cho explore_window=adjacent).
    pub fn pick(
        &mut self,
        champion_action: u32,
        scores: &[f64; 3],
        adjacent: &[u32],
    ) -> DecisionPick {
        let n_adj = adjacent.len() as f64;
        let mut rng = SimpleRng::new(self.rng_seed);
        self.rng_seed = self.rng_seed.wrapping_add(1);

        let explore = self.epsilon > 0.0
            && self.used_this_session < self.cap_per_session
            && rng.next_f64() < self.epsilon;

        if explore {
            self.used_this_session += 1;
            // Chọn ngẫu nhiên một action kề nhau (hoặc champion nếu không có adjacent).
            let target = if adjacent.is_empty() {
                champion_action
            } else {
                adjacent[(rng.next_u64() as usize) % adjacent.len()]
            };
            // Propensity: (1-eps)*1[target==champion] + eps/n_adj
            let p_champion = if target == champion_action { 1.0 } else { 0.0 };
            let propensity = (1.0 - self.epsilon) * p_champion + self.epsilon / n_adj.max(1.0);
            DecisionPick {
                action: target,
                arm: Arm::Explore,
                propensity,
                scores: *scores,
            }
        } else {
            let p_champion = 1.0;
            let propensity = (1.0 - self.epsilon) * p_champion + self.epsilon / n_adj.max(1.0);
            DecisionPick {
                action: champion_action,
                arm: Arm::Champion,
                propensity,
                scores: *scores,
            }
        }
    }
}

/// PRNG đơn giản (xorshift) để không phụ thuộc getrandom.
struct SimpleRng(u64);

impl SimpleRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Engine học: champion + explorer.
pub struct IntelEngine {
    pub champion: Option<Champion>,
    pub explorer: Explorer,
    pub p_min: f64,
    pub intel_dir: PathBuf,
}

impl IntelEngine {
    pub fn new(intel_dir: PathBuf, epsilon: f64, cap: u32, p_min: f64) -> Self {
        let champion = load_champion(&intel_dir);
        let _champion_action = argmax(&[0.0, 0.0, 0.0]); // default L1 until trained
        Self {
            champion,
            explorer: Explorer::new(epsilon, cap),
            p_min,
            intel_dir,
        }
    }

    /// Chọn action cho một quyết định, áp mask P(success) ≥ P_min.
    /// Trả về `None` nếu mọi action đều bị mask (không nên xảy ra với default weights=0).
    pub fn pick(&mut self, scores: &[f64; 3]) -> Option<DecisionPick> {
        let champion_action = self
            .champion
            .as_ref()
            .map(|_| argmax(scores))
            .unwrap_or(1);
        let adjacent = match champion_action {
            0 => vec![1],
            1 => vec![0, 2],
            2 => vec![1],
            _ => vec![],
        };
        let pick = self.explorer.pick(champion_action, scores, &adjacent);

        // Mask P(success) ≥ P_min: nếu action được chọn bị mask, thử downgrade sang mức kề
        // thấp nhất thoả mask; nếu không có → không khám phá, dùng champion nếu thoả mask.
        if sigmoid(pick.scores[pick.action as usize]) < self.p_min {
            let mut candidates: Vec<u32> = match pick.action {
                0 => vec![1, 2],
                1 => vec![0, 2],
                2 => vec![0, 1],
                _ => vec![],
            };
            candidates.push(champion_action);
            candidates.dedup();
            let masked: Vec<u32> = candidates
                .into_iter()
                .filter(|&a| sigmoid(pick.scores[a as usize]) >= self.p_min)
                .collect();
            if let Some(&best) = masked.iter().max_by(|&a, &b| {
                pick.scores[*a as usize]
                    .partial_cmp(&pick.scores[*b as usize])
                    .unwrap_or(std::cmp::Ordering::Equal)
            }) {
                return Some(DecisionPick {
                    action: best,
                    arm: if pick.arm == Arm::Explore && best != champion_action {
                        Arm::Explore
                    } else {
                        Arm::Champion
                    },
                    propensity: pick.propensity,
                    scores: *scores,
                });
            }
            // Fallback: champion nếu thoả mask.
            if sigmoid(pick.scores[champion_action as usize]) >= self.p_min {
                return Some(DecisionPick {
                    action: champion_action,
                    arm: Arm::Champion,
                    propensity: pick.propensity,
                    scores: *scores,
                });
            }
            return None;
        }
        Some(pick)
    }

    /// Cập nhật trọng số từ một mẫu (feature, action, reward) bằng SGD logistic.
    pub fn update(&mut self, features: &[f64], action: u32, reward: f64, lr: f64) {
        let w = self
            .champion
            .get_or_insert_with(|| Champion {
                version: "rules-0".to_string(),
                trained_at: now_secs(),
                weights: HashMap::new(),
                holdout_cost_per_success: None,
                episodes: 0,
            })
            .weights
            .entry(action)
            .or_insert_with(|| vec![0.0; features.len()]);
        let z = dot(w, features);
        let p = sigmoid(z);
        let grad = (reward - p) * lr;
        for (i, wi) in w.iter_mut().enumerate() {
            *wi += grad * features[i];
        }
        self.champion.as_mut().unwrap().episodes += 1;
        let _ = self.intel_dir.as_path();
    }

    /// Lưu champion atomically.
    pub fn save(&self) -> anyhow::Result<()> {
        if let Some(c) = &self.champion {
            let c = c.clone();
            let dir = self.intel_dir.clone();
            std::thread::spawn(move || {
                let _ = std::fs::create_dir_all(&dir);
                let champion_path = dir.join(CHAMPION_FILE);
                let tmp = champion_path.with_extension("tmp");
                let text = serde_json::to_string(&c).unwrap_or_default();
                if let Err(e) = std::fs::write(tmp.as_path(), &text) {
                    eprintln!("codegraph intel: write champion tmp failed: {e}");
                    return;
                }
                if let Err(e) = std::fs::rename(tmp.as_path(), champion_path.as_path()) {
                    eprintln!("codegraph intel: rename champion failed: {e}");
                }
            });
        }
        Ok(())
    }

    /// So sánh champion với rule-based policy trên holdout (skeleton, P2 dùng để đánh giá).
    pub fn evaluate(&self, _holdout_dir: &Path) -> anyhow::Result<f64> {
        // TODO: thực sự load holdout JSONL, tính cost per successful task cho champion vs rule.
        Ok(self
            .champion
            .as_ref()
            .and_then(|c| c.holdout_cost_per_success)
            .unwrap_or(f64::INFINITY))
    }
}

fn argmax(scores: &[f64]) -> u32 {
    scores
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(i, _)| i as u32)
        .unwrap_or(1)
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

fn dot(w: &[f64], x: &[f64]) -> f64 {
    w.iter().zip(x.iter()).map(|(a, b)| a * b).sum()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Tải champion từ `.codegraph/intel/champion.json`.
fn load_champion(intel_dir: &Path) -> Option<Champion> {
    let path = intel_dir.join(CHAMPION_FILE);
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigmoid_range() {
        assert!((sigmoid(0.0) - 0.5).abs() < 1e-9);
        assert!(sigmoid(10.0) > sigmoid(0.0));
        assert!(sigmoid(-10.0) < sigmoid(0.0));
    }

    #[test]
    fn explore_cap_respected() {
        let mut e = Explorer::new(1.0, 1);
        let scores = [0.5, 0.5, 0.5];
        let _ = e.pick(1, &scores, &[0, 2]);
        assert_eq!(e.used_this_session, 1);
        let _ = e.pick(1, &scores, &[0, 2]);
        // Cap reached → should not explore again (explore=false).
        let pick = e.pick(1, &scores, &[0, 2]);
        assert_eq!(pick.arm, Arm::Champion);
    }

    #[test]
    fn propensities_sum_sensible() {
        let mut e = Explorer::new(0.0, 0);
        let scores = [1.0, 0.0, -1.0];
        let pick = e.pick(0, &scores, &[1]);
        assert_eq!(pick.action, 0);
        assert!((pick.propensity - 1.0).abs() < 1e-9);
    }

    #[test]
    fn update_changes_weights() {
        let dir = tempfile::tempdir().unwrap();
        let intel_dir = dir.path().to_path_buf();
        let mut eng = IntelEngine::new(intel_dir, 0.0, 0, 0.5);
        let features = [1.0, 0.0, 0.0];
        eng.update(&features, 0, 1.0, 0.1);
        let w = eng.champion.as_ref().unwrap().weights.get(&0).unwrap();
        assert!(w[0] > 0.0);
    }

    #[test]
    fn mask_blocks_low_p() {
        let dir = tempfile::tempdir().unwrap();
        let intel_dir = dir.path().to_path_buf();
        let mut eng = IntelEngine::new(intel_dir, 0.0, 0, 0.9);
        // Scores rất thấp cho mọi action → mask hết → None.
        let scores = [-10.0, -10.0, -10.0];
        assert!(eng.pick(&scores).is_none());
    }
}
