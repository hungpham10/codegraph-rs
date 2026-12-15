# Proof System Design on CodeGraph Sandbox

> **Status**: Design proposal (original). Implemented phases are tracked in `plans/README.md`.
> **Based on**: Exploration of `codegraph-sboxes` (JIT symbolic execution sandbox) and `codegraph-core` chain IR.
>
> **Implementation status (2026-12)**: Phases 0, 1, 2, 3 and 3A of the `plans/` series are done — `crates/codegraph-proof` (graph kernel, `check_with_flow`, environment models), flow completeness metadata, and the `codegraph_proof` MCP tool. Phases 4–5 are **amended and ready to implement** (see the Amendments sections in `plans/04-spec-ir-symbolic.md` §11 and `plans/05-branches-loops-contracts.md` §11, referenced from `plans/README.md` which records their absence in this tree): `codegraph_core::Marker` is the single source of truth for control markers, spec-supplied branch/loop predicates and updates make obligations sound, and spec verdicts stay `Unknown` until the Phase 6 Z3 layer. The week-based outline in §8 below is the original proposal timeline, not the current plan. Phase 7a (structural replay) is shipped; Phase 7b (sandbox replay) is parked — design in `plans/08-advanced-semantics.md` §8.7. Phase 8 is design only.

---

## 1. What We Have: The Sandbox as a Bytecode Interpreter

### 1.1 Chain IR — The "Bytecode" Language

The core of the sandbox is a **linear chain of u64 tokens** stored in `FlowResult.chain`:

```rust
// codegraph-core/src/semgraph.rs
pub struct FlowResult {
    pub symbol: Symbol,
    pub chain: Vec<u64>,           // ← THE BYTECODE
    pub chain_desc: Vec<String>,   // human-readable labels per position
    pub calls: Vec<FlowCall>,
    pub branch_labels: Vec<BranchLabel>,
}
```

**Token space**:
- `1..=99` — **Markers** (control flow): `LOOP`, `IF_TRUE`, `IF_FALSE`, `BRANCH_END`, `RETURN`, `LOOP_BACK`, `SWITCH_CASE`, `SWITCH_END`, `BREAK`, `CONTINUE`, `THROW`, `REC_CALL`, etc.
- `100..` — **Symbol IDs** (function calls): resolved callee or `0` = unresolved/external

**Example chain** (from `control_flow.rs`):
```
[COMPUTE, HELPER, IF_TRUE, 0, BRANCH_END, LOOP, 0, LOOP_BACK, 0]
  0        1       2       3    4          5     6   7       8
  self    call   if     mock  merge      loop  mock back   mock
```

This is a **structured control-flow graph in linear form** — exactly what a verification condition generator needs.

### 1.2 Sandbox Execution Model

| Component | Role |
|-----------|------|
| **Cranelift JIT** | Lowers chain → native `extern "C" fn(ctx, nargs, args, ret) -> i64` |
| **ABI** | All values are `i64`; `args` = shared arena (slot `i` = arg `i`); `ret` = return slot |
| **mock_dispatch** | External calls → Rhai scripts (abstract interpretation) |
| **eval_condition** | Branch/loop/switch decisions → deterministic `BranchPolicy` |
| **Trace** | Observed behavior: ordered mock calls + condition decisions |

**Key insight**: The sandbox **executes the flow structure** without modeling arithmetic. It answers *"what calls happen and in what order?"* — perfect for **counterexample replay**.

### 1.3 Mock Contract (Rhai)

```rhai
// sandbox/mocks/order.rhai
fn get_stock(args) { 100 }
fn insert_order(args) { args[0] * 2 }
fn send_email(args) { 0 }
```

- Loaded from `mock_dirs` (`.codegraph/config.toml`)
- Inline mocks via MCP tool args override file mocks
- **Link-time fail-fast**: every mock-dispatched callee must have a mock configured

---

## 2. What's Missing for a Proof System

| Layer | Current | Needed for Proofs |
|-------|---------|-------------------|
| **Specification** | None | Pre/post conditions, loop invariants, memory contracts |
| **VC Generator** | None | Symbolic execution over chain → SMT formulas |
| **SMT Backend** | None | Z3 / CVC5 / Bitwuzla integration |
| **Counterexample Replay** | Concrete run only | Feed SMT model → concrete args → sandbox run → validate trace |
| **Induction** | Loop cap only | Loop invariant preservation + termination (decreases) |
| **Memory Model** | Abstract `i64` slots | Bit-precise heap, pointers, arrays, structs |

---

