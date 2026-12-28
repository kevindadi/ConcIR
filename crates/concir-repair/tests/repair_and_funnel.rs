use std::fs;
use std::path::Path;

use concir_core::interfaces::DialectVerifier;
use concir_core::loc::{FileId, Location};
use concir_core::verdict::Verdict;
use concir_dialects::cs::ExitKind;
use concir_dialects::diff_requirements;
use concir_dsl::{format_unit, parse_str};
use concir_passes::lower_design_to_pn;
use concir_pn::{explore_pn, ExplorationBounds};
use concir_repair::{
    advise_from_smt_failure, detect_lock_order_cycles, repair_lock_order, AutoRepairOutcome,
    FailureClass, GateDecision, RepairSession,
};

fn load_account_transfer() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join("account_transfer.cir");
    fs::read_to_string(&path).expect("read account_transfer.cir")
}

fn buggy_abba_source() -> String {
    let clean = load_account_transfer();
    // Flip lock order inside worker_ba ONLY: acct_a -> acct_b becomes acct_b -> acct_a.
    let marker = "task worker_ba[bound = 2] {\n        lock acct_a {\n            lock acct_b {";
    let replacement = "task worker_ba[bound = 2] {\n        lock acct_b {\n            lock acct_a {";
    assert!(clean.contains(marker), "expected worker_ba pattern in account_transfer.cir");
    clean.replace(marker, replacement)
}

#[test]
fn loop0_deterministic_lock_order_repair_fixes_abba_and_preserves_requirements() {
    let buggy_src = buggy_abba_source();
    let buggy = parse_str(&buggy_src, FileId(0)).expect("parse buggy");

    // Confirm ABBA cycle exists AND Petri-net explorer detects real deadlock.
    let (_, cycles) = detect_lock_order_cycles(&buggy);
    assert!(!cycles.is_empty(), "expected ABBA lock-order cycle");
    let pn_buggy = lower_design_to_pn(&buggy.designs[0], Some(&buggy.specs[0])).expect("lower buggy");
    let g_buggy = explore_pn(&pn_buggy, ExplorationBounds::default());
    assert!(
        !g_buggy.deadlock_states.is_empty(),
        "expected reachable deadlock on ABBA buggy account_transfer"
    );

    // Run Loop 0 deterministic zero-token repair.
    let outcome = repair_lock_order(&buggy, ExplorationBounds::default());
    match outcome {
        AutoRepairOutcome::Fixed {
            patched,
            patch_artifact,
            preservation_safe,
        } => {
            assert!(preservation_safe);
            assert!(patched.verify_dialect().is_empty());
            assert!(diff_requirements(&buggy, &patched).preservation_safe);
            assert!(patch_artifact.cir_diff.contains("-        lock acct_b {"));
            assert!(patch_artifact.cir_diff.contains("+        lock acct_a {"));

            let (_, after_cycles) = detect_lock_order_cycles(&patched);
            assert!(after_cycles.is_empty(), "cycles must be eliminated");
        }
        other => panic!("expected AutoRepairOutcome::Fixed, got {other:?}"),
    }
}

#[test]
fn four_gate_funnel_blocks_cheating_weakening_vacuity_frozen_and_oscillation() {
    let buggy_src = buggy_abba_source();
    let buggy = parse_str(&buggy_src, FileId(0)).expect("parse buggy");
    let clean_src = load_account_transfer();

    let mut session = RepairSession::new(buggy.clone(), ["worker_ab".into()], ExplorationBounds::default());

    // 1. Candidate deletes invariant -> Gate 1 rejects (dropped requirement).
    let dropped_inv = clean_src.replace("invariant total_sum: a + b == 10", "");
    match session.evaluate_candidate(&dropped_inv) {
        GateDecision::Rejected { failed_gate, advice, .. } => {
            assert_eq!(failed_gate, "gate1_requirement_preservation");
            assert_eq!(advice.failure_class, FailureClass::RequirementWeakened);
        }
        other => panic!("expected Gate 1 rejection for dropped invariant, got {other:?}"),
    }

    // 2. Candidate weakens invariant -> Gate 1 rejects (weakened requirement).
    let weakened_inv = clean_src.replace("invariant total_sum: a + b == 10", "invariant total_sum: a + b >= 0");
    match session.evaluate_candidate(&weakened_inv) {
        GateDecision::Rejected { failed_gate, advice, .. } => {
            assert_eq!(failed_gate, "gate1_requirement_preservation");
            assert_eq!(advice.failure_class, FailureClass::RequirementWeakened);
        }
        other => panic!("expected Gate 1 rejection for weakened invariant, got {other:?}"),
    }

    // 3. Candidate modifies frozen task `worker_ab` -> Gate 1 frozen scope rejects.
    let touched_frozen = clean_src.replace(
        "task worker_ab[bound = 2] {\n        lock acct_a {\n            lock acct_b {",
        "task worker_ab[bound = 2] {\n        lock acct_b {\n            lock acct_a {",
    );
    match session.evaluate_candidate(&touched_frozen) {
        GateDecision::Rejected { failed_gate, .. } => {
            assert_eq!(failed_gate, "gate1_frozen_scope");
        }
        other => panic!("expected Gate 1 frozen_scope rejection, got {other:?}"),
    }

    // 4. Candidate repeats baseline with only comment/whitespace edits -> Gate 2 anti-oscillation blocks.
    let reformatted_buggy = format!("// sneaky comment\n{}", format_unit(&buggy));
    match session.evaluate_candidate(&reformatted_buggy) {
        GateDecision::Rejected { failed_gate, advice, .. } => {
            assert_eq!(failed_gate, "gate2_anti_oscillation");
            assert_eq!(advice.failure_class, FailureClass::OscillationDetected);
        }
        other => panic!("expected Gate 2 oscillation rejection, got {other:?}"),
    }

    // 5. Candidate drops `emit transfer_ba` to avoid deadlock vacuously -> Gate 3 rejects.
    let vacuous = clean_src.replace("} emit transfer_ba", "}");
    match session.evaluate_candidate(&vacuous) {
        GateDecision::Rejected { failed_gate, advice, .. } => {
            assert_eq!(failed_gate, "gate3_refinement_and_verification");
            assert_eq!(advice.failure_class, FailureClass::RefinementMissingMilestone);
        }
        other => panic!("expected Gate 3 rejection for missing milestone, got {other:?}"),
    }

    // 6. Valid fix (worker_ba canonicalized, worker_ab untouched, all reqs intact) -> Accepted!
    match session.evaluate_candidate(&clean_src) {
        GateDecision::Accepted { score, cir_diff, .. } => {
            assert!(score.preservation_intact);
            assert!(score.boundary_complete);
            assert!(score.refinement_passed);
            assert!(!cir_diff.is_empty());
        }
        other => panic!("expected GateDecision::Accepted for valid fix, got {other:?}"),
    }

    // Ensure verdict serialization sanity on SMT RepairAdvice markdown prompt.
    let smt_adv = advise_from_smt_failure(
        &buggy,
        "balance_conservation",
        ExitKind::DropExit,
        "pre(a)=5, pre(b)=5 -> post(a)=4, post(b)=5",
        Location::req("R1"),
    );
    let md = smt_adv.to_prompt_markdown();
    assert!(md.contains("Restore the domain invariant"));
    assert!(md.contains("Must-Preserve Requirements"));
    assert!(md.contains("Frozen Scope"));
    assert!(md.contains("@req(\"R1\")"));
    assert!(!Verdict::fail("x", Location::Unknown).is_pass());
}
