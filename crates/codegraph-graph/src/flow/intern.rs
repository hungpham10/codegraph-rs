//! Interning for state key components.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// A unique key for an interned object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StoreKey(pub u64);

/// An interner for arbitrary objects with structural hashing.
pub struct Interner<T> {
    map: HashMap<StoreKey, T>,
    rev: HashMap<u64, Vec<StoreKey>>, // hash -> keys (for collision resolution)
    next_key: AtomicU64,
}

impl<T: Eq + Hash> Interner<T> {
    pub fn new() -> Self {
        Interner {
            map: HashMap::new(),
            rev: HashMap::new(),
            next_key: AtomicU64::new(1),
        }
    }

    /// Intern an object, returning its key.
    pub fn intern(&mut self, obj: T) -> StoreKey {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        obj.hash(&mut hasher);
        let hash = hasher.finish();

        // Check for existing with same hash and value
        if let Some(keys) = self.rev.get(&hash) {
            for key in keys {
                if self.map[key] == obj {
                    return *key;
                }
            }
        }

        let key = StoreKey(self.next_key.fetch_add(1, Ordering::Relaxed));
        self.map.insert(key, obj);
        self.rev.entry(hash).or_default().push(key);
        key
    }

    /// Get the object for a key.
    pub fn get(&self, key: &impl std::borrow::Borrow<StoreKey>) -> Option<&T> {
        self.map.get(key)
    }

    /// Get the object for a key, or None.
    pub fn get_mut(&mut self, key: &impl std::borrow::Borrow<StoreKey>) -> Option<&mut T> {
        self.map.get_mut(key)
    }
}

/// Components of a state key for interning.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameKey {
    pub func: u64,
    pub pos: usize,
    pub call_site: Option<u64>, // callee slot
    pub regions: Vec<u32>,
    pub loop_state: Vec<(usize, usize)>,
    pub completed_finallys: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CompletionKey {
    pub pending_kind: u8, // 0=Normal, 1=Return, 2=Throw
    pub resume: ResumeTargetKey,
    pub origin_region: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResumeTargetKey {
    ContinueAt(usize),
    ReturnFromFunction,
    EnterCatch { handler_pos: usize },
    PropagateException,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExceptionKey {
    pub ty: u64, // 0=Unknown, otherwise hash of type name
    pub origin_symbol: u64,
    pub origin_line: u32,
    pub relation_kind: u8, // 0=Replaces, 1=Suppresses, 2=Rethrows
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ValueSignature {
    pub bindings: Vec<(u64, u32)>, // (binding hash, version)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PathSignature {
    pub guards: Vec<u64>, // hashes of active branch conditions
}

/// Full state key for deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StateKey {
    pub frames: StoreKey,
    pub completion: StoreKey,
    pub exception: Option<StoreKey>,
    pub values: StoreKey,
    pub path: StoreKey,
    pub visited: StoreKey,
}

/// Global interner instances (one per exploration).
pub struct StateInterners {
    pub frames: Interner<Vec<FrameKey>>,
    pub completion: Interner<Vec<CompletionKey>>,
    pub exception: Interner<ExceptionKey>,
    pub values: Interner<ValueSignature>,
    pub path: Interner<PathSignature>,
    pub visited: Interner<Vec<u64>>,
    pub state: Interner<StateKey>,
}

impl StateInterners {
    pub fn new() -> Self {
        StateInterners {
            frames: Interner::new(),
            completion: Interner::new(),
            exception: Interner::new(),
            values: Interner::new(),
            path: Interner::new(),
            visited: Interner::new(),
            state: Interner::new(),
        }
    }
}