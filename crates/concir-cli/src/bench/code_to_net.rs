//! Suite 2: Code -> Net (`code_to_net`, 14 benchmark cases).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use concir_codegen::{emit_anchor_crate, write_crate_to_dir};
use concir_core::loc::FileId;
use concir_core::verdict::Verdict;
use concir_dialects::cs::ExitKind;
use concir_dsl::parse_str;
use concir_mir::extract_crate_mir;
use concir_pn::{analyze_structural_invariants, to_universal_model};
use concir_repair::{
    analyze_rust_crate, verify_code_refinement, FailureClass, RepairLoop,
};
use concir_smt::SolverKind;
use serde::{Deserialize, Serialize};

use super::{check_all_codecs, profile_names, CodecCheckSummary, SYNC_BENCHMARKS};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Measured record for one Code -> Net benchmark case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeToNetEntry {
    pub id: String,
    pub source: String,
    pub track: String,
    pub expected: String,
    pub actual: String,
    pub matched: bool,
    pub mir_functions: usize,
    pub impl_places: usize,
    pub impl_transitions: usize,
    pub impl_arcs: usize,
    pub universal_profiles: Vec<String>,
    pub p_semiflows: usize,
    pub t_semiflows: usize,
    pub o1_ok: bool,
    pub o3_ok: bool,
    pub lock_across_await_ok: bool,
    pub toctou_ok: bool,
    pub boundary_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refinement_verdict: Option<String>,
    pub smt_verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_loop: Option<String>,
    pub codecs: Vec<CodecCheckSummary>,
    pub elapsed_ms: u64,
}

/// Run all 14 Code -> Net correspondence cases.
pub fn run_code_to_net_suite(root: &Path, solver: SolverKind) -> Result<Vec<CodeToNetEntry>, String> {
    let mut entries = Vec::with_capacity(14);

    for file in SYNC_BENCHMARKS {
        entries.push(run_track_b_anchor(root, file, solver)?);
    }
    entries.push(run_track_a_case(
        root,
        "handwritten_vault",
        "benchmarks/code_to_net/handwritten_vault",
        Some("benchmarks/code_to_net/handwritten_vault/contract.cir"),
        true,
        "track_a_handwritten",
        "pass",
        None,
        None,
        true,
        solver,
    )?);
    entries.push(run_defect_o1(root, solver)?);
    entries.push(run_defect_o2(root, solver)?);
    entries.push(run_track_a_case(
        root,
        "defect_o3_unguarded_cell",
        "benchmarks/code_to_net/defect_o3_unguarded_cell",
        None,
        false,
        "negative_code_defect",
        "O3DataGuard/Loop1LocalCode",
        Some(FailureClass::O3DataGuard),
        Some(RepairLoop::Loop1LocalCode),
        false,
        solver,
    )?);
    entries.push(run_track_a_case(
        root,
        "defect_lock_across_await",
        "benchmarks/code_to_net/defect_lock_across_await",
        None,
        false,
        "negative_code_defect",
        "LockAcrossAwait/Loop1LocalCode",
        Some(FailureClass::LockAcrossAwait),
        Some(RepairLoop::Loop1LocalCode),
        false,
        solver,
    )?);
    entries.push(run_track_a_case(
        root,
        "defect_toctou_split",
        "benchmarks/code_to_net/defect_toctou_split",
        None,
        false,
        "negative_code_defect",
        "ToctouSplit/Loop1LocalCode",
        Some(FailureClass::ToctouSplit),
        Some(RepairLoop::Loop1LocalCode),
        false,
        solver,
    )?);
    entries.push(run_track_a_case(
        root,
        "defect_unwind_conservation",
        "benchmarks/code_to_net/defect_unwind_conservation",
        Some("benchmarks/code_to_net/defect_unwind_conservation/contract.cir"),
        true,
        "negative_code_defect",
        "DomainInvariantFail(UnwindExit)/Loop1LocalCode",
        Some(FailureClass::DomainInvariantFail(ExitKind::UnwindExit)),
        Some(RepairLoop::Loop1LocalCode),
        false,
        solver,
    )?);
    entries.push(run_track_a_case(
        root,
        "defect_unsafe_boundary",
        "benchmarks/code_to_net/defect_unsafe_boundary",
        None,
        false,
        "negative_code_defect",
        "SoundnessBoundaryIncomplete/Unknown",
        Some(FailureClass::SoundnessBoundaryIncomplete),
        None,
        false,
        solver,
    )?);

    Ok(entries)
}

