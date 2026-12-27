//! Compilable `#![forbid(unsafe_code)]` Anchor Safe Rust code generator for ConcIR.
//!
//! [`emit_anchor_crate`] translates a `conc` design declaration into a zero-dependency Cargo
//! crate containing:
//! - `#![forbid(unsafe_code)]` enforcement in `src/lib.rs`.
//! - Ownership-enforced `Guarded_<lock>` structs wrapped inside `std::sync::Mutex` / `RwLock`.
//! - `src/domain.rs` placeholder `TypeHole_*` types emitted from `opaque("...")` fields.
//! - Self-contained `CountingSemaphore`, `mpsc::sync_channel` (`<ch>_tx` / `Mutex<Receiver>`),
//!   `Atomic*` ordering mappings, and `Condvar::wait_while` loops.
//! - Structured provenance anchors (`// @fn_begin`, `// @fn_end`, `// @hole_begin`, `// @hole_end`,
//!   `// @milestone`) plus [`PROVENANCE_SCHEMA`] (`concir-provenance/2`) in `provenance_map.json`
//!   so downstream MIR extraction and repair tools map Rust spans back to `.cir` and `@req` IDs.

pub mod emit_anchor;

pub use emit_anchor::{
    emit_anchor_crate, write_crate_to_dir, GeneratedCrate, ProvenanceEntry, ProvenanceMap,
    PROVENANCE_SCHEMA,
};
