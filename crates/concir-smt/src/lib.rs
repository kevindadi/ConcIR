//! Shared design-time and MIR code-time SMT-LIB2 domain-invariant prover (`concir-smt`).
//!
//! # Unified Proof Pipeline
//!
//! Both Stage 2 (design-time `extract_design_cs`) and Stage 4 / Track A (Rust MIR
//! `concir-mir`) lower into the same `cs` dialect (`InitState` + `CriticalSection`) and prove
//! the exact same `spec` obligations (`conserves`, `bounds`, `monotonic`, `invariant`) via this
//! crate:
//! - **Base case (`ExitKind::Init`)**: checks `Mutex::new` / `RwLock::new` / resource defaults.
//!   With [`verify_domain_invariants_with_options`] and `require_init = true`, missing or
//!   incomplete constructors are reported as `Fail` or `Unknown` rather than skipped.
//! - **Inductive exits**: checks every acyclic path across `Normal` and `DropExit`.
//!   MIR `cleanup`, `panic`, `unwind`, and `EarlyReturnErr` (`?`) paths are excluded by design
//!   (assuming panic-free / `panic = abort` and non-fallible critical sections).
//! - **Track A scoping**: [`qualify_rule_expr`] rewrites bare single-lock identifiers (such as
//!   `on pool: active >= 0`) to dotted field names (`pool.active`).
//! - **Encoding safeguards**: negative `BoundedInt` bounds emit valid SMT-LIB2 `(- N)` syntax,
//!   non-relational rules include machine-integer bounds for overflow fidelity, and synthetic
//!   boolean path symbols (such as `__branch_ok`) are automatically declared.
//! - **Solver driver**: [`run_smt2`] invokes Z3 or cvc5 (`SolverKind::Auto | Z3 | Cvc5`) via
//!   stdin/stdout and returns structured `Unsat`, `Sat { model }`, `Unknown`, or `Unavailable`.

pub mod encode;
pub mod prove;
pub mod solver;

pub use encode::{
    encode_expr, encode_init_query, encode_section_exit_queries, qualify_rule_expr, sanitize_smt,
    with_domain_expr,
};
pub use prove::{
    verify_domain_invariants, verify_domain_invariants_with_options, DomainCheckRow,
    DomainVerifyReport,
};
pub use solver::{run_smt2, SolverKind, SolverStatus};
