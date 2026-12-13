# Phase 3A — LLM-Inferred Environment Models (Explicitly Untrusted)

## 1. Goal and Deliverable

Allow the calling LLM (or user) to provide abstract environment models for external/unresolved calls as **visible, provenance-bearing assumptions**. These models never silently turn an `unknown` graph fact into an unconditional `proved` result.

**Deliverable**: Extended proof input/output that accepts and reports `EnvironmentModel` assumptions with explicit provenance (`GraphFact`, `UserContract`, `LlmInferredModel`). Any claim whose truth depends on an `LlmInferredModel` returns `Unknown` with the assumption listed; it cannot return a bare `Proved`. A structural counterexample that is provably independent of the modeled call may remain `Refuted`.

## 2. Prerequisites

- Phase 3 gate passed (`codegraph_proof` tool works).
- Proof IR records call sites and their resolution state (`ProofIR.call_sites`, `ir::is_unresolved`).

## 3. Current State in the Repository (as of Phase 3 implementation)

| Type | Location | Notes |
|------|----------|-------|
| `ProofInput` | `crates/codegraph-proof/src/lib.rs` | `claim`, optional `budget`, optional `file` |
| `ProofOutput` | `crates/codegraph-proof/src/lib.rs` | `status`, `evidence`, `completeness`, `counterexample` |
| `ProofIR.call_sites` | `crates/codegraph-proof/src/ir.rs` | `chain_pos`, `callee_id`, `callee_name`, `line` |
| `FlowCall` | `crates/codegraph-core/src/semgraph.rs` | `to_id`, `to_name`, `resolved_via`, `effect`, `effect_desc` |
| `ir::is_unresolved` | `crates/codegraph-proof/src/ir.rs` | `to_id.is_none() || to_id == Some(0)` |

`Assumption`, `AssumptionSource`, `EnvironmentModel` do not yet exist — they are added in this phase.

## 4. Work Breakdown

### 4.1 Define `AssumptionSource` and `Assumption`

```rust
// crates/codegraph-proof/src/lib.rs
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AssumptionSource {
    GraphFact,          // Observed from the graph (e.g., reachability, call edge exists)
    UserContract,       // Explicitly provided by a human/developer
    LlmInferredModel,   // Inferred by an LLM — explicitly untrusted
    StructuralApproximation, // Derived from structural over/under-approximation
    MissingSemantics,   // Placeholder for semantics not yet implemented (arithmetic, memory, ...)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assumption {
    pub source: AssumptionSource,
    pub description: String,
    pub affects_proof: bool,
}
```

### 4.2 Define `EnvironmentModel` (opaque in Phase 3A)

Phase 3A does **not** interpret model predicates — it records them and reports assumptions. All fields are opaque strings to preserve provenance and enable future phases to parse them.

```rust
// crates/codegraph-proof/src/lib.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentModel {
    pub callee: String,                    // Function name to match
    pub returns: Option<String>,           // Opaque predicate, e.g., "result > 0"
    pub may_throw: bool,
    pub effects: Vec<String>,              // Opaque effect kinds, e.g., "sql_query"
    pub allowed_order: Vec<String>,        // Opaque ordering constraints
    pub source: AssumptionSource,          // Provided by the library caller; MCP forces LlmInferredModel
}
```

No `Predicate` enum is introduced in this phase.

### 4.3 Extend Proof Input/Output (backward-compatible)

```rust
// ProofInput — add with serde(default)
pub environment_models: Vec<EnvironmentModel>,

// ProofOutput — add with serde(default)
pub assumptions: Vec<Assumption>,
pub unused_models: Vec<String>,  // callee names of models that did not match any call
```

### 4.4 Kernel Rule

In `kernel/claims.rs`, at the point where an unresolved call affects a claim's outcome:

```rust
fn apply_environment_models(ir: &ProofIR, claim: &Claim, models: &[EnvironmentModel], assumptions: &mut Vec<Assumption>) -> bool {
    // Returns true if any modeled call is relevant to the claim's outcome
    for site in &ir.call_sites {
        if !ir::is_unresolved_call_site(ir, site) { continue; }
        if let Some(model) = models.iter().find(|m| m.callee == site.callee_name) {
            // Relevant unresolved call with a model → record assumption
            assumptions.push(Assumption {
                source: model.source.clone(),
                description: format!("Environment model for {}", site.callee_name),
                affects_proof: true,
            });
            return true;
        }
    }
    false
}
```

