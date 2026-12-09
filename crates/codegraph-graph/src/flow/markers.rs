//! Marker helpers for walking a function's chain.

use codegraph_core::{
    MARKER_BRANCH_END, MARKER_CATCH_START, MARKER_FINALLY_END, MARKER_FINALLY_START,
    MARKER_IF_FALSE, MARKER_IF_TRUE, MARKER_LOOP, MARKER_LOOP_BACK, MARKER_SWITCH_CASE,
    MARKER_SWITCH_CLOSE, MARKER_SWITCH_START, MARKER_TRY_END, MARKER_TRY_START,
};

/// `BRANCH_END` closing the block opened at `open` (`IF_TRUE` or `CATCH_START`).
pub fn matching_branch_end(chain: &[u64], open: usize) -> Option<usize> {
    let mut bal = 1i32;
    for (i, &e) in chain.iter().enumerate().skip(open + 1) {
        if e == MARKER_IF_TRUE || e == MARKER_CATCH_START {
            bal += 1;
        } else if e == MARKER_BRANCH_END {
            bal -= 1;
            if bal == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `IF_FALSE` of the same nesting level inside `[if_pos, end_pos)`.
pub fn find_if_false(chain: &[u64], if_pos: usize, end_pos: usize) -> Option<usize> {
    let mut bal = 0i32;
    for (i, &e) in chain
        .iter()
        .enumerate()
        .take(end_pos.min(chain.len()))
        .skip(if_pos + 1)
    {
        if e == MARKER_IF_TRUE {
            bal += 1;
        } else if e == MARKER_BRANCH_END {
            bal -= 1;
        } else if e == MARKER_IF_FALSE && bal == 0 {
            return Some(i);
        }
    }
    None
}

/// `LOOP_BACK` matching `LOOP` at `loop_pos`.
pub fn matching_loop_back(chain: &[u64], loop_pos: usize) -> Option<usize> {
    let mut bal = 1i32;
    for (i, &e) in chain.iter().enumerate().skip(loop_pos + 1) {
        if e == MARKER_LOOP {
            bal += 1;
        } else if e == MARKER_LOOP_BACK {
            bal -= 1;
            if bal == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `TRY_END` matching `TRY_START` at `try_start`.
pub fn matching_try_end(chain: &[u64], try_start: usize) -> Option<usize> {
    let mut bal = 1i32;
    for (i, &e) in chain.iter().enumerate().skip(try_start + 1) {
        if e == MARKER_TRY_START {
            bal += 1;
        } else if e == MARKER_TRY_END {
            bal -= 1;
            if bal == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `FINALLY_END` matching `FINALLY_START` at `start`.
pub fn matching_finally_end(chain: &[u64], start: usize) -> Option<usize> {
    let mut bal = 1i32;
    for (i, &e) in chain.iter().enumerate().skip(start + 1) {
        if e == MARKER_FINALLY_START {
            bal += 1;
        } else if e == MARKER_FINALLY_END {
            bal -= 1;
            if bal == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `SWITCH_CASE` positions of one switch and its `SWITCH_CLOSE`.
pub fn switch_layout(chain: &[u64], start: usize) -> (Vec<usize>, Option<usize>) {
    let mut cases = Vec::new();
    let mut depth = 0usize;
    for (i, &e) in chain.iter().enumerate().skip(start + 1) {
        match e {
            MARKER_SWITCH_START => depth += 1,
            MARKER_SWITCH_CLOSE => {
                if depth == 0 {
                    return (cases, Some(i));
                }
                depth -= 1;
            }
            MARKER_SWITCH_CASE if depth == 0 => cases.push(i),
            _ => {}
        }
    }
    (cases, None)
}