## 3. Architecture: Proof System on Top of Sandbox

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                         PROOF SYSTEM LAYERS                                 │
├─────────────────────────────────────────────────────────────────────────────┤
│                                                                             │
│  ┌─────────────────┐    ┌─────────────────┐    ┌─────────────────┐         │
│  │  SPEC LAYER     │    │  VCG ENGINE     │    │  SMT BACKEND    │         │
│  │                 │    │                 │    │                 │         │
│  │ • FuncSpec      │───►│ • Path-sensitive│───►│ • Z3/CVC5       │         │
│  │ • LoopInvariant │    │   symbolic exec │    │ • Bit-vectors   │         │
│  │ • MemoryContract│    │ • Phi at merges │    │ • Quantifiers   │         │
│  │ • Decreases     │    │ • Induction     │    │ • Incremental   │         │
│  └─────────────────┘    └────────┬────────┘    └────────┬────────┘         │
│                                  │                      │                  │
│                                  ▼                      ▼                  │
│  ┌─────────────────────────────────────────────────────────────────────┐   │
│  │                    SANDBOX (codegraph-sboxes)                       │   │
│  │  • Chain IR  ──lower──►  Native code (Cranelift)                    │   │
│  │  • Mock Dispatch  ──►  Abstract interpretations (Rhai)              │   │
│  │  • Trace  ──►  Counterexample witness / Proof witness               │   │
│  │  • Replay  ◄──  SMT model → concrete args → run → validate trace    │   │
│  └─────────────────────────────────────────────────────────────────────┘   │
│                                                                             │
└─────────────────────────────────────────────────────────────────────────────┘
```

---

## 4. Specification Language (IR for Properties)

```rust
// New crate: codegraph-proof/src/spec.rs

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FuncSpec {
    pub function_id: u64,
    pub function_name: String,
    pub params: Vec<ParamSpec>,
    pub returns: Option<ReturnSpec>,
    pub preconditions: Vec<Expr>,
    pub postconditions: Vec<Expr>,
    pub loop_invariants: HashMap<u64, LoopInvariant>,  // cond_idx → invariant
    pub modifies: Vec<String>,  // memory locations modified
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopInvariant {
    pub condition: Expr,           // holds at loop header
    pub decreases: Option<Expr>,   // for termination proof
    pub modified: Vec<String>,     // vars modified in loop
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Expr {
    // Constants
    ConstInt(i128),
    ConstBool(bool),
    // Variables
    Var(String),           // parameter/local
    Old(String),           // pre-state value
    Result,                // return value
    // Arithmetic / Bitwise / Comparison / Logic
    Add(Box<Expr>, Box<Expr>),  Eq(Box<Expr>, Box<Expr>),
    BoolAnd(Vec<Expr>),         Implies(Box<Expr>, Box<Expr>),
    Forall(Vec<String>, Box<Expr>),  Exists(Vec<String>, Box<Expr>),
    // Memory
    Load(Box<Expr>, Box<Expr>),  Store(Box<Expr>, Box<Expr>, Box<Expr>),
    // Contracts
    Call(String, Vec<Expr>),
}
```

---

## 5. Verification Condition Generator (VCG)

```rust
// codegraph-proof/src/vcg.rs

pub struct VCG {
    spec: FuncSpec,
    chain: Chain,           // your existing FlowResult.chain
    var_counter: u64,
}

impl VCG {
    pub fn generate_vcs(&mut self) -> Vec<VerificationCondition> {
        let mut vcs = Vec::new();
        let mut state = self.init_state();  // params → symbolic vars

        // Assume preconditions
        for pre in &self.spec.preconditions {
            state.path_cond = And(vec![state.path_cond, pre.clone()]);
        }

        // Symbolic execution along chain
        self.execute_chain(&mut state, &mut vcs, 0);

        vcs
    }

    fn execute_chain(&mut self, state: &mut SymbolicState, vcs: &mut Vec<VC>, pos: usize) {
        // Walk chain items:
        // - IF_TRUE:   assume cond,  recurse then-branch
        // - IF_FALSE:  assume ¬cond, recurse else-branch
        // - BRANCH_END: merge phis
        // - LOOP:      check invariant on entry; assume for body
        // - LOOP_BACK: check invariant preserved; check decreases
        // - RETURN:    check postconditions under path_cond
        // - CALL:      assume callee.pre; assert callee.post → update state
    }
}

#[derive(Debug, Clone)]
pub enum VerificationCondition {
    PreCondition { path_cond: Expr, precondition: Expr },
    PostCondition { path_cond: Expr, postcondition: Expr },
    LoopInvariantEntry { path_cond: Expr, invariant: Expr },
    LoopInvariantPreserved { path_cond: Expr, invariant_prime: Expr },
    LoopTermination { path_cond: Expr, decreases: Expr, decreases_prime: Expr },
    Assertion { path_cond: Expr, assertion: Expr },
    MemorySafety { path_cond: Expr, address: Expr, size: Expr },
}
```

**Why this works**: Your `Lower::build()` in `codegen.rs` already implements structured CFG lowering with proper `brif`/merge blocks. The VCG just walks the **same chain structure symbolically** instead of generating machine code.

---

## 6. SMT Backend

```rust
// codegraph-proof/src/smt.rs
use z3::{Config, Context, Solver, SatResult, ast::*};

pub struct SMTBackend {
    ctx: Context,
    solver: Solver,
    var_cache: HashMap<String, Dynamic>,
}

impl SMTBackend {
    pub fn prove(&mut self, vc: &VerificationCondition) -> ProofResult {
        match vc {
            VerificationCondition::PostCondition { path_cond, post } => {
                // Prove: path_cond ⇒ post
                // Check UNSAT(path_cond ∧ ¬post)
                let p = self.expr_to_z3(path_cond);
                let q = self.expr_to_z3(post);
                self.check_unsat(&p.and(&[&q.not()]))
            }
            VerificationCondition::LoopInvariantEntry { path_cond, inv } => {
                self.prove_implies(path_cond, inv)
            }
            VerificationCondition::LoopInvariantPreserved { path_cond, inv_p } => {
                self.prove_implies(path_cond, inv_p)
            }
            VerificationCondition::LoopTermination { path_cond, dec, dec_p } => {
                // path_cond ⇒ (dec_p < dec ∧ dec ≥ 0)
                let dec = self.expr_to_z3(dec);
                let dec_p = self.expr_to_z3(dec_p);
                self.prove_implies(path_cond, &Expr::from_z3(
                    dec_p.lt(&dec).and(&[&dec.ge(&self.int_const(0))])
                ))
            }
        }
    }
}
```

---

## 7. Counterexample Replay (The Killer Feature)

```rust
// codegraph-proof/src/replay.rs

pub struct CounterexampleReplayer {
    module: SandboxModule,  // your existing JIT module
}

impl CounterexampleReplayer {
    pub fn replay(&mut self, model: &z3::Model, spec: &FuncSpec) -> ReplayResult {
        // 1. Extract concrete args from Z3 model
        let concrete_args: Vec<i64> = spec.params.iter().map(|p| {
            model.eval(&self.ctx.named_const(&format!("param_{}", p.name), &Sort::int(&self.ctx)), true)
                .unwrap().as_i64().unwrap()
        }).collect();

        // 2. Run in sandbox (your existing SandboxModule::run)
        let (result, trace) = self.module.run(&concrete_args);

        // 3. Verify trace matches counterexample path
        let path_match = self.verify_path(&trace, model);

        ReplayResult { concrete_args, result, trace, path_match }
    }
}
```

This **closes the loop**: SMT finds a counterexample → replay in JIT sandbox with concrete values → user sees *exact* execution trace that violates the spec.

---

### 7.1 Sandbox replay modes — design only, not scheduled (2026-12-15)

Phase 7b (sandbox-backed counterexample replay) is parked. The mode design lives in `plans/08-advanced-semantics.md` §8.7. The shipped status is unchanged: `GraphReplayer` returns `structural_only`, `not_attempted`, or `mismatch`; `ReplayStatus::Validated` is declared but never constructed; `crates/codegraph-proof` has no `codegraph-sboxes` dependency. See `plans/README.md` for the catalog of all parked designs.

---

## 8. Implementation Plan

### Phase 1: Foundation (Week 1-2)
- [ ] Create `crates/codegraph-proof` crate
- [ ] Define `FuncSpec`, `Expr`, `LoopInvariant` types in `spec.rs`
- [ ] Add `z3` dependency (feature-gated)
- [ ] Implement `expr_to_z3` for core expression forms

### Phase 2: VCG Core (Week 2-3)
- [ ] Implement `VCG::generate_vcs` walking `FlowResult.chain`
- [ ] Handle: `IF_TRUE`/`IF_FALSE`/`BRANCH_END` (phi merge)
- [ ] Handle: `LOOP`/`LOOP_BACK` (invariant entry/preservation)
- [ ] Handle: `RETURN` (postcondition check)
- [ ] Handle: `CALL` (contract assumption)
- [ ] Handle: `SWITCH_CASE`/`SWITCH_CLOSE` (`SWITCH_END` ends one case; `SWITCH_CLOSE` joins)

### Phase 3: SMT Integration (Week 3-4)
- [ ] Implement `SMTBackend::prove` for each VC kind
- [ ] Incremental solving (push/pop per VC)
- [ ] Counterexample extraction (Z3 model → concrete values)
- [ ] Timeout/resource limits per VC

### Phase 4: Replay & UX (Week 4-5)
- [ ] `CounterexampleReplayer` using `SandboxModule::run`
- [ ] Trace validation (does concrete run follow predicted path?)
- [ ] MCP tool: `codegraph_graphcode_prove` (entry + spec → proof result)
- [ ] Human-readable proof report (proved / counterexample with trace)

### Phase 5: Advanced (Later)
- [ ] Memory model (heap, pointers, arrays) in `Expr`
- [ ] Quantifier support (`Forall`/`Exists` → Z3)
- [ ] Induction tactics for recursive functions
- [ ] Effect-aware specs (using `[[effect_rules]]` from config)
- [ ] Incremental proving (cache VCs across edits)
- [ ] `codegraph_diff_prove` (prove only changed functions)

---

## 9. Configuration Integration

```toml
# .codegraph/config.toml
[sandbox]
mock_dirs = ["sandbox/mocks"]
loop_cap = 10
branch_policy = "if_true"

[proof]
smt_solver = "z3"           # z3 | cvc5 | bitwuzla
timeout_ms = 30000          # per VC
memory_mb = 4096
incremental = true
replay_mode = "off"   # off | policy | guided | auto — design only
```

---

## 10. MCP Tool Design

```json
// codegraph_graphcode_prove
{
  "node": 1234,                    // entry function symbol id
  "name": "process_order",         // or name substring
  "spec": {                        // FuncSpec JSON
    "preconditions": [...],
    "postconditions": [...],
    "loop_invariants": { "5": { "condition": "...", "decreases": "..." } }
  },
  "args": [0, 0, 0],               // optional concrete args for concolic
  "smt_solver": "z3",
  "timeout_ms": 30000
}
```

**Response**:
```json
{
  "status": "proved" | "failed" | "error",
  "vcs_checked": 12,
  "vcs_proved": 11,
  "counterexample": {
    "vc": "LoopInvariantPreserved",
    "model": { "param_0": 42, "param_1": -1 },
    "replay": {
      "concrete_args": [42, -1],
      "trace": { "sequence": ["call:seed", "if:1", "call:poll", "loop:0", ...] },
      "path_match": true
    }
  }
}
```

---

## 11. Why This Works Now

| Your Component | Proof System Role |
|----------------|-------------------|
| `GraphIndex::flow` → `FlowResult.chain` | **Program IR** (structured CFG) |
| `codegen::compile_group` → Cranelift | **Executor** (JIT runs symbolic/concrete) |
| `mock_dispatch` → Rhai scripts | **Abstract Interpreter** (external calls) |
| `eval_condition` → `BranchPolicy` | **Path Selector** (symbolic branching) |
| `Trace` (mocks + conds) | **Witness** (CE or proof trace) |
| `SandboxModule::run` | **Concrete Replay** (validate CE) |

The **hardest part of a prover** (path-sensitive symbolic execution with proper merge points) is **already implemented** in `Lower::build()` — it emits correct `brif`/merge blocks for `IF_TRUE`/`IF_FALSE`/`LOOP`/`SWITCH`. The VCG just walks the same structure symbolically.

---

## 12. Risks & Mitigations

| Risk | Mitigation |
|------|------------|
| Z3 dependency heavy | Feature-gate `proof`; slim builds exclude it |
| Quantifiers → unknown | Start quantifier-free; add `Forall`/`Exists` later |
| Memory model complexity | Phase 1: pure `i64` values; Phase 2: typed heap |
| Loop invariant inference | Manual specs first; later: invariant synthesis from Rhai mocks |
| Performance on large functions | Per-VC timeout; incremental caching; slice formula per VC |

---

## 13. Next Steps

1. **Create the crate**: `crates/codegraph-proof/Cargo.toml` with deps on `codegraph-core`, `codegraph-sboxes`, `codegraph-graph`, `z3` (feature-gated)
2. **Define spec types** in `spec.rs`
3. **Scaffold VCG** in `vcg.rs` — start with straight-line code (no branches)
4. **Add loop handling** — reuse your `MARKER_LOOP`/`LOOP_BACK` logic
5. **Wire Z3** — `expr_to_z3` for arithmetic/logic
6. **End-to-end test**: port `if_and_capped_loop` test to prove a postcondition

---

*Generated from exploration of `codegraph-sboxes` (JIT sandbox) and `codegraph-core` (chain IR) on 2026-12-12.*
