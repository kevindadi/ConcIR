//! Design-time and MIR-ready SMT-LIB2 domain-invariant prover (`concir-smt`).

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
