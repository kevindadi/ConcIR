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
        assert!(!generated.files["Cargo.toml"].contains("tokio"));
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

#[test]
fn async_pipeline_emits_compilable_tokio_crate() {
    let src_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join("async_pipeline.cir");
    let src = fs::read_to_string(&src_path).expect("read async_pipeline.cir");
    let unit = parse_str(&src, FileId(0)).expect("parse async_pipeline.cir");
    let generated = emit_anchor_crate(&unit.designs[0]);

    let cargo_toml = &generated.files["Cargo.toml"];
    let lib_src = &generated.files["src/lib.rs"];
    assert!(cargo_toml.contains("tokio = { version = \"1\", features = [\"full\"] }"));
    assert!(lib_src.contains("#![forbid(unsafe_code)]"));
    assert!(lib_src.contains("tokio::sync::Mutex"));
    assert!(lib_src.contains("pub async fn task_worker"));
    assert!(lib_src.contains("pub async fn fn_flush_remote"));
    assert!(lib_src.contains(".await"));

    let out_dir = std::env::temp_dir().join("concir_v2_codegen_tokio_async_pipeline");
    let _ = fs::remove_dir_all(&out_dir);
    write_crate_to_dir(&generated, &out_dir).expect("write generated crate");

    let output = Command::new("cargo")
        .args(["check", "--offline", "--manifest-path"])
        .arg(out_dir.join("Cargo.toml"))
        .output()
        .expect("invoke cargo check --offline");
    let _ = fs::remove_dir_all(&out_dir);
    assert!(
        output.status.success(),
        "generated tokio crate for async_pipeline.cir failed cargo check --offline!\nstderr:\n{}\n---lib.rs---\n{lib_src}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn blocking_multi_arm_select_emits_compilable_tokio_select() {
    let src = r#"
design MultiSelect {
    mutex state {
        last: 0..=10 = 0
    }
    channel ch1: 0..=10[2]
    channel ch2: 0..=10[2]

    task consumer {
        select {
            recv ch1 -> a => {
                lock state {
                    state.last = a
                }
            }
            recv ch2 -> b => {
                lock state {
                    state.last = b
                }
            }
        }
    }

    entry main {
        let h = spawn consumer()
        join h
    }
}
"#;
    let unit = parse_str(src, FileId(0)).expect("parse MultiSelect");
    let generated = emit_anchor_crate(&unit.designs[0]);

    let cargo_toml = &generated.files["Cargo.toml"];
    let lib_src = &generated.files["src/lib.rs"];
    assert!(cargo_toml.contains("tokio = { version = \"1\", features = [\"full\"] }"));
    assert!(lib_src.contains("tokio::select!"));

    let out_dir = std::env::temp_dir().join("concir_v2_codegen_tokio_multi_select");
    let _ = fs::remove_dir_all(&out_dir);
    write_crate_to_dir(&generated, &out_dir).expect("write generated crate");

    let output = Command::new("cargo")
        .args(["check", "--offline", "--manifest-path"])
        .arg(out_dir.join("Cargo.toml"))
        .output()
        .expect("invoke cargo check --offline");
    let _ = fs::remove_dir_all(&out_dir);
    assert!(
        output.status.success(),
        "generated tokio crate for MultiSelect failed cargo check --offline!\nstderr:\n{}\n---lib.rs---\n{lib_src}",
        String::from_utf8_lossy(&output.stderr)
    );
}
