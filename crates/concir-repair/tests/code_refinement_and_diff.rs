use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use concir_codegen::{emit_anchor_crate, write_crate_to_dir};
use concir_core::loc::FileId;
use concir_core::verdict::Verdict;
use concir_dialects::cs::ExitKind;
use concir_dsl::parse_str;
use concir_repair::{
    analyze_rust_crate, validate_rust_hole_patch, verify_code_refinement, FailureClass, RepairLoop,
};
use concir_smt::SolverKind;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn tmp_dir(tag: &str) -> PathBuf {
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("concir_m5_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn load_example(name: &str) -> concir_dialects::ConcUnit {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join(name);
    let src = fs::read_to_string(&path).unwrap();
    parse_str(&src, FileId(0)).unwrap_or_else(|d| panic!("parse failed for {name}: {d:?}"))
}

fn write_temp_crate(tag: &str, lib_rs: &str) -> PathBuf {
    let dir = tmp_dir(tag);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{tag}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), lib_rs).unwrap();
    dir
}

#[test]
fn track_b_stage4_all_six_benchmarks_pass_refinement_and_smt() {
    let benches = [
        "account_transfer.cir",
        "batch_barrier.cir",
        "config_cache.cir",
        "connection_pool.cir",
        "task_handoff.cir",
        "visit_counter.cir",
    ];
    let mut failures = Vec::new();
    for name in benches {
        let unit = load_example(name);
        let generated = emit_anchor_crate(&unit.designs[0]);
        let dir = tmp_dir(&name.replace('.', "_"));
        write_crate_to_dir(&generated, &dir).unwrap();

        let rep = verify_code_refinement(&unit, &dir, SolverKind::Auto)
            .unwrap_or_else(|e| panic!("{name} failed MIR refinement: {e}"));
        let _ = fs::remove_dir_all(&dir);

        if rep.overall != Verdict::Pass {
            failures.push(format!(
                "{name}: o1={} o3={} await={} toctou={}({:?}) bnd={} ref={:?} smt={:?} adv={:?}",
                rep.o1_ok,
                rep.o3_ok,
                rep.lock_across_await_ok,
                rep.toctou_ok,
                rep.facts.toctou_splits,
                rep.soundness_boundary.complete,
                rep.refinement.verdict,
                rep.domain_smt.overall,
                rep.advice.as_ref().map(|a| &a.failure_class),
            ));
        }
    }
    assert!(failures.is_empty(), "Stage 4 failures:\n{}", failures.join("\n"));
}

