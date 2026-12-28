//! Unified `concir` CLI binary exposing deterministic verification, export,
//! repair, requirement-diff, agent-prompt emission, and Rust MIR analysis commands.
//!
//! # Workflows
//!
//! - **Track A (Code-First)**: `concir analyze-crate <crate_dir> --contract <verify.cir> --require-init --solver auto`
//! - **Track B (Plan-First)**: `check` -> `verify-req` -> `verify-design` -> `prompt` -> agent writes Rust -> `verify-refinement`
//!
//! # Commands (17 Total)
//!
//! | Group | Command | Role |
//! | :--- | :--- | :--- |
//! | Surface & IR | `fmt` | Canonical 4-space idempotent `.cir` formatter |
//! | Surface & IR | `check` | Static dialect verification (`U`/`R`/`C`/`S`/`CS`) |
//! | Surface & IR | `lower` | Emit lowered `concir-ir/2` JSON (`pn_req`, `pn_design`, `cs`) |
//! | Surface & IR | `export-pn` | Export `unipn-ir/1` as JSON, `unipn-json` (`unipn-model/3`), DOT, PNML, Tina, LoLA, Romeo, TAPAAL, or ORIS |
//! | Verification | `analyze-pn` | Run UniPN P/T-semiflow invariants, pure/joint DBM state-class analysis, backend dispatch, POR, and structural reduction (json/sarif) |
//! | Verification | `verify-req` | Verify requirement net `N_req` and deadlock freedom (optional `--por`) |
//! | Verification | `verify-design` | Verify `N_design` (optional `--por`), `N_req <= N_design` refinement, and design SMT (json/sarif) |
//! | Verification | `verify-domain` | Run SMT domain invariants across `InitState` and critical sections |
//! | Repair | `repair-auto` | Run Loop 0 deterministic ABBA lock-order repair |
//! | Repair | `advise` | Compress failure JSON into `concir-repair-advice/2` (JSON/Markdown) |
//! | Repair | `validate-patch` | Run 4-gate requirement-preservation acceptance funnel |
//! | Repair | `diff-requirements` | Classify spec diffs as `Preserved`/`Strengthened`/`Weakened`/`Dropped` |
//! | Code & MIR | `prompt` | Emit `concir-agent-prompt/1` Markdown/JSON implementation contract for coding agents |
//! | Code & MIR | `analyze-crate` | Track A Rust MIR audit (`O1`/`O3`/`await`/`TOCTOU`/boundary/SMT) |
//! | Code & MIR | `verify-refinement` | Track B Stage 4 code-to-design refinement (`O1+O2+O3+SMT`) |
//! | Integration | `bench` | Run Requirement->Net and Code->Net correspondence benchmark suites |
//! | Integration | `mcp-schema` | Emit deterministic `concir-mcp-manifest/2` tool manifest |
//!
//! # Wire Schemas
//!
//! `unipn-ir/1`, `unipn-model/3`, `sarif/2.1.0`, `concir-ir/2`, `concir-bench/1`, `concir-repair-advice/2`, `concir-patch/1`,
//! `concir-agent-prompt/1`, and `concir-mcp-manifest/2`.
//!
//! # Exit Codes
//!
//! - `0`: PASS / OK
//! - `1`: FAIL / rejected patch
//! - `2`: usage / parse / I/O error
//! - `3`: UNKNOWN (truncated / unsound approximation / incomplete boundary / solver unavailable)

mod bench;
mod code_commands;
mod commands;
mod sarif;

use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print_usage();
        return ExitCode::from(0);
    }
    let code = commands::dispatch(&args[0], &args[1..]);
    ExitCode::from(code)
}

fn print_usage() {
    println!(
        "concir — MLIR-style ConcIR CLI\n\n\
         Commands:\n\
           fmt <file.cir>\n\
           check <file.cir>\n\
           lower <file.cir> [--target req|design|all]\n\
           export-pn <file.cir> [--format json|unipn-json|dot|pnml|tina|lola|romeo|tapaal|oris] [--profile pt|full] [--target req|design] [--with-meta]\n\
           analyze-pn <file.cir> [--target req|design] [--mode invariants|timed|timed-higher-order|backend|por|reduce|all] [--backend auto|lpn|higher-order] [--format json|sarif]\n\
           verify-req <file.cir> [--por]\n\
           verify-design <file.cir> [--solver auto|z3|cvc5] [--por] [--format json|sarif]\n\
           verify-domain <file.cir> [--solver auto|z3|cvc5]\n\
           repair-auto <file.cir>\n\
           advise <report.json> --baseline <base.cir> [--format json|markdown]\n\
           validate-patch --baseline <base.cir> --candidate <cand.cir> [--freeze <task>]\n\
           diff-requirements <old.cir> <new.cir>\n\
           prompt <file.cir> [--format markdown|json] [--out <path>] [--crate-dir <dir>]\n\
           analyze-crate <crate_dir> [--contract <verify.cir>] [--require-init] [--solver auto|z3|cvc5] [--format json|sarif]\n\
           verify-refinement --spec <design.cir> --crate-dir <dir> [--solver auto|z3|cvc5] [--format json|sarif]\n\
           bench [--suite req|code|all] [--format json|markdown] [--solver auto|z3|cvc5] [--root <dir>]\n\
           mcp-schema"
    );
}
