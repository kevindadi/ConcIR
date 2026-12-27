use std::fs;
use std::path::Path;

use concir_core::interfaces::DialectVerifier;
use concir_core::loc::FileId;
use concir_core::verdict::Verdict;
use concir_dialects::cs::ExitKind;
use concir_dsl::parse_str;
use concir_passes::extract_design_cs;
use concir_smt::{verify_domain_invariants, SolverKind};

fn load_cir(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join(name);
    fs::read_to_string(&path).expect("read example")
}

#[test]
fn z3_proves_account_transfer_and_catches_conservation_and_init_bugs() {
    let src = load_cir("account_transfer.cir");
    let unit = parse_str(&src, FileId(0)).expect("parse");
    let cs = extract_design_cs(&unit.designs[0]);
    assert!(cs.verify_dialect().is_empty());

    let rep = verify_domain_invariants(&cs, &unit.designs[0].verifies, SolverKind::Z3);
    assert_eq!(rep.solver_used, "z3", "z3 should be installed on PATH: {rep:?}");
    assert_eq!(rep.overall, Verdict::Pass, "expected PASS on account_transfer: {rep:?}");
    assert!(rep.rows.iter().any(|r| r.exit_kind == ExitKind::Init));
    assert!(rep.rows.iter().any(|r| r.rule_kind == "conserves"));

    // Mutate apply_ab to debit 2 and credit 1 -> Z3 must find a conservation counterexample!
    let bad_cons_src = src.replace(
        "acct_a.balance = acct_a.balance - 1\n                        acct_b.balance = acct_b.balance + 1",
        "acct_a.balance = acct_a.balance - 2\n                        acct_b.balance = acct_b.balance + 1",
    );
    let bad_cons = parse_str(&bad_cons_src, FileId(1)).expect("parse bad_cons");
    let bad_cs = extract_design_cs(&bad_cons.designs[0]);
    let bad_rep = verify_domain_invariants(&bad_cs, &bad_cons.designs[0].verifies, SolverKind::Z3);
    assert!(matches!(bad_rep.overall, Verdict::Fail { .. }), "{bad_rep:?}");
    assert!(bad_rep
        .rows
        .iter()
        .any(|r| r.rule_kind == "conserves" && matches!(r.verdict, Verdict::Fail { .. }) && r.model.is_some()));

    // Mutate initial balance of acct_a to -1 -> Init base case must FAIL!
    let bad_init_src = src.replace("balance: 0..=10 = 5", "balance: 0..=10 = -1");
    let bad_init = parse_str(&bad_init_src, FileId(2)).expect("parse bad_init");
    let bad_init_cs = extract_design_cs(&bad_init.designs[0]);
    let init_rep = verify_domain_invariants(&bad_init_cs, &bad_init.designs[0].verifies, SolverKind::Z3);
    assert!(matches!(init_rep.overall, Verdict::Fail { .. }), "{init_rep:?}");
    assert!(init_rep
        .rows
        .iter()
        .any(|r| r.exit_kind == ExitKind::Init && matches!(r.verdict, Verdict::Fail { .. })));
}

#[test]
fn z3_checks_batch_barrier_phase_monotonicity() {
    let src = load_cir("batch_barrier.cir");
    let unit = parse_str(&src, FileId(0)).expect("parse");
    let cs = extract_design_cs(&unit.designs[0]);
    let rep = verify_domain_invariants(&cs, &unit.designs[0].verifies, SolverKind::Z3);
    assert_eq!(rep.solver_used, "z3");
    let mono_rows: Vec<_> = rep.rows.iter().filter(|r| r.rule_kind == "monotonic").collect();
    assert!(!mono_rows.is_empty());
    assert!(
        mono_rows.iter().all(|r| r.verdict == Verdict::Pass),
        "expected phase_mono PASS: {mono_rows:?}"
    );
}