#[test]
fn adversarial_code_defect_suite_routes_all_fault_classes() {
    let unit = load_example("account_transfer.cir");
    let generated = emit_anchor_crate(&unit.designs[0]);
    let base_dir = tmp_dir("adv_base");
    write_crate_to_dir(&generated, &base_dir).unwrap();
    let base_lib = fs::read_to_string(base_dir.join("src/lib.rs")).unwrap();

    // 1. O1 hole purity violation
    let o1_dir = tmp_dir("adv_o1");
    write_crate_to_dir(&generated, &o1_dir).unwrap();
    let o1_lib = base_lib.replace(
        "// @hole_begin(apply_ab: debit A and credit B atomically)",
        "// @hole_begin(apply_ab: debit A and credit B atomically)\n            let _extra = shared.acct_a.lock();",
    );
    fs::write(o1_dir.join("src/lib.rs"), &o1_lib).unwrap();
    let rep = verify_code_refinement(&unit, &o1_dir, SolverKind::Auto).unwrap();
    assert!(!rep.o1_ok);
    let adv = rep.advice.expect("advice");
    assert_eq!(adv.failure_class, FailureClass::O1Purity);
    assert_eq!(adv.target_loop, RepairLoop::Loop1LocalCode);
    let _ = fs::remove_dir_all(&o1_dir);

    // 2. Frozen protocol tampering caught by validate_rust_hole_patch
    let tamper_dir = tmp_dir("adv_tamper");
    write_crate_to_dir(&generated, &tamper_dir).unwrap();
    let tampered = base_lib.replace(
        "let mut __g_acct_a = shared.acct_a.lock().unwrap();\n        {\n            let mut __g_acct_b = shared.acct_b.lock().unwrap();",
        "let mut __g_acct_a = shared.acct_a.lock().unwrap();\n        {\n            let mut __g_acct_b = shared.acct_b.lock().unwrap(); // tampered",
    );
    fs::write(tamper_dir.join("src/lib.rs"), &tampered).unwrap();
    let rep = validate_rust_hole_patch(&unit, &base_dir, &tamper_dir, "apply_ab", SolverKind::Auto).unwrap();
    assert!(matches!(rep.overall, Verdict::Fail { .. }));
    assert_eq!(rep.advice.unwrap().failure_class, FailureClass::RequirementWeakened);
    let _ = fs::remove_dir_all(&tamper_dir);

    // 3. O2 sync mismatch -> routed to Loop2DesignEscalation
    let handoff = load_example("task_handoff.cir");
    let h_gen = emit_anchor_crate(&handoff.designs[0]);
    let o2_dir = tmp_dir("adv_o2");
    write_crate_to_dir(&h_gen, &o2_dir).unwrap();
    let h_lib = fs::read_to_string(o2_dir.join("src/lib.rs")).unwrap();
    let broken_h = h_lib.replace("let _ = shared.jobs_tx.send(1);", "");
    fs::write(o2_dir.join("src/lib.rs"), &broken_h).unwrap();
    let rep = verify_code_refinement(&handoff, &o2_dir, SolverKind::Auto).unwrap();
    assert!(!matches!(rep.refinement.verdict, Verdict::Pass));
    let adv = rep.advice.expect("advice");
    assert_eq!(adv.target_loop, RepairLoop::Loop2DesignEscalation);
    let _ = fs::remove_dir_all(&o2_dir);

    // 4. O3 unguarded shared field mutation
    let o3_dir = write_temp_crate(
        "adv_o3",
        r#"
#![forbid(unsafe_code)]
pub struct Shared { pub raw_count: std::cell::Cell<i64> }
pub fn bump(shared: &Shared) { shared.raw_count.set(1); }
"#,
    );
    let rep = analyze_rust_crate(&o3_dir, None, false, SolverKind::Auto).unwrap();
    assert_eq!(rep.advice.unwrap().failure_class, FailureClass::O3DataGuard);
    let _ = fs::remove_dir_all(&o3_dir);

    // 5. lock_across_await
    let await_dir = write_temp_crate(
        "adv_await",
        r#"
#![forbid(unsafe_code)]
pub struct Guarded_s { pub v: i64 }
pub struct Shared { pub s: std::sync::Mutex<Guarded_s> }
pub async fn hold(shared: std::sync::Arc<Shared>) {
    let g = shared.s.lock().unwrap();
    let _ = g.v;
    async {}.await;
    drop(g);
}
"#,
    );
    let rep = analyze_rust_crate(&await_dir, None, false, SolverKind::Auto).unwrap();
    assert_eq!(rep.advice.unwrap().failure_class, FailureClass::LockAcrossAwait);
    let _ = fs::remove_dir_all(&await_dir);

    // 6. TOCTOU split
    let toctou_dir = write_temp_crate(
        "adv_toctou",
        r#"
#![forbid(unsafe_code)]
pub struct Guarded_p { pub bal: i64 }
pub struct Shared { pub p: std::sync::Mutex<Guarded_p> }
pub fn spend(shared: std::sync::Arc<Shared>) {
    let ok = { let g = shared.p.lock().unwrap(); g.bal >= 1 };
    if ok {
        let mut g2 = shared.p.lock().unwrap();
        g2.bal = g2.bal - 1;
    }
}
"#,
    );
    let rep = analyze_rust_crate(&toctou_dir, None, false, SolverKind::Auto).unwrap();
    assert_eq!(rep.advice.unwrap().failure_class, FailureClass::ToctouSplit);
    let _ = fs::remove_dir_all(&toctou_dir);

    // 7. SoundnessBoundaryIncomplete (`unsafe` + dynamic lock collection) -> NEVER Pass!
    let unsafe_dir = write_temp_crate(
        "adv_unsafe",
        r#"
pub struct Pool { pub locks: Vec<std::sync::Mutex<i64>> }
pub fn deref(p: *const i64) -> i64 { unsafe { *p } }
"#,
    );
    let rep = analyze_rust_crate(&unsafe_dir, None, false, SolverKind::Auto).unwrap();
    assert!(!rep.soundness_boundary.complete);
    assert!(matches!(rep.overall, Verdict::Unknown { .. }));
    assert_eq!(
        rep.advice.unwrap().failure_class,
        FailureClass::SoundnessBoundaryIncomplete
    );
    let _ = fs::remove_dir_all(&unsafe_dir);

    // 8. Normal domain violation, pruned unwind/`?` paths, and Init caught by Z3 SMT
    let contract = parse_str(
        r#"
verify VaultContract {
    conserves sum_ok on (vault): vault.a + vault.b == pre(vault.a) + pre(vault.b)
    bounds non_neg on vault: vault.a >= 0
}
"#,
        FileId(1),
    )
    .unwrap();

    // 8a. Normal-exit conservation failure
    let normal_dir = write_temp_crate(
        "adv_normal_domain",
        r#"
#![forbid(unsafe_code)]
pub struct Guarded_vault { pub a: i64, pub b: i64 }
pub struct Shared { pub vault: std::sync::Mutex<Guarded_vault> }
impl Shared {
    pub fn new() -> Self { Self { vault: std::sync::Mutex::new(Guarded_vault { a: 5, b: 5 }) } }
}
pub fn transfer(shared: std::sync::Arc<Shared>) {
    let mut g = shared.vault.lock().unwrap();
    if g.a > 0 {
        g.a = g.a - 1;
    }
}
"#,
    );
    let rep = analyze_rust_crate(&normal_dir, Some(&contract), true, SolverKind::Auto).unwrap();
    assert!(matches!(rep.overall, Verdict::Fail { .. }), "expected Normal exit fail: {rep:?}");
    assert_eq!(
        rep.advice.unwrap().failure_class,
        FailureClass::DomainInvariantFail(ExitKind::Normal)
    );
    let _ = fs::remove_dir_all(&normal_dir);

    // 8b. Excluded panic/unwind (`assert!`) and `?` (`EarlyReturnErr`) paths do not fail when
    // the normal path preserves the invariant.
    let excluded_dir = write_temp_crate(
        "adv_excluded_unwind_err",
        r#"
#![forbid(unsafe_code)]
pub struct Guarded_vault { pub a: i64, pub b: i64 }
pub struct Shared { pub vault: std::sync::Mutex<Guarded_vault> }
impl Shared {
    pub fn new() -> Self { Self { vault: std::sync::Mutex::new(Guarded_vault { a: 5, b: 5 }) } }
}
pub fn transfer_assert(shared: std::sync::Arc<Shared>) {
    let mut g = shared.vault.lock().unwrap();
    g.a = g.a - 1;
    assert!(g.a >= 0);
    g.b = g.b + 1;
}
pub fn transfer_try(shared: std::sync::Arc<Shared>) -> Result<(), ()> {
    let mut g = shared.vault.lock().unwrap();
    if g.a > 0 && g.b < 100 {
        g.a = g.a - 1;
        let _ = Err::<(), ()>(())?;
        g.b = g.b + 1;
    }
    Ok(())
}
"#,
    );
    let rep = analyze_rust_crate(&excluded_dir, Some(&contract), true, SolverKind::Auto).unwrap();
    assert!(
        matches!(rep.overall, Verdict::Pass),
        "expected Pass when unwind and `?` error-return paths are excluded: {rep:?}"
    );
    let _ = fs::remove_dir_all(&excluded_dir);

    // 8c. Init constructor failure
    let init_dir = write_temp_crate(
        "adv_init",
        r#"
#![forbid(unsafe_code)]
pub struct Guarded_vault { pub a: i64, pub b: i64 }
pub struct Shared { pub vault: std::sync::Mutex<Guarded_vault> }
impl Shared {
    pub fn new() -> Self { Self { vault: std::sync::Mutex::new(Guarded_vault { a: -5, b: 5 }) } }
}
pub fn noop(_shared: std::sync::Arc<Shared>) {}
"#,
    );
    let rep = analyze_rust_crate(&init_dir, Some(&contract), true, SolverKind::Auto).unwrap();
    assert!(matches!(rep.overall, Verdict::Fail { .. }), "expected Init fail: {rep:?}");
    assert_eq!(
        rep.advice.unwrap().failure_class,
        FailureClass::DomainInvariantFail(ExitKind::Init)
    );
    let _ = fs::remove_dir_all(&init_dir);

    let _ = fs::remove_dir_all(&base_dir);
}

