use std::fs;
use std::path::Path;

use concir_core::interfaces::DialectVerifier;
use concir_core::loc::FileId;
use concir_dialects::diff_requirements;
use concir_dsl::{format_unit, from_json_ast, parse_str, to_json_ast};

const EXAMPLES: &[&str] = &[
    "account_transfer.cir",
    "batch_barrier.cir",
    "config_cache.cir",
    "connection_pool.cir",
    "task_handoff.cir",
    "visit_counter.cir",
    "audit_contract.cir",
    "async_pipeline.cir",
];

#[test]
fn all_v2_examples_parse_verify_format_and_json_roundtrip() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples");

    for (idx, file) in EXAMPLES.iter().enumerate() {
        let path = dir.join(file);
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()));
        let unit = parse_str(&src, FileId(idx as u32))
            .unwrap_or_else(|diags| panic!("parse failed for {file}: {diags:?}"));

        let diags = unit.verify_dialect();
        assert!(
            diags.is_empty(),
            "dialect verification failed for {file}: {diags:?}"
        );

        let formatted = format_unit(&unit);
        let reparsed = parse_str(&formatted, FileId(idx as u32)).unwrap_or_else(|diags| {
            panic!("re-parse after format failed for {file}: {diags:?}\n---formatted---\n{formatted}")
        });
        assert_eq!(
            unit.strip_spans(),
            reparsed.strip_spans(),
            "format round-trip AST mismatch for {file}\n---formatted---\n{formatted}"
        );

        let diff = diff_requirements(&unit, &reparsed);
        assert!(
            diff.preservation_safe,
            "format round-trip altered requirements for {file}: {diff:?}"
        );

        let json = to_json_ast(&unit).expect("serialize JSON AST");
        let from_json = from_json_ast(&json).expect("deserialize JSON AST");
        assert_eq!(unit, from_json, "JSON AST round-trip mismatch for {file}");
    }
}

#[test]
fn parser_rejects_legacy_json_with_actionable_hint() {
    let err = parse_str(r#"{"program": "legacy"}"#, FileId(0)).expect_err("should reject JSON");
    assert_eq!(err[0].code, "P000");
    assert!(err[0].fix_hint.is_some());
}

#[test]
fn req_annotations_survive_format_roundtrip_and_block_headers_avoid_struct_lit() {
    let src = r#"
spec Demo {
    state flag: Bool = false
    milestone done_evt
    role W {
        @req("R42") idle -> done when flag {
            emit done_evt
        }
    }
}

design DemoImpl refines Demo {
    mutex mtx {
        ready: Bool = false
    }
    task t {
        lock mtx {
            if mtx.ready {
                @req("R42")
                @hole act("perform step") {
                    mtx.ready = false
                } emit done_evt
            }
            while !mtx.ready {
                mtx.ready = true
            }
        }
    }
}
"#;
    let unit = parse_str(src, FileId(7)).expect("parse");
    assert!(unit.verify_dialect().is_empty());
    assert_eq!(unit.specs[0].roles[0].rules[0].loc.req_ids(), vec!["R42"]);

    let formatted = format_unit(&unit);
    let reparsed = parse_str(&formatted, FileId(7)).expect("reparse");
    assert_eq!(
        reparsed.specs[0].roles[0].rules[0].loc.req_ids(),
        vec!["R42"]
    );
    assert_eq!(unit.strip_spans(), reparsed.strip_spans());
}

#[test]
fn cir_benchmarks_are_compact_and_self_contained() {
    let examples_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples");
    let benchmarks = [
        "account_transfer.cir",
        "batch_barrier.cir",
        "config_cache.cir",
        "connection_pool.cir",
        "task_handoff.cir",
        "visit_counter.cir",
    ];

    let mut total_lines = 0usize;
    for f in benchmarks {
        let s = fs::read_to_string(examples_dir.join(f)).expect("read cir benchmark");
        let lines = s.lines().count();
        assert!(lines <= 90, "{f} exceeds 90 lines ({lines})");
        assert!(s.len() <= 2600, "{f} exceeds 2600 bytes ({})", s.len());
        total_lines += lines;
    }

    let avg_lines = total_lines as f64 / benchmarks.len() as f64;
    assert!(
        avg_lines < 75.0,
        "expected average .cir benchmark lines ({avg_lines:.1}) < 75"
    );
}
