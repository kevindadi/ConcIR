use std::fs;
use std::path::Path;

use concir_core::loc::FileId;
use concir_dsl::parse_str;
use concir_passes::{emit_agent_prompt, write_prompt_artifacts, PROMPT_SCHEMA};

fn load_example(name: &str) -> concir_dialects::ConcUnit {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join(name);
    let src = fs::read_to_string(&path).expect("read example");
    parse_str(&src, FileId(0)).unwrap_or_else(|d| panic!("parse failed for {name}: {d:?}"))
}

#[test]
fn emits_structured_agent_prompt_for_all_benchmarks_and_async_pipeline() {
    let cases = [
        "account_transfer.cir",
        "batch_barrier.cir",
        "config_cache.cir",
        "connection_pool.cir",
        "task_handoff.cir",
        "visit_counter.cir",
        "async_pipeline.cir",
    ];
    for name in cases {
        let unit = load_example(name);
        let prompt = emit_agent_prompt(&unit, Some(&format!("examples/{name}")), Some("target/impl"))
            .unwrap_or_else(|e| panic!("emit_agent_prompt failed for {name}: {e}"));
        assert_eq!(prompt.schema, PROMPT_SCHEMA);
        assert!(!prompt.resources.is_empty());
        assert!(!prompt.tasks.is_empty());
        assert!(!prompt.obligations.is_empty());
        assert!(!prompt.safety_rules.is_empty());
        assert!(prompt
            .verification_commands
            .iter()
            .any(|c| c.contains("concir verify-refinement") && c.contains(name)));
        assert!(prompt.markdown.contains("# Implementation Contract:"));
        assert!(prompt.markdown.contains("#![forbid(unsafe_code)]"));
        assert!(!prompt.markdown.contains("TypeHole_"));

        if name == "account_transfer.cir" {
            assert!(prompt
                .lock_order
                .iter()
                .any(|e| e.outer == "acct_a" && e.inner == "acct_b"));
            assert!(prompt.markdown.contains("Acquire `acct_a` before `acct_b`"));
            assert!(prompt.markdown.contains("append-only audit log for account A"));
            assert!(prompt.glues.iter().any(|g| g.contains("acct_a.balance")));
        }
        if name == "async_pipeline.cir" {
            assert!(prompt.resources.iter().any(|r| r.is_async));
            assert!(prompt.tasks.iter().any(|t| t.is_async));
            assert!(prompt.functions.iter().any(|f| f.is_async));
        }
    }
}

#[test]
fn write_prompt_artifacts_supports_markdown_json_and_directory_outputs() {
    let unit = load_example("account_transfer.cir");
    let prompt = emit_agent_prompt(&unit, Some("examples/account_transfer.cir"), None).unwrap();

    let root = std::env::temp_dir().join(format!("concir_prompt_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);

    let md_path = root.join("prompt.md");
    let written_md = write_prompt_artifacts(&prompt, &md_path).unwrap();
    assert_eq!(written_md, vec![md_path.clone()]);
    assert!(fs::read_to_string(&md_path)
        .unwrap()
        .contains("AccountTransferImpl"));

    let json_path = root.join("prompt.json");
    let written_json = write_prompt_artifacts(&prompt, &json_path).unwrap();
    assert_eq!(written_json, vec![json_path.clone()]);
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(parsed["schema"], PROMPT_SCHEMA);

    let dir_path = root.join("bundle");
    let written_dir = write_prompt_artifacts(&prompt, &dir_path).unwrap();
    assert_eq!(
        written_dir,
        vec![dir_path.join("AGENT_PROMPT.md"), dir_path.join("contract.json")]
    );
    assert!(dir_path.join("AGENT_PROMPT.md").exists());
    assert!(dir_path.join("contract.json").exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn emit_agent_prompt_rejects_unit_without_design() {
    let unit = parse_str(
        "spec OnlySpec { state x: 0..=1 = 0 verify { deadlock_free } }",
        FileId(0),
    )
    .unwrap();
    assert!(emit_agent_prompt(&unit, None, None).is_err());
}

#[test]
fn prompt_handles_helper_locks_nested_opaque_case_insensitive_paths_and_spaces() {
    let src = r#"
design PromptBoundaries {
    mutex outer_lock {
        count: 0..=4 = 0
    }
    mutex inner_lock {
        v: 0..=4 = 0
        entries: [struct { payload: opaque("nested audit payload") }; 2]
    }
    fn update_inner() requires (outer_lock) {
        lock inner_lock {
            inner_lock.v = 1
        }
    }
    task task_worker {
        lock outer_lock {
            outer_lock.count = 1
            update_inner()
        }
    }
    verify {
        deadlock_free
    }
}
"#;
    let unit = parse_str(src, FileId(0)).expect("parse boundary design");
    let prompt = emit_agent_prompt(
        &unit,
        Some("path with spaces/spec.cir"),
        Some("my crate dir"),
    )
    .expect("emit prompt");

    assert!(
        prompt
            .lock_order
            .iter()
            .any(|e| e.outer == "outer_lock" && e.inner == "inner_lock"),
        "expected outer_lock -> inner_lock edge from helper requires_locks: {:?}",
        prompt.lock_order
    );
    let helper = prompt
        .functions
        .iter()
        .find(|f| f.name == "update_inner")
        .expect("missing helper function");
    assert!(helper.sync_actions.iter().any(|s| s == "lock(inner_lock)"));
    assert!(prompt.markdown.contains("- Sync actions: `lock(inner_lock)`"));

    assert!(
        prompt.markdown.contains("### `task_worker`"),
        "expected single task_ prefix in markdown heading"
    );
    assert!(
        !prompt.markdown.contains("### `task_task_worker`"),
        "task_ prefix must not be doubled"
    );

    let inner_res = prompt
        .resources
        .iter()
        .find(|r| r.name == "inner_lock")
        .expect("missing inner_lock resource");
    assert!(
        inner_res
            .opaque_fields
            .iter()
            .any(|note| note == "entries[].payload: nested audit payload"),
        "expected nested opaque note, got {:?}",
        inner_res.opaque_fields
    );
    assert!(prompt
        .markdown
        .contains("entries[].payload: nested audit payload"));

    assert!(prompt
        .verification_commands
        .iter()
        .any(|c| c.contains("--spec \"path with spaces/spec.cir\"")
            && c.contains("--crate-dir \"my crate dir\"")));

    let root = std::env::temp_dir().join(format!(
        "concir_prompt_boundaries_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);

    let upper_md = root.join("PROMPT.MD");
    assert_eq!(
        write_prompt_artifacts(&prompt, &upper_md).unwrap(),
        vec![upper_md.clone()]
    );
    assert!(upper_md.is_file());

    let upper_json = root.join("CONTRACT.JSON");
    assert_eq!(
        write_prompt_artifacts(&prompt, &upper_json).unwrap(),
        vec![upper_json.clone()]
    );
    assert!(upper_json.is_file());

    let dir_named_md = root.join("bundle.md");
    fs::create_dir_all(&dir_named_md).unwrap();
    assert_eq!(
        write_prompt_artifacts(&prompt, &dir_named_md).unwrap(),
        vec![
            dir_named_md.join("AGENT_PROMPT.md"),
            dir_named_md.join("contract.json")
        ]
    );
    assert!(dir_named_md.join("AGENT_PROMPT.md").is_file());
    assert!(dir_named_md.join("contract.json").is_file());

    let _ = fs::remove_dir_all(&root);
}
