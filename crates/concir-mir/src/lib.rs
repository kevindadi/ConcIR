//! Compiler-backed Rust MIR extractor (`concir-mir`) producing:
//! - `impl_net: PnModule` (`unipn-ir/1` synchronization + modeled-state Petri net)
//! - `cs: CsModule` (`InitState`, path-sensitive `CriticalSection`s with all exit kinds,
//!   and `MirFacts`: `O1`, `O3`, `lock_across_await`, `toctou_splits`, `soundness_boundary`)
//!
//! Uses `rustc --edition 2024 --crate-type lib --emit=mir -Z mir-include-spans` directly so
//! no `rustc-dev` installation is required and no artifacts are written into the target crate.

pub mod analyze_facts;
pub mod build_cs;
pub mod build_pn;
pub mod mir_parser;
pub mod source_meta;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use concir_dialects::cs::CsModule;
use concir_pn::PnModule;
use serde::{Deserialize, Serialize};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Complete MIR extraction bundle consumed by `concir-pn`, `concir-smt`, and `concir-repair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirExtractionResult {
    pub crate_name: String,
    pub impl_net: PnModule,
    pub cs: CsModule,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<serde_json::Value>,
    pub mir_functions: usize,
}

/// Extract `impl_net`, `cs`, and `MirFacts` from a Rust crate directory containing `src/lib.rs`
/// (or `src/main.rs`).
pub fn extract_crate_mir(crate_dir: &Path) -> Result<MirExtractionResult, String> {
    let crate_name = crate_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("extracted_crate")
        .to_string();
    let entry = if crate_dir.join("src").join("lib.rs").exists() {
        crate_dir.join("src").join("lib.rs")
    } else if crate_dir.join("src").join("main.rs").exists() {
        crate_dir.join("src").join("main.rs")
    } else {
        return Err(format!(
            "no src/lib.rs or src/main.rs found under '{}'",
            crate_dir.display()
        ));
    };

    let meta = source_meta::collect_source_meta(crate_dir)?;
    let mir_fns = mir_parser::run_rustc_emit_mir(&entry, crate_dir)?;
    let mir_functions = mir_fns.len();

    let (facts, raw_ptr_seen) = analyze_facts::analyze_mir_facts(&mir_fns, &meta);
    let mut cs = build_cs::extract_cs_from_mir(&mir_fns, &meta, facts);
    if raw_ptr_seen && cs.facts.soundness_boundary.complete {
        cs.facts.soundness_boundary.push_reason(
            "raw_pointer_mir",
            "MIR contains raw pointer cast or dereference outside modeled safe references",
            concir_core::loc::Location::Unknown,
        );
    }
    let impl_net = build_pn::extract_pn_from_mir(&crate_name, &mir_fns, &meta, &cs);

    Ok(MirExtractionResult {
        crate_name,
        impl_net,
        cs,
        provenance: meta.provenance,
        mir_functions,
    })
}

/// Convenience helper extracting MIR directly from an in-memory Rust `lib.rs` string.
pub fn extract_source_str(crate_name: &str, src: &str) -> Result<MirExtractionResult, String> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "concir_mir_{}_{}_{}",
        crate_name,
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src"))
        .map_err(|e| format!("failed creating temp crate dir: {e}"))?;
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )
    .map_err(|e| format!("failed writing temp Cargo.toml: {e}"))?;
    fs::write(dir.join("src").join("lib.rs"), src)
        .map_err(|e| format!("failed writing temp src/lib.rs: {e}"))?;

    let result = extract_crate_mir(&dir);
    let _ = fs::remove_dir_all(&dir);
    result
}
