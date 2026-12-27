//! Hybrid repair, LLM-interactive `RepairAdvice`, `PatchIR`, code-level verification,
//! and the 4-gate requirement-preservation acceptance funnel (`concir-repair`).
//!
//! # Four-Tier Repair Routing (`Loop 0..3`)
//!
//! - **Loop 0 (`RepairLoop::Loop0Auto`)**: deterministic zero-token symbolic repair (such as
//!   ABBA lock-order cycle elimination via [`repair_lock_order`]), emitting a clean `.cir` diff.
//! - **Loop 1 (`RepairLoop::Loop1LocalCode`)**: local `@hole` or Rust function fixes for `O1`
//!   purity, `O3` data guards, `lock_across_await`, `toctou_splits`, `DomainInvariantFail`, and
//!   incomplete soundness boundaries while freezing the surrounding protocol and specification.
//! - **Loop 2 (`RepairLoop::Loop2DesignEscalation`)**: protocol deadlocks or `O2` code-to-design
//!   synchronization mismatches; forbids ad-hoc lock edits in Rust and escalates back to `.cir`.
//! - **Loop 3 (`RepairLoop::Loop3UserReqClarification`)**: contradictory requirements escalated
//!   to the user; LLMs must never silently drop or relax requirements.
//!
//! # Structured LLM Guidance (`concir-repair-advice/2`)
//!
//! [`RepairAdvice`] compresses raw Petri-net traces, refinement failures, MIR facts, and SMT
//! counterexamples into low-token JSON or prompt Markdown via `FusedLoc` causal witness folding,
//! exit-kind-specific SMT guidance, explicit editable/frozen scopes, dynamically extracted
//! `must_preserve` obligations, and `tried_and_failed` anti-oscillation history.
//!
//! # Four-Gate Acceptance Funnel ([`RepairSession`])
//!
//! Every candidate patch must clear all four gates before acceptance:
//! 1. **Spec immutability & frozen scope**: blocks dropped/weakened rules and edits outside the
//!    allowed task or `@hole` region.
//! 2. **Anti-oscillation**: canonical structural hash (`CanonicalHash`) blocks `A -> B -> A` loops.
//! 3. **Verification, anti-vacuity & refinement**: ensures static validity, protocol checks,
//!    reachable milestones, and preserved stuttering refinement.
//! 4. **Monotonic best checkpoint**: lexicographic [`CandidateScore`] retains the best snapshot
//!    and reports exact regressions on rejected candidates.
//!
//! # Code-Level Entrypoints
//!
//! - [`analyze_rust_crate`]: Track A standalone Rust crate audit with optional `.cir` contract.
//! - [`verify_code_refinement`]: Track B Stage 4 check (`O1 + O2 + O3 + await + TOCTOU + SMT`).
//! - [`validate_rust_hole_patch`]: verifies edits stay strictly inside `@hole_begin .. @hole_end`.

pub mod advisor;
pub mod code_verify;
pub mod funnel;
pub mod lock_repair;
pub mod patch;

pub use advisor::{
    advise_from_diagnostics, advise_from_json_report, advise_from_mir_facts,
    advise_from_pn_report, advise_from_refinement, advise_from_requirement_diff,
    advise_from_smt_failure, extract_must_preserve, fold_causal_witness, CausalStep, FailureClass,
    RepairAdvice, RepairLoop, REPAIR_ADVICE_SCHEMA,
};
pub use code_verify::{
    analyze_rust_crate, validate_rust_hole_patch, verify_code_refinement, CodeAuditReport,
    CodeRefinementReport,
};
pub use funnel::{CandidateScore, GateDecision, RepairSession};
pub use lock_repair::{detect_lock_order_cycles, repair_lock_order, AutoRepairOutcome, LockOrderEdge};
pub use patch::{apply_patch, format_cir_diff, PatchArtifact, PatchOp, PATCH_IR_SCHEMA};
