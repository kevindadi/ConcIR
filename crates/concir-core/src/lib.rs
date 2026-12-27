//! Clean-slate MLIR-style core IR foundation for ConcIR v2.
//!
//! Provides:
//! - [`loc`]: Fused multi-stage provenance locations (`ReqTag`, `DslSpan`, `RustSpan`, `Fused`).
//! - [`arena`]: Typed arena identifiers and deterministic structural hashing (`CanonicalHash`).
//! - [`ty`]: Unified type system with type-driven default modeling and `Opaque` type holes.
//! - [`expr`]: Single unified expression language (`CoreExpr`) across requirements, design, SMT, and verification.
//! - [`verdict`]: Three-valued soundness verdicts, approximation tracking, degradation reports, and diagnostics.
//! - [`interfaces`]: Shared OpInterface traits (`MemoryEffect`, `ObservableAction`, `RepairableRegion`, `VerifiableObligation`, `DialectVerifier`).
//! - [`pass`]: `Pass` and `PassManager` with automatic post-pass dialect verification.

pub mod arena;
pub mod expr;
pub mod interfaces;
pub mod loc;
pub mod pass;
pub mod ty;
pub mod verdict;

pub use arena::{Arena, CanonicalHash, Id};
pub use expr::{
    eval_expr, parse_expr, typecheck_expr, BinaryOp, BuiltinFn, CoreExpr, EvalError, Literal,
    TypeEnv, UnaryOp, Value, ValueEnv,
};
pub use interfaces::{
    ActionLabel, DialectVerifier, Effect, MemoryEffectInterface, Mutability,
    ObservableActionInterface, RepairLayer, RepairableRegionInterface,
    VerifiableObligationInterface,
};
pub use loc::{FileId, Location, Span};
pub use pass::{Pass, PassFailure, PassManager};
pub use ty::Type;
pub use verdict::{
    ApproximationKind, BoundaryReason, DegradationEntry, DegradationReport, Diagnostic,
    PropertyPolarity, Severity, SoundnessBoundary, Verdict, VerifyReport,
};
