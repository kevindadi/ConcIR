//! Unified `concir` CLI binary exposing deterministic verification, export,
//! repair, requirement-diff, and Anchor Safe Rust codegen commands.
//!
//! Exit codes aligned with `ConcPlanVerify`:
//! - `0`: PASS / OK
//! - `1`: FAIL / rejected patch
//! - `2`: usage / parse / I/O error
//! - `3`: UNKNOWN (truncated / unsound approximation / solver unavailable)

mod code_commands;
mod commands;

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
           export-pn <file.cir> [--format json|dot|pnml] [--profile pt|full] [--target req|design]\n\
           verify-req <file.cir>\n\
           verify-design <file.cir> [--solver auto|z3|cvc5]\n\
           verify-domain <file.cir> [--solver auto|z3|cvc5]\n\
           repair-auto <file.cir>\n\
           advise <report.json> --baseline <base.cir> [--format json|markdown]\n\
           validate-patch --baseline <base.cir> --candidate <cand.cir> [--freeze <task>]\n\
           diff-requirements <old.cir> <new.cir>\n\
           codegen <file.cir> --out <dir>\n\
           analyze-crate <crate_dir> [--contract <verify.cir>] [--require-init] [--solver auto|z3|cvc5]\n\
           verify-refinement --spec <design.cir> --crate-dir <dir> [--solver auto|z3|cvc5]\n\
           mcp-schema"
    );
}