**Status rule**: If `apply_environment_models` returns `true` (a modeled call is on a path that determines the claim's verdict), the final status is `Unknown` and the assumption is included. If the kernel would return `Refuted` and the counterexample path is independent of any modeled call (no modeled call on that path), `Refuted` is preserved. A `Proved` verdict is never returned when a modeled call affects the claim.

### 4.5 MCP Tool Schema Extension

```json
"environment_models": {
  "type": "array",
  "items": {
    "type": "object",
    "properties": {
      "callee": { "type": "string" },
      "returns": { "type": "string" },
      "may_throw": { "type": "boolean" },
      "effects": { "type": "array", "items": { "type": "string" } },
      "allowed_order": { "type": "array", "items": { "type": "string" } }
    },
    "required": ["callee"]
  }
}
```

The `source` field is **not** accepted from MCP input; the dispatch layer sets it to `LlmInferredModel`. The Rust library API may accept an explicit source for trusted programmatic contracts/facts.

Duplicate callee entries in the array are rejected with an error.

## 5. Data Structures and API Changes

| File | Change |
|------|--------|
| `crates/codegraph-proof/src/lib.rs` | Add `AssumptionSource`, `Assumption`, `EnvironmentModel`; extend `ProofInput`, `ProofOutput` |
| `crates/codegraph-proof/src/ir.rs` | Add `is_unresolved_call_site(&CallSite)` helper |
| `crates/codegraph-proof/src/kernel/claims.rs` | Match models to unresolved call sites; record assumptions; apply conservative status rule |
| `crates/codegraph-mcp/src/tools.rs` | Add `environment_models` to tool schema; force `LlmInferredModel` in dispatch |

## 6. Algorithm Detail

When checking a claim:
1. Build the `ProofIR` and evaluate the graph claim as in Phase 1–3.
2. Match each `EnvironmentModel.callee` against unresolved call sites (`to_id == None` or `to_id == 0`).
3. Decide whether a matched model participates in the verdict:
   - `Reachable` is existential: the modeled call counts only when it lies on a witness path that contains the target.
   - Universal claims (`Unreachable`, `GuardedReachability`, `NoUnauthorizedReach`, `CallOrder`) treat a modeled call as participating when it lies on any explored path.
4. Record an `Assumption` with `source = model.source` and `affects_proof = true` for each participating model.
5. At result assembly:
   - Any participating assumption turns `Proved` into `Unknown` and adds `environment_model` to the completeness reasons.
   - `Refuted` survives only when the counterexample path does not contain the modeled call; otherwise it becomes `Unknown`.
   - `Unknown` stays `Unknown`.
6. Models that match no call site, or that match a call site outside the claim's relevant paths, are reported in `ProofOutput.unused_models` and never change the verdict.
7. Unmodeled unresolved calls keep the structural verdict. Models are opt-in declarations; treating every external call as missing-contract would make nearly every real claim `Unknown`.

`AssumptionSource` does not change the rule in Phase 3A: `GraphFact` and `UserContract` models also yield `Unknown`, because the kernel cannot yet reason about their contents. The model fields (`returns`, `may_throw`, `effects`, `allowed_order`) are stored for provenance only and do not affect flow semantics yet. Later phases may let trusted sources discharge a claim.

## 7. Test Plan

### Unit Tests (`cargo test -p codegraph-proof`)

- `inferred_model_downgrades_proved`: an `LlmInferredModel` on a path that would prove a claim → `Unknown` with the assumption listed and `environment_model` in completeness.
- `graph_fact_model_is_still_unknown`: `GraphFact` source yields `Unknown` too in Phase 3A.
- `irrelevant_model_keeps_proved`: modeled call on the arm that does not reach the target → verdict unchanged, model reported in `unused_models`.
- `unmatched_model_is_reported_unused`: model for a callee absent from the call graph → `unused_models`, verdict unchanged.
- `duplicate_models_rejected`: two models with the same `callee` → `Err`.
- `empty_callee_rejected`: blank callee → `Err`.
- `counterexample_independent_of_model_stays_refuted`: canonical if/else chain; a modeled call on the opposite arm does not conceal the witness, so the claim stays `Refuted` (exercised through `ProofChecker`, so `validate_chain` runs).
- `assumption_provenance_survives_serialization`: `llmInferredModel` round-trips.
- `proof_output_decodes_without_new_fields`: outputs serialized before Phase 3A still decode via serde defaults.

### Integration Tests (`cargo test -p codegraph-mcp`)

- `proof_models_are_untrusted_and_downgrade_to_unknown`: a resolved target plus an unresolved external call on the same path; the MCP model downgrades the verdict, caller-declared `source` is overwritten with `llmInferredModel`, and removing the model restores `Proved`.
- `proof_rejects_duplicate_models`: duplicate callees surface as a tool error.
- `proof_schema_documents_environment_models`: `environment_models` is advertised in the tool schema with `callee` required.

## 8. Exit Gate

- An inferred model **cannot** produce `Proved`; result is `Unknown` with assumption in output.
- Changing or removing an inferred model changes the result or its assumptions.
- Provenance (`GraphFact` vs `UserContract` vs `LlmInferredModel`) survives serialization round-trip.
- MCP dispatch never allows caller to set `source`; it is always `LlmInferredModel` for MCP-originated models.
- Default feature build (no `solver-z3`) passes all new tests; no arithmetic claims are made.

## 9. Risks

- **Over-reliance on LLM models**: The rule that inferred models never yield bare `proved` is a guardrail; document it prominently.
- **Schema evolution**: Model fields start as opaque strings; plan for structured predicates in Phase 4.
- **Completeness granularity**: "Relevant to verdict" uses witness paths for `Reachable` and any explored path for universal claims. This is deliberately conservative: a participating model can only widen `Unknown`, never license `Proved`.

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `lib.rs` | +120 |
| `ir.rs` | +15 |
| `kernel/claims.rs` | +100 |
| `tools.rs` | +50 |
| Tests | +200 |
| **Total** | **~485** |

---

**Status**: Done (2026-12-13). Depends on Phase 3 gate. Review findings on relevance, unused-model diagnostics, and the counterexample fixture are addressed.