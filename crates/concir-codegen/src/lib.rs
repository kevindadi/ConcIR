//! Compilable `#![forbid(unsafe_code)]` Anchor Safe Rust code generator for ConcIR.
//!
//! [`emit_anchor_crate`] translates a `conc` design declaration into a `#![forbid(unsafe_code)]`
//! Cargo crate: zero-dependency `std::sync` for sync-only designs, or optional
//! `tokio = { version = "1", features = ["full"] }` for designs using `async` locks/tasks/functions,
//! `await`, or blocking multi-arm `select`. It contains:
//! - `#![forbid(unsafe_code)]` enforcement in `src/lib.rs`.
//! - Ownership-enforced `Guarded_<lock>` structs wrapped inside `std::sync` (or `tokio::sync`)
//!   `Mutex` / `RwLock`.
//! - `src/domain.rs` placeholder `TypeHole_*` types emitted from `opaque("...")` fields.
//! - Self-contained `CountingSemaphore`, bounded channels (`<ch>_tx` / `Mutex<Receiver>`),
//!   `Atomic*` ordering mappings, and `Condvar::wait_while` / `tokio::sync::Notify` loops.
//! - Structured provenance anchors (`// @fn_begin`, `// @fn_end`, `// @hole_begin`, `// @hole_end`,
//!   `// @milestone`) plus [`PROVENANCE_SCHEMA`] (`concir-provenance/2`) in `provenance_map.json`
//!   so downstream MIR extraction and repair tools map Rust spans back to `.cir` and `@req` IDs.

pub mod emit_anchor;

pub use emit_anchor::{
    emit_anchor_crate, write_crate_to_dir, GeneratedCrate, ProvenanceEntry, ProvenanceMap,
    PROVENANCE_SCHEMA,
};
