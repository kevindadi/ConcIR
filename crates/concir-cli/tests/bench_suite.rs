use std::process::Command;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_concir")
}

#[test]
fn bench_suite_matches_all_req_and_code_correspondence_cases() {
    let out = Command::new(bin_path())
        .args(["bench", "--suite", "all", "--format", "json", "--solver", "z3"])
        .output()
        .expect("run concir bench");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout:\n{stdout}\nstderr:\n{stderr}");

    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("parse bench JSON");
    assert_eq!(report["schema"], "concir-bench/1");
    assert_eq!(report["all_matched"], true, "{stdout}");
    let req_cases = report["req_to_net"].as_array().expect("req_to_net array");
    let code_cases = report["code_to_net"].as_array().expect("code_to_net array");
    assert_eq!(req_cases.len(), 11);
    assert_eq!(code_cases.len(), 14);
    assert_eq!(report["total_cases"], 25);
    assert_eq!(report["matched_cases"], 25);

    for case in req_cases.iter().chain(code_cases.iter()) {
        assert_eq!(
            case["matched"], true,
            "benchmark case '{}' diverged: {case}",
            case["id"]
        );
    }

    let md = Command::new(bin_path())
        .args(["bench", "--suite", "req", "--format", "markdown"])
        .output()
        .expect("run concir bench markdown");
    assert_eq!(md.status.code(), Some(0));
    let md_text = String::from_utf8_lossy(&md.stdout);
    assert!(md_text.contains("## Suite 1: Requirement -> Net"));
    assert!(md_text.contains("timed_watchdog"));
}
