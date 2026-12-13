# Phase 9 — Review-Lifecycle Skills

## 1. Goal and Deliverable

Update the five repository-local skills so that code review and security review accurately describe the `codegraph_proof` step. Each skill is the workflow contract an agent follows, so they must describe the proof step accurately, link to the tool reference, and stay within the current size budget.

**Deliverable**: Updated skill files in `skills/` with proof step integrated, plus a verification check that every tool name mentioned exists in `tools.rs`.

## 2. Prerequisites

- Phase 3 gate passed (`codegraph_proof` tool works).
- `docs/codegraph.md` (agent-facing guide) is the single source of truth for tool descriptions.
- Skills live in `skills/` (five files, 48-80 lines each).

## 3. Current State in the Repository

| Skill File | Lines | Purpose |
|------------|-------|---------|
| `skills/codegraph-code-review/SKILL.md` | ~59 | Review a diff/MR with CodeGraph |
| `skills/codegraph-security-review/SKILL.md` | ~62 | Security-focused review |
| `skills/codegraph-development-workflow/SKILL.md` | ~80 | Day-to-day development loop |
| `skills/codegraph-figma-to-frontend/SKILL.md` | ~69 | Frontend translation |
| `skills/codegraph-reverse-binary/SKILL.md` | ~48 | Binary analysis |

## 4. Work Breakdown

### 4.1 `codegraph-code-review/SKILL.md`

**Add after step 4 (mermaid diagram):**

```markdown
5. **Verify with proof tool** — If the change is supposed to satisfy a graph property
   (e.g., "every path to `auth_check` passes through `validate_token`"),
   formulate the claim and run:

   ```json
   codegraph_proof {
     "claim": {
       "kind": "guarded_reachability",
       "entry_id": 100,
       "target_id": 200,
       "guard_ids": [150]
     }
   }
   ```

   Read the verdict:
   - `proved` — the property holds for all explored paths; cite the evidence.
   - `refuted` — a bypass path exists; the `counterexample.path` shows the exact
     file:line sequence that violates the claim. This is a **blocking finding**.
   - `unknown` — the graph or budget cannot decide; the `completeness.reasons`
     list why (e.g., `StateCap`, `MissingContract`). This is a **review finding**,
     not a pass.

   **Do not** treat `unknown` as `proved`. If the author intended a guarantee,
   the gap must be resolved before merge.
```

**Update the "Review checklist" order:**

```markdown
- Correctness of the diff itself (read the files).
- Hidden dependents (`codegraph_impact`) the author may not have considered.
- Control-flow placement: does the change run on every loop iteration / only in the error branch?
- **Proof check**: does the change satisfy the intended graph property? (`codegraph_proof`)
- Contract-sensitive edits: marker ids and serialized types must not be renumbered.
```

### 4.2 `codegraph-security-review/SKILL.md`

**Add guard-bypass claims as mandatory checks:**

```markdown
### Mandatory Proof Claims for Security Review

For every sensitive operation (SQL execution, HTTP call, file write, crypto, auth decision):

1. **Guarded Reachability**: Every path to the sensitive call passes through the
   authorization guard.

   ```json
   codegraph_proof {
     "claim": {
       "kind": "guarded_reachability",
       "entry_id": <app_entry>,
       "target_id": <sensitive_call>,
       "guard_ids": [<auth_check>]
     }
   }
   ```

2. **No Unauthorized Reach**: No path reaches the sensitive call without passing
   through at least one authorized guard.

   ```json
   codegraph_proof {
     "claim": {
       "kind": "no_unauthorized_reach",
       "entry_id": <app_entry>,
       "sensitive_ids": [<sensitive_call>],
       "authorized_guard_ids": [<auth_check_1>, <auth_check_2>]
     }
   }
   ```

**Interpretation:**

| Verdict | Action |
|---------|--------|
| `proved` | Property holds; cite the evidence in the review. |
| `refuted` | **Blocking finding**. The `counterexample.path` shows the exact bypass. |
| `unknown` | **Review finding**. The `completeness.reasons` list why (e.g., `MissingContract` on an external auth library). The author must either provide a contract or accept the risk. |

**Never** treat `unknown` as a pass for a security property.

### 4.3 `codegraph-development-workflow/SKILL.md`

**Add proof step to the development loop:**

```markdown
### The Loop

