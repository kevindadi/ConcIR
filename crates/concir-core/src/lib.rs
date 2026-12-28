//! Clean-slate MLIR-style core IR foundation for ConcIR.
//!
//! # First-Principles Architecture
//!
//! ConcIR separates three concerns that must not be conflated:
//! 1. **Surface language** (`concir-dsl`, `.cir`): concise syntax for humans and LLMs.
//! 2. **Core behavioral IR** (`concir-core` / `concir-dialects`): typed analysis, SMT, agent prompt emission, and repair.
//! 3. **Petri-net interchange bus** (`concir-pn`, `unipn-ir/1`): cross-model verification and refinement.
//!
//! Design pillars:
//! - **Rust-native MLIR**: multi-dialect progressive lowering, nested lexical regions, shared
//!   `OpInterface` traits, `PassManager`, and fused provenance locations implemented with strongly
//!   typed Rust ADTs and arenas instead of untyped string ops.
//! - **Correct-by-construction**: ownership-first synchronization resources, lexical RAII lock
//!   scopes, type-driven finite-state modeling, and unified `@hole` sites make invalid states
//!   unrepresentable at the surface syntax layer.
//! - **Single source of truth**: one expression language ([`expr::CoreExpr`]), one type system
//!   ([`ty::Type`]), one verification dialect (`spec`), one Petri-net interchange (`unipn-ir/1`),
//!   and one generic stuttering refinement engine.
//! - **Repair-native and requirement-preserving**: repair operates directly on typed IR regions
//!   with mandatory requirement-preservation gates.
//! - **Three-valued soundness**: lossy or approximating transformations emit explicit
//!   [`DegradationReport`] entries, and [`Verdict::sound_pass`] never downgrades `Unknown` or
//!   unsound approximations to `Pass`.
//!
//! # Core Modules
//!
//! - [`loc`]: Fused multi-stage provenance locations (`ReqTag`, `DslSpan`, `RustSpan`, `Named`,
//!   `Fused`) preserved across lowering passes so diagnostics and witnesses map back to source.
//! - [`arena`]: Typed arena identifiers (`Id<T>`) and deterministic structural hashing
//!   ([`CanonicalHash`]) used for anti-oscillation checks.
//! - [`ty`]: Unified type system where bounded finite types enter Petri-net state space by default
//!   and `Type::Opaque` abstracts sequential domain payloads as implementation notes.
//! - [`expr`]: Single unified expression language ([`CoreExpr`]) supporting arithmetic, safe
//!   checked/saturating ops, logic, field access, conditionals, and verification predicates
//!   (`pre`, `done`, `held`, `emitted`, `len`).
//! - [`verdict`]: Three-valued soundness verdicts, [`ApproximationKind`], [`PropertyPolarity`],
//!   [`SoundnessBoundary`], [`DegradationReport`], and structured [`Diagnostic`] records.
//! - [`interfaces`]: Shared `OpInterface` traits (`MemoryEffectInterface`,
//!   `ObservableActionInterface`, `RepairableRegionInterface`, `VerifiableObligationInterface`,
//!   and `DialectVerifier`) avoiding monolithic matches across passes.
//! - [`pass`]: [`Pass`] and [`PassManager`] with automatic pre-/post-pass dialect verification.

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
