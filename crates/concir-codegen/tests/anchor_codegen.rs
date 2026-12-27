use std::fs;
use std::path::Path;
use std::process::Command;

use concir_codegen::{emit_anchor_crate, write_crate_to_dir};
use concir_core::loc::FileId;
use concir_dsl::parse_str;

#[test]
fn all_six_sync_benchmarks_emit_compilable_forbid_unsafe_anchor_rust() {
    let files = [
        "account_transfer.cir",
        "batch_barrier.cir",
        "config_cache.cir",
        "connection_pool.cir",
        "task_handoff.cir",
        "visit_counter.cir",
    ];
    let tmp_root = std::env::temp_dir().join("concir_v2_codegen_test");
    let _ = fs::remove_dir_all(&tmp_root);
    fs::create_dir_all(&tmp_root).expect("create temp dir");

    for file in files {
        let src_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("examples")
            .join(file);
        let src = fs::read_to_string(&src_path).expect("read example");
        let unit = parse_str(&src, FileId(0)).unwrap_or_else(|e| panic!("parse {file}: {e:?}"));
        let design = &unit.designs[0];
        let generated = emit_anchor_crate(design);

        let lib_src = &generated.files["src/lib.rs"];
        assert!(lib_src.contains("#![forbid(unsafe_code)]"));
        assert!(lib_src.contains("Guarded_"));
        assert!(lib_src.contains("@hole_begin("));
        assert!(generated.files.contains_key("src/domain.rs"));
        assert!(generated.files.contains_key("provenance_map.json"));

        let out_dir = tmp_root.join(&generated.crate_name);
        write_crate_to_dir(&generated, &out_dir).expect("write generated crate");

        let rlib_out = out_dir.join(format!("lib{}.rlib", generated.crate_name));
        let output = Command::new("rustc")
            .args([
                "--edition",
                "2024",
                "--crate-type",
                "lib",
                "--crate-name",
                &generated.crate_name,
                "-o",
            ])
            .arg(&rlib_out)
            .arg(out_dir.join("src/lib.rs"))
            .output()
            .expect("invoke rustc");
        assert!(
            output.status.success(),
            "generated crate for {file} failed rustc compilation!\nstderr:\n{}\n---lib.rs---\n{lib_src}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let _ = fs::remove_dir_all(&tmp_root);
}
