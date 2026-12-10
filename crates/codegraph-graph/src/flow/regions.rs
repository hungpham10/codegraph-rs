//! Build try/catch/finally regions out of a chain, once per function.

use super::markers::{matching_branch_end, matching_finally_end, matching_try_end};
use super::types::{CatchRegion, FinallyRegion, FlowData, RegionId, TryRegion};
use codegraph_core::{MARKER_CATCH_START, MARKER_FINALLY_START, MARKER_TRY_START};
use std::collections::HashMap;

/// Parse a `catch` label into its caught types, preserving written order.
///
/// Python writes `except ValueError`, Java `catch IOException|SQLException`,
/// and a bare `catch` matches everything.
pub fn parse_catch_types(label: &str) -> Vec<String> {
    let body = label
        .strip_prefix("catch")
        .or_else(|| label.strip_prefix("except"))
        .unwrap_or(label)
        .trim();
    body.split(['|', ','])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

/// Build every try/catch/finally region of a chain.
pub fn build_regions(chain: &[u64], labels: &HashMap<usize, String>) -> Vec<TryRegion> {
    let mut regions: Vec<TryRegion> = Vec::new();
    let mut pos = 0;

    // Scan every position: a nested `try` opens its own region and must be
    // registered too, so the walk cannot skip past it.
    while pos < chain.len() {
        if chain[pos] != MARKER_TRY_START {
            pos += 1;
            continue;
        }
        let Some(try_end) = matching_try_end(chain, pos) else {
            pos += 1;
            continue;
        };

        // Handlers: consecutive CATCH_START blocks right after TRY_END.
        let mut catches = Vec::new();
        let mut cursor = try_end + 1;
        while cursor < chain.len() && chain[cursor] == MARKER_CATCH_START {
            let Some(end) = matching_branch_end(chain, cursor) else {
                break;
            };
            let types = labels
                .get(&cursor)
                .map(|l| parse_catch_types(l))
                .unwrap_or_default();
            catches.push(CatchRegion {
                start: cursor,
                end,
                types,
            });
            cursor = end + 1;
        }

        // Finally follows the handlers.
        let finally = if cursor < chain.len() && chain[cursor] == MARKER_FINALLY_START {
            matching_finally_end(chain, cursor).map(|end| FinallyRegion { start: cursor, end })
        } else {
            None
        };

        let span_end = match &finally {
            Some(f) => f.end + 1,
            None => catches.last().map(|c| c.end + 1).unwrap_or(try_end + 1),
        };

        regions.push(TryRegion {
            id: regions.len() as RegionId,
            body: (pos, try_end),
            catches,
            finally,
            span_end,
            parent: enclosing_region(&regions, pos),
        });

        pos += 1;
    }

    regions
}

/// Innermost region whose span contains `pos`.
fn enclosing_region(regions: &[TryRegion], pos: usize) -> Option<RegionId> {
    regions
        .iter()
        .filter(|r| r.body.0 < pos && pos < r.span_end)
        .max_by_key(|r| r.body.0)
        .map(|r| r.id)
}

/// Map every chain position of a try statement to its region.
///
/// Regions are discovered in scan order, so a nested region is always inserted
/// after the region that contains it; plain overwrite therefore leaves the
/// innermost region for each position.
pub fn region_index(regions: &[TryRegion]) -> HashMap<usize, RegionId> {
    let mut map: HashMap<usize, RegionId> = HashMap::new();
    for region in regions {
        for pos in region.body.0..region.span_end {
            map.insert(pos, region.id);
        }
    }
    map
}

/// Assemble `FlowData` from a parsed function flow.
pub fn build_flow_data(flow: &codegraph_core::FlowResult) -> FlowData {
    use super::types::CallMeta;
    use std::sync::Arc;

    let chain: Arc<[u64]> = flow.chain.clone().into();
    let labels: HashMap<usize, String> = flow
        .branch_labels
        .iter()
        .map(|b| (b.position, b.label.clone()))
        .collect();
    let calls = flow
        .calls
        .iter()
        .map(|c| {
            (
                c.position,
                CallMeta {
                    name: c.to_name.clone(),
                    line: c.line,
                    condition: c.condition.clone(),
                    into_var: c.into_var.clone(),
                    effect: c.effect,
                    args: c.args.clone(),
                    candidates: c.candidate_ids.clone(),
                    resolved_via: c.resolved_via,
                },
            )
        })
        .collect();
    let regions = build_regions(&flow.chain, &labels);
    let region_of = region_index(&regions);

    FlowData {
        chain,
        calls,
        labels,
        regions,
        region_of,
    }
}
