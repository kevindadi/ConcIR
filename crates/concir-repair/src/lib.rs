//! Clean-slate hybrid repair, LLM-interactive `RepairAdvice`, `PatchIR`,
//! and the 4-gate requirement-preservation acceptance funnel (`concir-repair`).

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
