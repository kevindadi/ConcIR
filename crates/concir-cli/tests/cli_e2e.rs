use std::fs;
use std::path::Path;
use std::process::Command;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_concir")
}

fn example_path(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join(name)
        .to_string_lossy()
        .to_string()
}

#[test]
fn cli_v2_end_to_end_commands() {
    let at = example_path("account_transfer.cir");

    // 1. check -> 0
    let out = Command::new(bin_path()).args(["check", &at]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));

    // 2. fmt -> 0
    let out = Command::new(bin_path()).args(["fmt", &at]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("design AccountTransferImpl"));

    // 3. export-pn --format pnml -> 0
    let out = Command::new(bin_path())
        .args(["export-pn", &at, "--format", "pnml", "--profile", "pt"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("<pnml"));

    // 4. verify-design (N_req + N_design + refinement + Z3 SMT) -> 0
    let out = Command::new(bin_path())
        .args(["verify-design", &at, "--solver", "z3"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["overall"]["status"], "pass");
    assert_eq!(json["domain_smt"]["solver_used"], "z3");

    // 5. repair-auto on ABBA buggy temp file -> 0 (fixed!)
    let tmp = std::env::temp_dir().join("concir_cli_v2_e2e");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let clean = fs::read_to_string(&at).unwrap();
    let buggy = clean.replace(
        "task worker_ba[bound = 2] {\n        lock acct_a {\n            lock acct_b {",
        "task worker_ba[bound = 2] {\n        lock acct_b {\n            lock acct_a {",
    );
    let buggy_path = tmp.join("buggy.cir");
    fs::write(&buggy_path, &buggy).unwrap();
    let out = Command::new(bin_path())
        .args(["repair-auto", buggy_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
    let rep_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rep_json["status"], "fixed");
    assert_eq!(rep_json["preservation_safe"], true);

    // 6. diff-requirements rejecting dropped invariant -> 1
    let weakened_path = tmp.join("weakened.cir");
    fs::write(
        &weakened_path,
        clean.replace("invariant total_sum: a + b == 10", ""),
    )
    .unwrap();
    let out = Command::new(bin_path())
        .args([
            "diff-requirements",
            &at,
            weakened_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));

    // 7. prompt -> 0 (JSON contract + directory bundle)
    let prompt_json_out = Command::new(bin_path())
        .args(["prompt", &at, "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(
        prompt_json_out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&prompt_json_out.stderr)
    );
    let prompt_json: serde_json::Value = serde_json::from_slice(&prompt_json_out.stdout).unwrap();
    assert_eq!(prompt_json["schema"], "concir-agent-prompt/1");
    assert!(prompt_json["lock_order"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["outer"] == "acct_a" && e["inner"] == "acct_b"));

    let prompt_dir = tmp.join("prompt_bundle");
    let out = Command::new(bin_path())
        .args(["prompt", &at, "--out", prompt_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(prompt_dir.join("AGENT_PROMPT.md").exists());
    assert!(prompt_dir.join("contract.json").exists());

    // 8. lower -> 0
    let out = Command::new(bin_path())
        .args(["lower", &at, "--target", "all"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let low_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(low_json["schema"], "concir-ir/2");
    assert!(low_json["pn_req"].is_object());
    assert!(low_json["pn_design"].is_object());
    assert!(low_json["cs"].is_object());

    // 9. verify-refinement on handwritten benchmark crate -> 0
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("benchmarks")
        .join("code_to_net")
        .join("account_transfer");
    let out = Command::new(bin_path())
        .args([
            "verify-refinement",
            "--spec",
            &at,
            "--crate-dir",
            fixture_dir.to_str().unwrap(),
            "--solver",
            "z3",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let vr_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(vr_json["overall"]["status"], "pass");
    assert_eq!(vr_json["o1_ok"], true);
    assert_eq!(vr_json["o3_ok"], true);

    // 10. analyze-crate on defective O3 crate -> 1
    let o3_dir = tmp.join("bad_o3_crate");
    fs::create_dir_all(o3_dir.join("src")).unwrap();
    fs::write(
        o3_dir.join("Cargo.toml"),
        "[package]\nname = \"bad_o3\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        o3_dir.join("src/lib.rs"),
        "#![forbid(unsafe_code)]\npub struct Shared { pub raw: std::cell::Cell<i64> }\npub fn bump(s: &Shared) { s.raw.set(1); }\n",
    )
    .unwrap();
    let out = Command::new(bin_path())
        .args(["analyze-crate", o3_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stdout));
    let report_path = tmp.join("bad_o3_report.json");
    fs::write(&report_path, &out.stdout).unwrap();

    // 11. advise (json and markdown) -> 0
    let out = Command::new(bin_path())
        .args([
            "advise",
            report_path.to_str().unwrap(),
            "--baseline",
            &at,
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let adv_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(adv_json["schema"], "concir-repair-advice/2");
    assert_eq!(adv_json["failure_class"]["kind"], "o3_data_guard");

    let out = Command::new(bin_path())
        .args([
            "advise",
            report_path.to_str().unwrap(),
            "--baseline",
            &at,
            "--format",
            "markdown",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("## Repair Advice"));

    // 12. analyze-crate on unsafe crate -> 3 (UNKNOWN)
    let unsafe_dir = tmp.join("unsafe_crate");
    fs::create_dir_all(unsafe_dir.join("src")).unwrap();
    fs::write(
        unsafe_dir.join("Cargo.toml"),
        "[package]\nname = \"unsafe_c\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        unsafe_dir.join("src/lib.rs"),
        "pub fn peek(p: *const i64) -> i64 { unsafe { *p } }\n",
    )
    .unwrap();
    let out = Command::new(bin_path())
        .args(["analyze-crate", unsafe_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", String::from_utf8_lossy(&out.stdout));

    // 13. mcp-schema -> 0 with 17 tools
    let out = Command::new(bin_path()).args(["mcp-schema"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let mcp: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(mcp["schema"], "concir-mcp-manifest/2");
    assert_eq!(mcp["tools"].as_array().unwrap().len(), 17);

    // 14. export-pn across external UniPN codecs + metadata + invalid format error
    for fmt in ["tina", "romeo", "tapaal", "oris"] {
        let out = Command::new(bin_path())
            .args(["export-pn", &at, "--format", fmt])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "format={fmt}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.stdout.is_empty(), "empty output for format={fmt}");
    }
    let out = Command::new(bin_path())
        .args(["export-pn", &at, "--format", "lola", "--with-meta"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let lola_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(lola_json["format"], "lola");
    assert!(lola_json["id_map"].is_object());
    assert!(lola_json["degradations"].is_object());

    let out = Command::new(bin_path())
        .args(["export-pn", &at, "--format", "unknown_fmt"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));

    // 15. analyze-pn --mode all -> 0 (auto selects BuiltinHigherOrderBackend + joint timed-higher-order + POR + reduce)
    let out = Command::new(bin_path())
        .args(["analyze-pn", &at, "--mode", "all"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let apn_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(apn_json["invariants"]["p_semiflows"].is_array());
    assert!(apn_json["timed"].is_object());
    assert_eq!(apn_json["backend"]["backend"], "unipn-builtin-higher-order");
    assert_eq!(apn_json["backend_selected"], "unipn-builtin-higher-order");
    assert_eq!(apn_json["por"]["complete"], true);
    assert_eq!(apn_json["por"]["verdict"]["status"], "pass");
    assert!(apn_json["reduce"].is_object());

    for extra_mode in ["timed-higher-order", "por", "reduce"] {
        let out = Command::new(bin_path())
            .args(["analyze-pn", &at, "--mode", extra_mode])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "mode={extra_mode}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // verify-req --por and verify-design --por --solver z3 -> 0
    let out = Command::new(bin_path())
        .args(["verify-req", &at, "--por"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));

    let out = Command::new(bin_path())
        .args(["verify-design", &at, "--por", "--solver", "z3"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
    let vd_por: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(vd_por["overall"]["status"], "pass");

    // 16. export-pn --format unipn-json emits unipn-model/3 envelope
    let out = Command::new(bin_path())
        .args(["export-pn", &at, "--format", "unipn-json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let model_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(model_json["schema"], "unipn-model/3");
    assert!(model_json["model"]["net"].is_object());

    // 17. --format sarif produces valid SARIF 2.1.0 across verification commands
    let out = Command::new(bin_path())
        .args(["verify-design", &at, "--solver", "z3", "--format", "sarif"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    let vd_sarif: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(vd_sarif["version"], "2.1.0");
    assert_eq!(vd_sarif["runs"][0]["tool"]["driver"]["name"], "concir");

    let out = Command::new(bin_path())
        .args(["analyze-crate", o3_dir.to_str().unwrap(), "--format", "sarif"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));
    let o3_sarif: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(o3_sarif["version"], "2.1.0");
    assert!(o3_sarif["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["level"] == "error"));

    let out = Command::new(bin_path())
        .args(["analyze-crate", unsafe_dir.to_str().unwrap(), "--format", "sarif"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", String::from_utf8_lossy(&out.stderr));
    let unk_sarif: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(unk_sarif["version"], "2.1.0");
    assert!(unk_sarif["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["level"] == "warning" && r["properties"]["soundness_boundary"].is_object()));

    let out = Command::new(bin_path())
        .args([
            "analyze-pn",
            &at,
            "--mode",
            "backend",
            "--backend",
            "lpn",
            "--format",
            "sarif",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", String::from_utf8_lossy(&out.stderr));
    let apn_sarif: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(apn_sarif["version"], "2.1.0");
    assert!(apn_sarif["runs"][0]["properties"]["degradations"].is_object());

    let out = Command::new(bin_path())
        .args([
            "analyze-pn",
            buggy_path.to_str().unwrap(),
            "--mode",
            "por",
            "--format",
            "sarif",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let buggy_por_sarif: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(buggy_por_sarif["version"], "2.1.0");
    assert!(buggy_por_sarif["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["ruleId"] == "concir/protocol" && r["level"] == "error"));

    let _ = fs::remove_dir_all(&tmp);
}
