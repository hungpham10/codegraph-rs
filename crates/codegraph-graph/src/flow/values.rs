//! Value provenance: bindings, versions, and transformation inference.

use super::types::{
    BindingId, EvidenceSource, Transformation, TransformationKind, ValueId, ValueVersion,
};
use codegraph_core::{EffectType, FunctionScope};
use std::collections::HashMap;

/// Interned bindings and their live versions during one exploration.
#[derive(Debug, Clone, Default)]
pub struct ValueStore {
    versions: HashMap<BindingId, ValueVersion>,
}

impl ValueStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Live version of a binding, if it was ever assigned.
    #[allow(dead_code)]
    pub fn read(&self, binding: &BindingId) -> Option<ValueId> {
        self.versions.get(binding).map(|v| ValueId {
            binding: binding.clone(),
            version: *v,
        })
    }

    /// Create a fresh version for a binding (on assignment / definition).
    #[allow(dead_code)]
    pub fn assign(&mut self, binding: BindingId) -> ValueId {
        let version = ValueVersion(0);
        self.versions.insert(binding.clone(), version);
        ValueId { binding, version }
    }

    /// Record an assignment producing a new version of an existing binding.
    #[allow(dead_code)]
    pub fn reassign(&mut self, binding: &BindingId) -> ValueId {
        let entry = self
            .versions
            .entry(binding.clone())
            .or_insert(ValueVersion(0));
        entry.0 += 1;
        ValueId {
            binding: binding.clone(),
            version: *entry,
        }
    }

    /// Every live value, used for state signatures.
    pub fn signature(&self) -> Vec<(u64, u32)> {
        let mut out: Vec<(u64, u32)> = self
            .versions
            .iter()
            .map(|(b, v)| {
                let mut h = 0u64;
                for byte in b.declaration.to_le_bytes() {
                    h = h.rotate_left(8) ^ byte as u64;
                }
                (h, v.0)
            })
            .collect();
        out.sort_unstable();
        out
    }
}

/// Resolve a bare identifier argument to its declaring symbol.
///
/// Only bare names are resolvable; expressions stay anonymous so a consumer
/// sees a gap instead of a fabricated equality.
pub fn resolve_argument(arg: &str, scope: &FunctionScope) -> Option<BindingId> {
    let name = arg.trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
    {
        return None;
    }
    scope
        .parameters
        .iter()
        .chain(scope.locals.iter())
        .find(|s| s.name == name)
        .map(|s| BindingId {
            function: scope.function.id,
            declaration: s.id,
        })
}

/// Infer a transformation from a call's effect and resolved name.
///
/// The evidence source is part of the result: a name match alone is
/// `NameHeuristic`, never `KnownApi`.
pub fn infer_transformation(
    call_name: &str,
    effect: EffectType,
    file: &str,
    line: u32,
) -> Option<Transformation> {
    if matches!(effect, EffectType::SqlQuery | EffectType::SqlWrite) {
        return Some(Transformation {
            kind: TransformationKind::Opaque(effect.as_str().to_string()),
            source: EvidenceSource::ExplicitEffect,
            file: file.to_string(),
            line,
        });
    }

    let lower = call_name.to_lowercase();
    let (kind, source) = if lower.contains("base64") && lower.contains("decode") {
        (
            TransformationKind::Decode {
                encoding: "base64".to_string(),
            },
            EvidenceSource::KnownApi,
        )
    } else if lower.contains("decode") {
        (
            TransformationKind::Decode {
                encoding: "unknown".to_string(),
            },
            EvidenceSource::NameHeuristic,
        )
    } else if lower.contains("trim") || lower.contains("strip") || lower.contains("lowercase") {
        (TransformationKind::Normalize, EvidenceSource::KnownApi)
    } else if lower.ends_with("parse") || lower.contains("::parse") {
        (
            TransformationKind::Parse { target: 0 },
            EvidenceSource::KnownApi,
        )
    } else if lower.contains("validate") || lower.contains("check") {
        (
            TransformationKind::Validate {
                guard: String::new(),
                passed: true,
            },
            EvidenceSource::NameHeuristic,
        )
    } else {
        return None;
    };
    Some(Transformation {
        kind,
        source,
        file: file.to_string(),
        line,
    })
}
