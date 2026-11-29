# ConcIR (`concir-backend`)

Formal concurrency intermediate representation (`SCIR` / `CIR`), `ReqIR` requirement nets, `UniPN`-backed verification, Safe Rust `Anchor` code generation, and stuttering refinement engine. Organized as a 7-crate acyclic Rust workspace exposing the unified `concir-backend` CLI.

## Workspace Topology

```mermaid
flowchart LR
    UNIPN["UniPN (hln, por, temporal, obligations, refinement)"]
    IR["concir-ir (AST, SCIR, ReqIR, Contract, MemoryOrdering)"]
    SEM["concir-sem (SemProgram + Static Checks)"]
    CG["concir-codegen (Safe Anchor and Mechanical Rust)"]
    ENG["concir-engine (HlnNet Compiler + Ample-Set POR)"]
    VER["concir-verify (CTL/LTL, Causal Trace, Design/MIR Refinement, O3)"]
    REP["concir-repair (Deterministic Lock-Order Repair)"]
    CLI["concir-cli (concir-backend binary)"]

    IR --> SEM
    SEM --> CG
    SEM --> ENG
    UNIPN --> ENG
    CG --> VER
    ENG --> VER
    VER --> REP
    REP --> CLI
```

## Verification & Codegen Flow

```mermaid
flowchart TD
    S0["Stage 0: validate-contract, explain-contract, check-req (witness_animations)"]
    S1["Stage 1-2: SCIR lower (TraceMap) -> check / support / summarize"]
    S2["Model Check: explore (UniPN POR, CTL/LTL, WeakOrderingHazard, causal_trace)"]
    S2B["verify-design: N_req extension refinement + StateGluingRule"]
    REP["repair: deterministic lock-order cycle elimination"]
    CG["Stage 3: codegen --mode anchor (Safe Rust, Guarded_ structs, @fn_begin, O3) | mechanical"]
    VR["Stage 4: verify-refinement --project-dir --module (O2 MIR simulation + O3 data_guards)"]

    S0 --> S1
    S1 --> S2
    S1 --> S2B
    S2 -- "lock_order_deadlock" --> REP
    REP --> S2
    S2 -- "complete PASS" --> CG
    S2B -- "PASS" --> CG
    CG --> VR
```

## Crates

| Crate | Responsibility |
| --- | --- |
| `concir-ir` | Flat CIR & Structured `SCIR` AST, `MemoryOrdering`, `ReqProgram` + `StateGluingRule`, `Contract`, `TraceMap` |
| `concir-sem` | Lowered semantic program, static lock-protection & ordering validator |
| `concir-codegen` | Default `Anchor` Safe Rust emitter (`#![forbid(unsafe_code)]`, `Guarded_<lock>`, `MpscChannel`, `CountingSemaphore`, `TypeHole`, `O3Obligation`) + `--mode mechanical` (`cir_trace`) |
| `concir-engine` | Unified `HlnNet` execution engine & Ample-set Partial-Order Reduction (`--no-por` override) |
| `concir-verify` | Contract SSoT (`validate-contract`), `check-req`, CTL/LTL + non-vacuity, `WeakOrderingHazard`, `TraceMap`-folded `causal_trace`, `verify-design`, `verify-refinement` (`O2` + `O3_data_guard`) |
| `concir-repair` | Deterministic search-based lock-order repair & replay |
| `concir-cli` | Unified `concir-backend` CLI binary |

## CLI Reference

| Command | Role |
| --- | --- |
| `validate-contract` / `explain-contract` | Stage 0 contract sanity check, non-vacuity enforcement & NL explanation |
| `check-req` | Verify `concir-req-ir/1` net & extract `witness_animations` |
| `lower` / `check` / `support` / `summarize` | Lower `SCIR` (`TraceMap`), validate semantics, compute module lock-order quotient |
| `explore <prog> <contract> [--no-por]` | State exploration + CTL/LTL/Pattern/Health + `causal_trace` & `triage_category` |
| `verify-design --req <r> --design <p>` | Extension stuttering refinement + `StateGluingRule` verification |
| `repair <prog> <contract>` | Deterministic lock-order deadlock repair (`concir-repair-artifact-v1`) |
| `codegen <prog> --out <dir> [--mode anchor\|mechanical]` | Emit verified Safe Rust `Anchor` or traced `Mechanical` Cargo crate + `codegen.json` |
| `verify-refinement --spec <s> --impl-net <n> [--project-dir <d>] [--module <m>]` | Whole-program or modular MIR stuttering simulation (`O2`) + `O3_data_guard` check |

## Build & Test

```bash
cargo build --release --bin concir-backend
cargo test --workspace
```

(Uses `.cargo/config.toml` `[patch]` when run inside `backends/concir/` during local `UniPN` development.)
