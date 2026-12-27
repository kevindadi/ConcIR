# ConcIR (`concir`)

Clean-slate **MLIR-style multi-dialect concurrency IR**, `unipn-ir/1` Petri-net interchange, Z3/cvc5 domain SMT proving, `#![forbid(unsafe_code)]` Anchor Safe Rust codegen, compiler-backed Rust MIR extraction (`rustc --emit=mir`), and LLM-interactive hybrid repair with a 4-gate requirement-preservation funnel.

- Architecture diagrams & crate index: [doc/architecture.md](file:///E:/local-repos/ConcIR/doc/architecture.md)
- Grand Petri-net unification & UniPN design: [doc/unipn-unification.md](file:///E:/local-repos/ConcIR/doc/unipn-unification.md)
- Detailed design & API docs: run `cargo doc --workspace --no-deps --open` (all documentation lives in English crate-level rustdocs)
- Examples: [examples/](file:///E:/local-repos/ConcIR/examples)

## Workspace Topology (10 Crates)

```mermaid
flowchart LR
    UNIPN["unipn (third_party/UniPN submodule)"]
    CORE["concir-core (Arena / CoreExpr / FusedLoc / Interfaces / Verdict)"]
    DIAL["concir-dialects (req / conc / scf / cf / cs / spec / diff)"]
    DSL["concir-dsl (.cir Parser / Formatter / JSON-AST)"]
    PN["concir-pn (unipn-ir/1 / PNML / DOT / Refinement)"]
    PASS["concir-passes (lower_req / lower_conc / extract_design_cs)"]
    SMT["concir-smt (SMT-LIB2 / Z3 / cvc5)"]
    CG["concir-codegen (Anchor Safe Rust + ProvenanceMap)"]
    MIR["concir-mir (rustc --emit=mir -> pn + cs + MirFacts)"]
    REP["concir-repair (PatchIR / RepairAdvice / 4-Gate Funnel)"]
    CLI["concir-cli (concir binary + MCP Manifest)"]

    CORE --> DIAL
    DIAL --> DSL
    DIAL --> PASS
    PASS --> PN
    UNIPN --> PN
    PASS --> SMT
    PASS --> CG
    DIAL --> MIR
    PN --> MIR
    DSL --> REP
    PN --> REP
    SMT --> REP
    MIR --> REP
    REP --> CLI
    CG --> CLI
```

## Quick Start (`concir`)

The core Petri-net library `UniPN` is vendored as a git submodule at `third_party/UniPN`.
Initialize it after cloning (do **not** pass `--recursive`):

```bash
git submodule update --init
```

```bash
# Build docs, lint, and test the entire workspace
cargo doc --workspace --no-deps
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Check, verify, generate Anchor Safe Rust, and verify MIR refinement
cargo run -p concir-cli -- check examples/account_transfer.cir
cargo run -p concir-cli -- verify-design examples/account_transfer.cir --solver auto
cargo run -p concir-cli -- codegen examples/account_transfer.cir --out target/tmp_anchor
cargo run -p concir-cli -- verify-refinement --spec examples/account_transfer.cir --crate-dir target/tmp_anchor --solver auto

# Track A standalone Rust crate audit & MCP manifest
cargo run -p concir-cli -- analyze-crate target/tmp_anchor --contract examples/audit_contract.cir --require-init
cargo run -p concir-cli -- mcp-schema
```

## CLI Summary (15 Commands, Exit Codes: `0=PASS, 1=FAIL, 2=ERROR, 3=UNKNOWN`)

| Group | Commands |
| :--- | :--- |
| Surface & IR | `fmt`, `check`, `lower`, `export-pn` |
| Formal Verification | `verify-req`, `verify-design`, `verify-domain` |
| Repair & Preservation | `repair-auto`, `advise`, `validate-patch`, `diff-requirements` |
| Codegen & MIR Audit | `codegen`, `analyze-crate`, `verify-refinement` |
| Integration | `mcp-schema` (`concir-mcp-manifest/2`) |