fn temp_crate_dir(tag: &str) -> Result<PathBuf, String> {
    let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "concir_bench_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| format!("failed creating temp dir: {e}"))?;
    Ok(dir)
}

fn verdict_tag(v: &Verdict) -> &'static str {
    match v {
        Verdict::Pass => "pass",
        Verdict::Fail { .. } => "fail",
        Verdict::Unknown { .. } => "unknown",
    }
}

fn run_track_b_anchor(
    root: &Path,
    file: &str,
    solver: SolverKind,
) -> Result<CodeToNetEntry, String> {
    let start = Instant::now();
    let rel = format!("examples/{file}");
    let src = fs::read_to_string(root.join(&rel))
        .map_err(|e| format!("failed reading '{rel}': {e}"))?;
    let unit = parse_str(&src, FileId(0))
        .map_err(|d| format!("failed parsing '{rel}': {d:?}"))?;
    let design = unit
        .designs
        .first()
        .ok_or_else(|| format!("no design block in '{rel}'"))?;
    let generated = emit_anchor_crate(design);
    let dir = temp_crate_dir(&file.replace('.', "_"))?;
    write_crate_to_dir(&generated, &dir)
        .map_err(|e| format!("failed writing Anchor crate for '{rel}': {e}"))?;

    let mir = extract_crate_mir(&dir);
    let rep = verify_code_refinement(&unit, &dir, solver);
    let _ = fs::remove_dir_all(&dir);
    let mir = mir?;
    let rep = rep?;

    let inv = analyze_structural_invariants(&mir.impl_net, 100_000);
    let (model, _) = to_universal_model(&mir.impl_net);
    let codecs = check_all_codecs(&mir.impl_net);
    let all_codecs_ok = codecs.iter().all(|c| c.ok);

    let matched = rep.overall == Verdict::Pass
        && rep.o1_ok
        && rep.o3_ok
        && rep.lock_across_await_ok
        && rep.toctou_ok
        && rep.soundness_boundary.complete
        && all_codecs_ok;

    let actual = format!(
        "overall={},ref={},smt={},codecs={}/{}",
        verdict_tag(&rep.overall),
        verdict_tag(&rep.refinement.verdict),
        verdict_tag(&rep.domain_smt.overall),
        codecs.iter().filter(|c| c.ok).count(),
        codecs.len()
    );

    Ok(CodeToNetEntry {
        id: file.trim_end_matches(".cir").to_string(),
        source: format!("codegen:{rel}"),
        track: "track_b_anchor".to_string(),
        expected: "pass_stage4_and_codecs".to_string(),
        actual,
        matched,
        mir_functions: mir.mir_functions,
        impl_places: mir.impl_net.places.len(),
        impl_transitions: mir.impl_net.transitions.len(),
        impl_arcs: mir.impl_net.arcs.len(),
        universal_profiles: profile_names(&model),
        p_semiflows: inv.p_semiflows.len(),
        t_semiflows: inv.t_semiflows.len(),
        o1_ok: rep.facts.o1_purity.iter().all(|f| f.pure),
        o3_ok: rep.facts.o3_data_guards.iter().all(|f| match &f.required_lock {
            Some(req) => f.definitely_held_locks.contains(req),
            None => true,
        }),
        lock_across_await_ok: rep.facts.lock_across_await.is_empty(),
        toctou_ok: rep.facts.toctou_splits.is_empty(),
        boundary_complete: rep.soundness_boundary.complete,
        refinement_verdict: Some(verdict_tag(&rep.refinement.verdict).to_string()),
        smt_verdict: verdict_tag(&rep.domain_smt.overall).to_string(),
        failure_class: rep.advice.as_ref().map(|a| format!("{:?}", a.failure_class)),
        repair_loop: rep.advice.as_ref().map(|a| format!("{:?}", a.target_loop)),
        codecs,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

fn run_defect_o1(root: &Path, solver: SolverKind) -> Result<CodeToNetEntry, String> {
    let start = Instant::now();
    let src = fs::read_to_string(root.join("examples/account_transfer.cir"))
        .map_err(|e| format!("failed reading account_transfer.cir: {e}"))?;
    let unit = parse_str(&src, FileId(0)).map_err(|d| format!("parse error: {d:?}"))?;
    let design = unit
        .designs
        .first()
        .ok_or_else(|| "no design block in account_transfer.cir".to_string())?;
    let generated = emit_anchor_crate(design);
    let dir = temp_crate_dir("defect_o1")?;
    write_crate_to_dir(&generated, &dir).map_err(|e| format!("write error: {e}"))?;
    let lib_rs = fs::read_to_string(dir.join("src/lib.rs"))
        .map_err(|e| format!("read lib.rs error: {e}"))?;
    let mutated = lib_rs.replace(
        "// @hole_begin(apply_ab: debit A and credit B atomically)",
        "// @hole_begin(apply_ab: debit A and credit B atomically)\n            let _extra = shared.acct_a.lock();",
    );
    fs::write(dir.join("src/lib.rs"), mutated).map_err(|e| format!("write lib.rs error: {e}"))?;

    let mir = extract_crate_mir(&dir);
    let rep = verify_code_refinement(&unit, &dir, solver);
    let _ = fs::remove_dir_all(&dir);
    let mir = mir?;
    let rep = rep?;

    let inv = analyze_structural_invariants(&mir.impl_net, 100_000);
    let (model, _) = to_universal_model(&mir.impl_net);
    let codecs = check_all_codecs(&mir.impl_net);
    let adv = rep.advice.as_ref();
    let matched = matches!(rep.overall, Verdict::Fail { .. })
        && !rep.o1_ok
        && adv.is_some_and(|a| {
            a.failure_class == FailureClass::O1Purity
                && a.target_loop == RepairLoop::Loop1LocalCode
        });
    let actual = adv.map_or_else(
        || verdict_tag(&rep.overall).to_string(),
        |a| format!("{:?}/{:?}", a.failure_class, a.target_loop),
    );

    Ok(CodeToNetEntry {
        id: "defect_o1_hole_impurity".to_string(),
        source: "mutated:examples/account_transfer.cir".to_string(),
        track: "negative_code_defect".to_string(),
        expected: "O1Purity/Loop1LocalCode".to_string(),
        actual,
        matched,
        mir_functions: mir.mir_functions,
        impl_places: mir.impl_net.places.len(),
        impl_transitions: mir.impl_net.transitions.len(),
        impl_arcs: mir.impl_net.arcs.len(),
        universal_profiles: profile_names(&model),
        p_semiflows: inv.p_semiflows.len(),
        t_semiflows: inv.t_semiflows.len(),
        o1_ok: rep.facts.o1_purity.iter().all(|f| f.pure),
        o3_ok: rep.facts.o3_data_guards.iter().all(|f| match &f.required_lock {
            Some(req) => f.definitely_held_locks.contains(req),
            None => true,
        }),
        lock_across_await_ok: rep.facts.lock_across_await.is_empty(),
        toctou_ok: rep.facts.toctou_splits.is_empty(),
        boundary_complete: rep.soundness_boundary.complete,
        refinement_verdict: Some(verdict_tag(&rep.refinement.verdict).to_string()),
        smt_verdict: verdict_tag(&rep.domain_smt.overall).to_string(),
        failure_class: adv.map(|a| format!("{:?}", a.failure_class)),
        repair_loop: adv.map(|a| format!("{:?}", a.target_loop)),
        codecs,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

fn run_defect_o2(root: &Path, solver: SolverKind) -> Result<CodeToNetEntry, String> {
    let start = Instant::now();
    let src = fs::read_to_string(root.join("examples/task_handoff.cir"))
        .map_err(|e| format!("failed reading task_handoff.cir: {e}"))?;
    let unit = parse_str(&src, FileId(0)).map_err(|d| format!("parse error: {d:?}"))?;
    let design = unit
        .designs
        .first()
        .ok_or_else(|| "no design block in task_handoff.cir".to_string())?;
    let generated = emit_anchor_crate(design);
    let dir = temp_crate_dir("defect_o2")?;
    write_crate_to_dir(&generated, &dir).map_err(|e| format!("write error: {e}"))?;
    let lib_rs = fs::read_to_string(dir.join("src/lib.rs"))
        .map_err(|e| format!("read lib.rs error: {e}"))?;
    let mutated = lib_rs.replace("let _ = shared.jobs_tx.send(1);", "");
    fs::write(dir.join("src/lib.rs"), mutated).map_err(|e| format!("write lib.rs error: {e}"))?;

    let mir = extract_crate_mir(&dir);
    let rep = verify_code_refinement(&unit, &dir, solver);
    let _ = fs::remove_dir_all(&dir);
    let mir = mir?;
    let rep = rep?;

    let inv = analyze_structural_invariants(&mir.impl_net, 100_000);
    let (model, _) = to_universal_model(&mir.impl_net);
    let codecs = check_all_codecs(&mir.impl_net);
    let adv = rep.advice.as_ref();
    let matched = matches!(rep.overall, Verdict::Fail { .. })
        && matches!(rep.refinement.verdict, Verdict::Fail { .. })
        && adv.is_some_and(|a| a.target_loop == RepairLoop::Loop2DesignEscalation);
    let actual = adv.map_or_else(
        || verdict_tag(&rep.overall).to_string(),
        |a| format!("{:?}/{:?}", a.failure_class, a.target_loop),
    );

    Ok(CodeToNetEntry {
        id: "defect_o2_missing_sync".to_string(),
        source: "mutated:examples/task_handoff.cir".to_string(),
        track: "negative_code_defect".to_string(),
        expected: "ref_fail/Loop2DesignEscalation".to_string(),
        actual,
        matched,
        mir_functions: mir.mir_functions,
        impl_places: mir.impl_net.places.len(),
        impl_transitions: mir.impl_net.transitions.len(),
        impl_arcs: mir.impl_net.arcs.len(),
        universal_profiles: profile_names(&model),
        p_semiflows: inv.p_semiflows.len(),
        t_semiflows: inv.t_semiflows.len(),
        o1_ok: rep.facts.o1_purity.iter().all(|f| f.pure),
        o3_ok: rep.facts.o3_data_guards.iter().all(|f| match &f.required_lock {
            Some(req) => f.definitely_held_locks.contains(req),
            None => true,
        }),
        lock_across_await_ok: rep.facts.lock_across_await.is_empty(),
        toctou_ok: rep.facts.toctou_splits.is_empty(),
        boundary_complete: rep.soundness_boundary.complete,
        refinement_verdict: Some(verdict_tag(&rep.refinement.verdict).to_string()),
        smt_verdict: verdict_tag(&rep.domain_smt.overall).to_string(),
        failure_class: adv.map(|a| format!("{:?}", a.failure_class)),
        repair_loop: adv.map(|a| format!("{:?}", a.target_loop)),
        codecs,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_track_a_case(
    root: &Path,
    id: &str,
    rel_dir: &str,
    contract_rel: Option<&str>,
    require_init: bool,
    track: &str,
    expected: &str,
    expected_class: Option<FailureClass>,
    expected_loop: Option<RepairLoop>,
    expect_pass: bool,
    solver: SolverKind,
) -> Result<CodeToNetEntry, String> {
    let start = Instant::now();
    let crate_dir = root.join(rel_dir);
    let contract = match contract_rel {
        Some(rel) => {
            let text = fs::read_to_string(root.join(rel))
                .map_err(|e| format!("failed reading '{rel}': {e}"))?;
            Some(parse_str(&text, FileId(1)).map_err(|d| format!("parse '{rel}': {d:?}"))?)
        }
        None => None,
    };

    let mir = extract_crate_mir(&crate_dir)?;
    let rep = analyze_rust_crate(&crate_dir, contract.as_ref(), require_init, solver)?;
    let inv = analyze_structural_invariants(&mir.impl_net, 100_000);
    let (model, _) = to_universal_model(&mir.impl_net);
    let codecs = check_all_codecs(&mir.impl_net);
    let all_codecs_ok = codecs.iter().all(|c| c.ok);
    let adv = rep.advice.as_ref();

    let matched = if expect_pass {
        rep.overall == Verdict::Pass && rep.soundness_boundary.complete && all_codecs_ok
    } else {
        let class_ok = expected_class
            .as_ref()
            .is_none_or(|exp| adv.is_some_and(|a| &a.failure_class == exp));
        let loop_ok = expected_loop
            .as_ref()
            .is_none_or(|exp| adv.is_some_and(|a| &a.target_loop == exp));
        let bnd_ok = if matches!(expected_class, Some(FailureClass::SoundnessBoundaryIncomplete)) {
            !rep.soundness_boundary.complete && matches!(rep.overall, Verdict::Unknown { .. })
        } else {
            matches!(rep.overall, Verdict::Fail { .. })
        };
        class_ok && loop_ok && bnd_ok
    };

    let smt_tag = rep
        .domain_smt
        .as_ref()
        .map_or("n/a", |s| verdict_tag(&s.overall))
        .to_string();
    let actual = if expect_pass {
        format!(
            "overall={},bnd={},codecs={}/{}",
            verdict_tag(&rep.overall),
            if rep.soundness_boundary.complete {
                "complete"
            } else {
                "incomplete"
            },
            codecs.iter().filter(|c| c.ok).count(),
            codecs.len()
        )
    } else if matches!(expected_class, Some(FailureClass::SoundnessBoundaryIncomplete)) {
        format!(
            "{}/{}",
            adv.map_or_else(|| "none".to_string(), |a| format!("{:?}", a.failure_class)),
            verdict_tag(&rep.overall)
        )
    } else {
        adv.map_or_else(
            || verdict_tag(&rep.overall).to_string(),
            |a| format!("{:?}/{:?}", a.failure_class, a.target_loop),
        )
    };

    Ok(CodeToNetEntry {
        id: id.to_string(),
        source: rel_dir.to_string(),
        track: track.to_string(),
        expected: expected.to_string(),
        actual,
        matched,
        mir_functions: mir.mir_functions,
        impl_places: mir.impl_net.places.len(),
        impl_transitions: mir.impl_net.transitions.len(),
        impl_arcs: mir.impl_net.arcs.len(),
        universal_profiles: profile_names(&model),
        p_semiflows: inv.p_semiflows.len(),
        t_semiflows: inv.t_semiflows.len(),
        o1_ok: rep.facts.o1_purity.iter().all(|f| f.pure),
        o3_ok: rep.facts.o3_data_guards.iter().all(|f| match &f.required_lock {
            Some(req) => f.definitely_held_locks.contains(req),
            None => true,
        }),
        lock_across_await_ok: rep.facts.lock_across_await.is_empty(),
        toctou_ok: rep.facts.toctou_splits.is_empty(),
        boundary_complete: rep.soundness_boundary.complete,
        refinement_verdict: None,
        smt_verdict: smt_tag,
        failure_class: adv.map(|a| format!("{:?}", a.failure_class)),
        repair_loop: adv.map(|a| format!("{:?}", a.target_loop)),
        codecs,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}
