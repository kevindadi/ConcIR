//! MLIR-style progressive lowering passes and Agent prompt emission for ConcIR:
//!
//! - [`lower_req`]: lowers the `req` dialect (`SpecDecl`) into an exact `unipn-ir/1` [`PnModule`]
//!   for requirement self-checking, witness animation, and Stage 2 refinement bounds.
//! - [`lower_conc`]: lowers the `conc` dialect (`DesignDecl`) into `unipn-ir/1` preserving
//!   ownership-based `Mutex`/`RwLock` (64-weight reader/writer capacity), `BroadcastIn` /
//!   `BroadcastOut` condvar `notify_all` arcs, single-waiter `Inhibit` no-op branches, scoped
//!   task multiplicity (`bound`), LIFO early-return unlocks, and atomic pure `@hole` steps.
//!   Unmodeled branch conditions are lowered nondeterministically and explicitly recorded as
//!   `OverApprox` in `envelope.degradations`.
//! - [`extract_cs`]: path-sensitive critical-section SSA extractor (`conc -> cs`) preserving
//!   `if`/`else` conditions in `CsTerminator::Branch`, maximal nested lock regions, and
//!   symbolic `pre(...)` references for design-time SMT proving.
//! - [`prompt`]: emits a verified `concir-agent-prompt/1` Markdown/JSON implementation contract
//!   so coding agents write idiomatic `#![forbid(unsafe_code)]` Rust and close the loop with
//!   `concir verify-refinement` and `concir analyze-crate`.
//!
//! [`PnModule`]: concir_pn::PnModule

pub mod extract_cs;
pub mod lower_conc;
pub mod lower_req;
pub mod prompt;

pub use extract_cs::extract_design_cs;
pub use lower_conc::lower_design_to_pn;
pub use lower_req::lower_req_to_pn;
pub use prompt::{
    emit_agent_prompt, write_prompt_artifacts, AgentImplementationPrompt, PromptFunction,
    PromptHole, PromptLockEdge, PromptObligation, PromptResource, PromptTask, PROMPT_SCHEMA,
};
