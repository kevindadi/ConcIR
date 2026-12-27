//! Shared MLIR-style OpInterface traits across all ConcIR v2 dialects.

use serde::{Deserialize, Serialize};

use crate::loc::Location;
use crate::verdict::Diagnostic;

/// Fine-grained memory and concurrency effect produced by an operation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Effect {
    Read(String),
    Write(String),
    Acquire(String),
    Release(String),
    Yield,
    MayBlock,
    MayPanic,
}

/// Implemented by operations whose side effects govern POR, race checking,
/// `lock_across_await`, TOCTOU splitting, and `@hole` purity.
pub trait MemoryEffectInterface {
    fn memory_effects(&self) -> Vec<Effect>;
}

/// Observable alphabet label used by the unified stuttering refinement engine.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ActionLabel {
    Tau,
    Milestone(String),
    Sync { op: String, resource: String },
    FnComplete(String),
}

/// Maps any operation or Petri net transition into the shared observable alphabet.
pub trait ObservableActionInterface {
    fn observable_action(&self) -> ActionLabel;
}

/// Target abstraction layer in the 4-tier repair loop (`Loop 0..3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairLayer {
    Req,
    Design,
    Hole,
    Code,
}

/// Whether a region may be modified by automated or LLM-guided repair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mutability {
    Mutable,
    Frozen,
}

/// Implemented by repairable IR regions (`spec`, `design`, `task`, `@hole`, etc.).
pub trait RepairableRegionInterface {
    fn repair_layer(&self) -> RepairLayer;
    fn mutability(&self) -> Mutability;
    fn region_id(&self) -> Option<&str>;
    fn location(&self) -> &Location;
}

/// Implemented by every verification obligation in the `spec` dialect.
pub trait VerifiableObligationInterface {
    fn obligation_id(&self) -> &str;
    fn explain_nl(&self) -> String;
    fn req_tags(&self) -> Vec<&str>;
}

/// Implemented by every dialect container so [`crate::pass::PassManager`] can verify invariants
/// before and after every transformation pass.
pub trait DialectVerifier {
    fn verify_dialect(&self) -> Vec<Diagnostic>;
}
