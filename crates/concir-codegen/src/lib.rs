//! Compilable `#![forbid(unsafe_code)]` Anchor Safe Rust code generator for ConcIR v2.

pub mod emit_anchor;

pub use emit_anchor::{
    emit_anchor_crate, write_crate_to_dir, GeneratedCrate, ProvenanceEntry, ProvenanceMap,
    PROVENANCE_SCHEMA,
};
