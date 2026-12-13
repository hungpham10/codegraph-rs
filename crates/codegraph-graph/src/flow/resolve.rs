//! Handler resolution through the type hierarchy.

use super::types::{FlowData, HandlerMatch, HandlerResolution, RegionId, ResolutionReason};
use codegraph_core::{Symbol, SymbolId};
use std::collections::{HashMap, HashSet};

/// Supertype graph derived from `Symbol.impl_trait`.
#[derive(Debug, Clone, Default)]
pub struct TypeHierarchy {
    supers: HashMap<String, Vec<String>>,
    /// Types that appear anywhere in the index (as class or as a super name).
    known: HashSet<String>,
}

impl TypeHierarchy {
    pub fn build(symbols: &HashMap<SymbolId, Symbol>) -> Self {
        let mut supers: HashMap<String, Vec<String>> = HashMap::new();
        let mut known: HashSet<String> = HashSet::new();

        for sym in symbols.values() {
            let name = sym.name.to_lowercase();
            if matches!(
                sym.kind,
                codegraph_core::SymbolKind::Class
                    | codegraph_core::SymbolKind::Interface
                    | codegraph_core::SymbolKind::Enum
            ) {
                known.insert(name.clone());
            }
            // Java superclass first, then interfaces; Rust `impl Trait for T`.
            if let Some(impl_trait) = &sym.impl_trait {
                let entries: Vec<String> = impl_trait
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase)
                    .collect();
                if entries.is_empty() {
                    continue;
                }
                for entry in &entries {
                    known.insert(entry.clone());
                }
                supers.entry(name).or_default().extend(entries);
            }
        }

        TypeHierarchy { supers, known }
    }

    /// Exact or transitive subtype check, bounded by a visited set.
    pub fn is_subtype(&self, actual: &str, expected: &str) -> bool {
        if actual.eq_ignore_ascii_case(expected) {
            return true;
        }
        let expected = expected.to_lowercase();
        let mut frontier = vec![actual.to_lowercase()];
        let mut seen: HashSet<String> = frontier.iter().cloned().collect();
        while let Some(current) = frontier.pop() {
            let Some(parents) = self.supers.get(&current) else {
                continue;
            };
            for parent in parents {
                if *parent == expected {
                    return true;
                }
                if seen.insert(parent.clone()) {
                    frontier.push(parent.clone());
                }
            }
        }
        false
    }

    /// Whether the hierarchy says anything at all about this type.
    pub fn is_known(&self, ty: &str) -> bool {
        self.known.contains(&ty.to_lowercase())
    }

    /// Whether `ty` has recorded supertypes (needed to claim NoMatch).
    fn has_supers(&self, ty: &str) -> bool {
        self.supers.contains_key(&ty.to_lowercase())
    }
}

/// Resolves which catch clause, if any, handles a thrown type.
pub struct HandlerResolver {
    hierarchy: TypeHierarchy,
}

impl HandlerResolver {
    pub fn new(hierarchy: TypeHierarchy) -> Self {
        HandlerResolver { hierarchy }
    }

    /// Resolve a handler by walking the open regions innermost first.
    ///
    /// `thrown` is `None` when the extractor could not name the type.
    pub fn resolve(
        &self,
        thrown: Option<&str>,
        open_regions: &[RegionId],
        data: &FlowData,
    ) -> HandlerResolution {
        // An untyped throw still matches a typed clause? No, but a catch-all
        // (bare `catch` / label without a type, common for macro-generated
        // handlers like PG_CATCH) matches every type, so scan for it first.
        let Some(thrown) = thrown else {
            for &region_id in open_regions.iter().rev() {
                let Some(region) = data.region(region_id) else {
                    continue;
                };
                for (clause_index, catch) in region.catches.iter().enumerate() {
                    if catch.types.is_empty() {
                        return HandlerResolution::Matched(HandlerMatch {
                            region: region_id,
                            handler_pos: catch.start,
                            clause_index,
                            caught: "*".to_string(),
                        });
                    }
                }
            }
            return HandlerResolution::Indeterminate {
                reason: ResolutionReason::UnknownThrownType,
            };
        };

        for &region_id in open_regions.iter().rev() {
            let Some(region) = data.region(region_id) else {
                continue;
            };
            for (clause_index, catch) in region.catches.iter().enumerate() {
                if catch.types.is_empty() {
                    return HandlerResolution::Matched(HandlerMatch {
                        region: region_id,
                        handler_pos: catch.start,
                        clause_index,
                        caught: "*".to_string(),
                    });
                }
                for caught in &catch.types {
                    if self.hierarchy.is_subtype(thrown, caught) {
                        return HandlerResolution::Matched(HandlerMatch {
                            region: region_id,
                            handler_pos: catch.start,
                            clause_index,
                            caught: caught.clone(),
                        });
                    }
                }
            }
        }

        // No clause matched. Without supertype metadata we cannot claim NoMatch.
        let comparable = self.hierarchy.is_known(thrown) && self.hierarchy.has_supers(thrown);
        if comparable {
            HandlerResolution::NoMatch
        } else {
            HandlerResolution::Indeterminate {
                reason: ResolutionReason::IncompleteHierarchy,
            }
        }
    }
}