#[test]
fn four_way_differential_execution_matches_spec_and_design() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "account_transfer.cir",
            r#"
fn main() {
    let shared = std::sync::Arc::new(anchor_mod::Shared::new());
    anchor_mod::task_main(std::sync::Arc::clone(&shared));
    let a = shared.acct_a.lock().unwrap().balance;
    let b = shared.acct_b.lock().unwrap().balance;
    assert_eq!(a + b, 10, "conservation violated");
    assert!((0..=10).contains(&a) && (0..=10).contains(&b));
}
"#,
            "account_transfer",
        ),
        (
            "batch_barrier.cir",
            r#"
fn main() {
    let shared = std::sync::Arc::new(anchor_mod::Shared::new());
    anchor_mod::task_main(std::sync::Arc::clone(&shared));
    let g = shared.barrier.lock().unwrap();
    assert_eq!(g.arrived, 2);
    assert_eq!(g.phase, 1);
}
"#,
            "batch_barrier",
        ),
        (
            "task_handoff.cir",
            r#"
fn main() {
    let shared = std::sync::Arc::new(anchor_mod::Shared::new());
    anchor_mod::task_main(std::sync::Arc::clone(&shared));
    let g = shared.ledger.lock().unwrap();
    assert_eq!(g.produced, 1);
    assert_eq!(g.consumed, 1);
}
"#,
            "task_handoff",
        ),
    ];

    for (file, driver, tag) in cases {
        let unit = load_example(file);
        let generated = emit_anchor_crate(&unit.designs[0]);
        let dir = tmp_dir(&format!("diff_{tag}"));
        write_crate_to_dir(&generated, &dir).unwrap();
        let lib = fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        let combined = format!("pub mod anchor_mod {{\n{lib}\n}}\n{driver}\n");
        let main_rs = dir.join("runner.rs");
        let exe_path = dir.join("runner.exe");
        // Put optional domain module in scope when needed.
        let src_with_dom = if dir.join("src/domain.rs").exists() {
            let dom = fs::read_to_string(dir.join("src/domain.rs")).unwrap();
            combined.replace("pub mod domain;", &format!("pub mod domain {{\n{dom}\n}}"))
        } else {
            combined
        };
        fs::write(&main_rs, src_with_dom).unwrap();

        let compile = Command::new("rustc")
            .args(["--edition", "2024", "-A", "warnings"])
            .arg(&main_rs)
            .arg("-o")
            .arg(&exe_path)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "{tag} compile failed:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );

        let run = Command::new(&exe_path).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            run.status.success(),
            "{tag} runtime differential assertion failed:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}
