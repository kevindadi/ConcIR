# ConcIR Architecture Diagrams

Visual overview of the MLIR-style multi-dialect ConcIR architecture. Detailed design
rationale, invariants, syntax rules, and API documentation live directly in each crate's
module-level rustdoc (run `cargo doc --workspace --no-deps --open`).

---

## 1. Panoramic Multi-Dialect Architecture

```mermaid
flowchart TB
    subgraph SURF["Surface Layer: ConcDSL (.cir text + 1:1 lossless JSON AST)"]
        DSL_REQ["spec block (requirement roles / milestones / abstract state)"]
        DSL_DES["design block (owned sync primitives / structured concurrency / @hole / refines)"]
        DSL_VER["verify block (temporal protocol rules + domain SMT invariants)"]
    end

    subgraph CORE["MLIR-Style Unified IR Core (concir-core: Arena + Region + FusedLoc + OpInterfaces + PassManager)"]
        D_REQ["req dialect (role state machines / milestones / abstract transitions)"]
        D_CONC["conc dialect (owned locks / RAII regions / channels / condvars / @hole)"]
        D_SCF["scf + cf dialects (structured control flow / canonical CFG)"]
        D_CS["cs dialect (critical-section SSA / InitState / 5 exit kinds)"]
        D_SPEC["spec dialect (CTL / LTL / patterns / refinement / SMT invariants)"]
        D_PN["pn dialect family (unified Petri-net bus: pt / color / data / time profiles)"]
    end

    subgraph CODE["Bidirectional Code Boundary"]
        RUST_CG["Anchor Safe Rust Codegen (Guarded_*, TypeHole, @fn_begin)"]
        MIR_EX["concir-mir (rustc --emit=mir extractor)"]
    end

    subgraph ENG["Shared Verification, Repair, and Interop Backends"]
        UNIPN["UniPN Core (POR / CTL / LTL / BugKind / P-T invariants)"]
        REF["Unified Stuttering Refinement Engine (N_req <= N_design <= N_impl)"]
        SMT["Domain SMT Prover (Z3 / cvc5)"]
        REP["Hybrid Repair & Preservation Subsystem (auto-repair / RepairAdvice / RepairSession)"]
        LLM["External LLM / Agent (MCP interaction via RepairAdvice / PatchIR)"]
        EXT["External Petri-Net Interop (PNML / DOT / LoLA / Tina / Romeo / ORIS)"]
    end

    DSL_REQ --> D_REQ
    DSL_DES --> D_CONC
    DSL_VER --> D_SPEC

    D_REQ -->|"LowerReqToPn"| D_PN
    D_CONC -->|"LowerConcToScf"| D_SCF
    D_CONC -->|"ExtractDesignCs"| D_CS
    D_SCF -->|"LowerScfToPn"| D_PN
    D_CONC -->|"EmitAnchorRust"| RUST_CG
    D_CONC <-->|"PatchIR + .cir diff"| REP

    MIR_EX -->|"ExtractSyncNet"| D_PN
    MIR_EX -->|"ExtractMirCs + Facts"| D_CS

    D_PN --> UNIPN
    D_PN --> REF
    D_PN <--> EXT
    D_SPEC --> UNIPN
    D_SPEC --> REF
    D_SPEC --> SMT
    D_CS --> SMT

    UNIPN -->|"counterexample"| REP
    REF -->|"refinement violation"| REP
    SMT -->|"SMT model"| REP
    D_SPEC -->|"immutable req baseline"| REP
    REP -->|"RepairAdvice + frozen scope + must_preserve"| LLM
    LLM -->|"candidate patch (.cir / Rust)"| REP
```

---

## 2. Layered `unipn-ir/1` Petri-Net Profile Bus

```mermaid
flowchart LR
    PT["Profile: pt (Places, Transitions, Weighted/Inhibit/Broadcast Arcs, Labels, Spans)"]
    COL["Profile: color (Colored thread/role tokens, stack frames, symmetry groups)"]
    DATA["Profile: data (Bounded var store, CoreExpr guards/updates, RW footprint)"]
    TIME["Profile: time (Merlin-Farber intervals / priorities / DBM clock zones)"]

    PT --> COL
    PT --> DATA
    COL --> HLN["Composition: pt + color + data (HlnNet / CvnNet / N_req / N_design)"]
    DATA --> HLN
    PT --> TIME
    PT --> MIR_NET["Composition: pt or pt + color (MIR sync net N_impl)"]
```

---

## 3. Four-Tier Hybrid Repair and Requirement-Preservation Loop