1. **Re-index** if the working tree changed since last index:
   `codegraph_index {}`

2. **Inspect** the area you'll change:
   - `codegraph_flow {node}` — control flow, guards, effects
   - `codegraph_explore_flow {entry_id}` — forward paths
   - `codegraph_explore_flow {target_id}` — backward caller chains

3. **Formulate** the claim the change should satisfy:
   - "Every path to X passes through Y"
   - "No path reaches Z without A"

4. **Prove** it:
   `codegraph_proof { "claim": { ... } }`
   - `proved` → you're good to edit
   - `refuted` → your mental model is wrong; re-inspect
   - `unknown` → you're missing a contract or hit a budget; fix or accept

5. **Edit** the code.

6. **Re-prove** to confirm the property still holds.

7. **Commit** with the claim and verdict in the commit message.

> **Note**: The proof tool never mutates the index. It only reads. Re-index after your edits if you need fresh results.
```

### 4.4 `codegraph-figma-to-frontend/SKILL.md` and `codegraph-reverse-binary/SKILL.md`

**Add one line each in the "Scope" or "Limitations" section:**

```markdown
> **Proof claims**: The `codegraph_proof` tool checks structural graph properties
> (reachability, guards, call order) over the *indexed source code*. It does not
> verify UI rendering, binary semantics, or runtime arithmetic. Claims about
> frontend behavior or binary execution are outside its scope.
```

### 4.5 Verification Check

Add a script or test that asserts every tool name mentioned in `skills/**` exists in `crates/codegraph-mcp/src/tools.rs`:

```bash
# In CI or as a test
for skill in skills/*/SKILL.md; do
  grep -oE 'codegraph_[a-z_]+' "$skill" | sort -u | while read tool; do
    if ! grep -q "\"$tool\"" crates/codegraph-mcp/src/tools.rs; then
      echo "ERROR: $skill mentions unknown tool $tool"
      exit 1
    fi
  done
done
```

## 5. Data Structures and API Changes

| File | Change |
|------|--------|
| `skills/codegraph-code-review/SKILL.md` | Add step 5, update checklist |
| `skills/codegraph-security-review/SKILL.md` | Add mandatory proof claims section |
| `skills/codegraph-development-workflow/SKILL.md` | Add proof step to loop |
| `skills/codegraph-figma-to-frontend/SKILL.md` | Add proof scope line |
| `skills/codegraph-reverse-binary/SKILL.md` | Add proof scope line |
| `crates/codegraph-mcp/src/tools.rs` | Verify tool names mentioned in skills exist |

## 6. Test Plan

- **Lint test**: Run the verification script above; all tool names in skills must exist in `tools.rs`.
- **Content review**: Human reads each skill and confirms the proof step is described accurately (proved/refuted/unknown semantics, counterexample reading, unknown as finding not pass).
- **Size check**: Each skill stays within its current 48-80 line budget.

## 7. Exit Gate

A reviewer following **only** `skills/codegraph-code-review/SKILL.md` can run the full lifecycle — diff, impact, flow, claim, proof — without reading the crate source.

## 8. Risks

- **Skill drift**: The verification script prevents tool-name rot but not semantic drift. Schedule a periodic human review.
- **Overloading the review**: Proof is a new step; ensure it's clear it's *after* the diff/impact/flow steps, not a replacement.

## 9. Estimated Size

| File | Est. Lines Changed |
|------|-------------------|
| `codegraph-code-review` | +25 |
| `codegraph-security-review` | +30 |
| `codegraph-development-workflow` | +20 |
| `codegraph-figma-to-frontend` | +5 |
| `codegraph-reverse-binary` | +5 |
| Verification script/test | ~50 |
| **Total** | **~135** |

---

**Status**: Not started. Depends on Phase 3 gate.