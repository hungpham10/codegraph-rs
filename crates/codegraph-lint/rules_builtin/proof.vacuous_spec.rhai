// proof.vacuous_spec — a contract must not be vacuous.
//
// Enabled via `[[rhai.rule]] use = "proof.vacuous_spec" params = { ... }`.
// Only active when `[proof] theory_files` lists at least one file.
// Checks only syntactic vacuity: empty contract, only `true` clauses.
// Semantic vacuity (`x == x`, `requires false`, unsatisfiable pre) needs Z3
// via `codegraph lint contracts --require-solver`.
//
// Params:
//   skip_no_params        — skip functions/methods with no non-self parameter
//                           (engine cannot express a meaningful contract
//                           without `result`/state; default true)
//   require_invariant_for_loops — loop functions need an invariant
//                                 (default true)
//   skip_names            — explicit function/method names where no meaningful
//                           clause is expressible yet (documented exceptions)
const ADVICE = "Every contract must be meaningful: not empty and not only `true`.";

fn describe(params) {
    "Proof contracts must not be vacuous (empty or `true`-only)."
}

fn check(sym) {
    if !sym.contains("has_spec") || !sym.has_spec {
        return false; // coverage rule handles missing contracts
    }
    if sym.spec_coverage_only ?? false {
        return false; // explicit coverage-only marker
    }
    let skip_names = params.skip_names ?? [];
    if skip_names.contains(sym.name) {
        return false;
    }
    let skip_no_params = params.skip_no_params ?? true;
    if skip_no_params && (sym.param_count ?? 0) == 0 {
        return false;
    }
    let require_invariant_for_loops = params.require_invariant_for_loops ?? true;

    if (sym.spec_clauses ?? 0) == 0 {
        return "contract is empty (no clause)";
    }
    if sym.spec_all_true {
        return "contract is only `true`";
    }
    if sym.spec_tautology {
        return "contract clause is a tautology";
    }
    if sym.spec_contradictory {
        return "precondition is contradictory";
    }
    if require_invariant_for_loops && sym.has_loop && (sym.spec_invariants ?? 0) == 0 {
        return "loop function has no invariant";
    }
    false
}