```mermaid
flowchart TD
    FAIL["Any Verification Failure (UniPN / Refinement / SMT / MIR Facts)"]
    ATTR["Causal Attribution & Tier Routing (FusedLoc + FailureClass)"]

    L0["Loop 0: Deterministic Zero-Token Repair (e.g. ABBA lock-order pass)"]
    L1["Loop 1: Local Implementation Repair (only blamed @hole or Rust function)"]
    L2["Loop 2: Design Protocol Escalation (return to conc design .cir layer)"]
    L3["Loop 3: Requirement Conflict Gate (minimal conflict subset; never mutate reqs)"]

    ADV["Synthesize RepairAdvice (folded witness + must_preserve + frozen mask + history)"]
    LLM["LLM / Agent Candidate Patch (.cir or Rust)"]
    GATE["4-Gate Acceptance Funnel (Scope freeze -> Anti-oscillation -> Req preservation & anti-vacuity -> Monotonic score)"]

    PASS["Verified Pass (clean .cir / .rs diff + preservation proof)"]
    USER["Human Review Gate (required for spec or protocol changes)"]

    FAIL --> ATTR
    ATTR -->|"auto-fixable (ABBA cycle)"| L0
    L0 -->|"fixed"| GATE
    L0 -->|"no deterministic fix"| ADV

    ATTR -->|"O1 / O3 / await-lock / TOCTOU / SMT exit fail"| L1
    ATTR -->|"protocol deadlock / sync mismatch / topology change"| L2
    ATTR -->|"N_req conflict or unreachable milestone"| L3

    L1 --> ADV
    L2 --> ADV
    ADV --> LLM
    LLM --> GATE

    GATE -->|"rejected (scope / weakened / oscillation / regression)"| ADV
    GATE -->|"accepted (Loop 0/1)"| PASS
    GATE -->|"accepted (Loop 2 protocol change)"| USER
    L3 --> USER
```

---

## 4. Clean-Slate 10-Crate Workspace Topology

```mermaid
flowchart LR
    UNIPN["unipn (third_party/UniPN submodule)"]

    CORE["concir-core (Arena / Type / CoreExpr / FusedLoc / Interfaces / PassManager)"]
    DIAL["concir-dialects (req / conc / scf / cf / cs / spec / diff)"]
    DSL["concir-dsl (.cir Parser / Formatter / JSON-AST)"]
    PASS["concir-passes (lower_req / lower_conc / extract_design_cs)"]
    PNB["concir-pn (unipn-ir/1 / DOT / PNML / Refinement / ModelCheck)"]
    SMT["concir-smt (SMT-LIB2 / Z3 / cvc5)"]
    CG["concir-codegen (Anchor Safe Rust + ProvenanceMap)"]
    REP["concir-repair (PatchIR / RepairAdvice / 4-Gate Funnel)"]
    MIR["concir-mir (rustc --emit=mir -> pn + cs + MirFacts)"]
    CLI["concir-cli (unified concir binary + MCP Manifest)"]

    CORE --> DIAL
    DIAL --> DSL
    DIAL --> PASS
    PASS --> PNB
    UNIPN --> PNB
    PASS --> SMT
    PASS --> CG
    DIAL --> MIR
    PNB --> MIR
    DSL --> REP
    PNB --> REP
    SMT --> REP
    MIR --> REP
    REP --> CLI
    CG --> CLI
```

---

## Crate Rustdoc Index

| Crate | Entry Point | Primary Scope |
| :--- | :--- | :--- |
| `concir-core` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-core/src/lib.rs) | First-principles IR foundation, `FusedLoc`, `CoreExpr`, `OpInterface`s, `PassManager`, `Verdict` |
| `concir-dialects` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-dialects/src/lib.rs) | Six-dialect matrix, static diagnostic families, `diff_requirements` |
| `concir-dsl` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-dsl/src/lib.rs) | ConcDSL `.cir` syntax, compact EBNF, type-driven modeling, formatter, JSON AST |
| `concir-pn` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-pn/src/lib.rs) | `unipn-ir/1` profiles, degradation contract, PNML/DOT codecs, stuttering refinement |
| `concir-passes` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-passes/src/lib.rs) | `lower_req_to_pn`, `lower_design_to_pn`, path-sensitive `extract_design_cs` |
| `concir-smt` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-smt/src/lib.rs) | Unified design-time and MIR code-time SMT-LIB2 domain invariant prover |
| `concir-codegen` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-codegen/src/lib.rs) | `#![forbid(unsafe_code)]` Anchor Safe Rust emitter and `provenance_map.json` |
| `concir-mir` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-mir/src/lib.rs) | `rustc --emit=mir` extractor producing `impl_net`, `cs`, and `MirFacts` |
| `concir-repair` | [lib.rs](file:///E:/local-repos/ConcIR/crates/concir-repair/src/lib.rs) | Loop 0-3 repair routing, `RepairAdvice`, `PatchIR`, 4-gate funnel, code verification |
| `concir-cli` | [main.rs](file:///E:/local-repos/ConcIR/crates/concir-cli/src/main.rs) | Track A/B workflows, 15 CLI commands, wire schemas, exit codes |
