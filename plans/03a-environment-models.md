# Phase 3A — LLM-Inferred Environment Models (Explicitly Untrusted)

## 1. Goal and Deliverable

Allow the calling LLM (or user) to provide abstract environment models for external/unresolved calls as **visible, provenance-bearing assumptions**. These models never silently turn an `unknown` graph fact into an unconditional `proved` result.

**Deliverable**: Extended proof input/output that accepts and reports `EnvironmentModel` assumptions with explicit provenance (`GraphFact`, `UserContract`, `LlmInferredModel`). Any claim whose truth depends on an `LlmInferredModel` is reported with that assumption and cannot return a bare `proved`.

## 2. Prerequisites

- Phase 3 gate passed (`codegraph_proof` tool works).
- `Assumption` / `AssumptionSource` already defined in `crates/codegraph-proof/src/lib.rs`.

## 3. Current State in the Repository

| Type | Location | Notes |
|------|----------|-------|
| `AssumptionSource` | `crates/codegraph-proof/src/lib.rs` | `GraphFact`, `UserContract`, `LlmInferredModel`, `StructuralApproximation`, `MissingSemantics` |
| `Assumption` | `crates/codegraph-proof/src/lib.rs` | `source`, `description`, `affects_proof` |
| `ProofInput` | `crates/codegraph-proof/src/lib.rs` | Has `prior_evidence`; can add `environment_models` |
| `ProofOutput` | `crates/codegraph-proof/src/lib.rs` | Has `assumptions: Vec<Assumption>` |

## 4. Work Breakdown

### 4.1 Define `EnvironmentModel`

```rust
// crates/codegraph-proof/src/lib.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentModel {
    pub callee: String,
    pub returns: Option<Predicate>,      // e.g., "result > 0"
    pub may_throw: bool,
    pub effects: Vec<EffectKind>,        // sql_query, http_call, etc.
    pub allowed_order: Vec<String>,      // e.g., "must be called after init"
    pub source: AssumptionSource,        // GraphFact | UserContract | LlmInferredModel
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Predicate {
    Bool(String),        // e.g., "result > 0"
    Eq { lhs: String, rhs: String },
    // ... extendable
}
```

### 4.2 Extend Proof Input/Output

```rust
// ProofInput
pub environment_models: Vec<EnvironmentModel>,

// ProofOutput.assumptions already exists; ensure it includes:
// - source: LlmInferredModel
// - description: the model summary
// - affects_proof: true
```

### 4.3 Kernel Rule

In `kernel/claims.rs`, when evaluating a path that depends on an unresolved call:

```rust
fn resolve_call_with_model(ir: &ProofIR, node: NodeId, env_models: &[EnvironmentModel]) -> CallResolution {
    if let Some(model) = env_models.iter().find(|m| m.callee == ir.call_sites[...].callee_name) {
        // Apply model: constrain return value, effects, throw behavior
        // Record assumption
        assumptions.push(Assumption {
            source: model.source.clone(),
            description: format!("Environment model for {}: {}", callee, model.summary()),
            affects_proof: true,
        });
        return CallResolution::Assumed(model);
    }
    // No model → UnresolvedCall with reason
}
```

**Critical rule**: If `source == LlmInferredModel` and the claim would otherwise be `Proved`, downgrade to `Proved` with the assumption listed, or `Unknown` with the assumption as a reason. Never emit a bare `Proved` that depends on an inferred model.

### 4.4 MCP Tool Schema Extension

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

The `source` is set by the tool (always `LlmInferredModel` for LLM-provided models).

## 5. Data Structures and API Changes

| File | Change |
|------|--------|
| `crates/codegraph-proof/src/lib.rs` | Add `EnvironmentModel`, `Predicate`; extend `ProofInput` |
| `crates/codegraph-proof/src/kernel/claims.rs` | Use models during call resolution; record assumptions |
| `crates/codegraph-mcp/src/tools.rs` | Add `environment_models` to tool schema |

## 6. Algorithm Detail

When the explorer reaches a call node with `to_id == None` or `to_id == 0`:
1. Look up a user-provided `EnvironmentModel` for that callee.
2. If found:
   - Constrain the path's return value / throw / effects per the model.
   - Record an `Assumption` with `source = model.source` and `affects_proof = true`.
3. If not found:
   - Record `UnresolvedCall` in `CompletenessReport`.
   - Result becomes `Unknown` with reason `MissingContract`.

At result assembly:
- If any `Assumption` has `source == LlmInferredModel` and `affects_proof == true`:
  - If status would be `Proved`: keep `Proved` but include the assumption in output (caller sees it).
  - If status would be `Refuted`: keep `Refuted` (counterexample is independent of the model).
  - Never suppress the assumption.

## 7. Test Plan

### Unit Tests

- `test_inferred_model_downgrades_proved`: Provide an `LlmInferredModel` that makes a claim hold. Result is `Proved` but assumptions list the model.
- `test_changing_model_changes_result`: Swap the model → status or assumptions change.
- `test_no_model_means_unknown`: Unresolved call without model → `Unknown` with `MissingContract`.
- `test_graph_fact_unaffected`: A `GraphFact` assumption does not downgrade `Proved`.

### Integration

- `cargo test -p codegraph-proof` — new tests pass.
- `cargo test -p codegraph-mcp` — MCP tool accepts `environment_models`.

## 8. Exit Gate

- An inferred model **cannot** produce an unconditional `proved` without the assumption appearing in the output.
- Changing or removing an inferred model changes the result or its assumptions.
- Provenance (`GraphFact` vs `UserContract` vs `LlmInferredModel`) survives serialization.

## 9. Risks

- **Over-reliance on LLM models**: The rule that inferred models never yield bare `proved` is a guardrail; document it prominently.
- **Schema evolution**: `Predicate` starts simple (string); plan for structured predicates in Phase 4.

## 10. Estimated Size

| File | Est. Lines |
|------|------------|
| `lib.rs` | +80 |
| `kernel/claims.rs` | +60 |
| `tools.rs` | +30 |
| Tests | +150 |
| **Total** | **~320** |

---

**Status**: Not started. Depends on Phase 3 gate.