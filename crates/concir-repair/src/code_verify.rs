//! Code-level verification (`Track A` standalone Rust audit & `Track B Stage 4`
//! unified code-to-design refinement) and `@hole` patch scope validation.

use std::fs;
use std::path::Path;

use concir_core::loc::Location;
use concir_core::verdict::{ApproximationKind, PropertyPolarity, SoundnessBoundary, Verdict};
use concir_dialects::cs::MirFacts;
use concir_dialects::spec::{VerifyBlock, VerifyRule, VerifyRuleKind};
use concir_dialects::ConcUnit;
use concir_mir::extract_crate_mir;
use concir_passes::lower_design_to_pn;
use concir_pn::{
    check_pn_refinement, explore_pn, verify_pn_obligations, AlphabetFilter, ExplorationBounds,
    PnVerifyReport, RefinementConfig, RefinementReport,
};
use concir_smt::{verify_domain_invariants_with_options, DomainVerifyReport, SolverKind};
use serde::{Deserialize, Serialize};

use crate::advisor::{
    advise_from_mir_facts, advise_from_pn_report, advise_from_refinement, advise_from_smt_failure,
    FailureClass, RepairAdvice, RepairLoop,
};

/// Result of Track A standalone Rust crate concurrency & domain audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeAuditReport {
    pub overall: Verdict,
    pub crate_name: String,
    pub mir_functions: usize,
    pub soundness_boundary: SoundnessBoundary,
    pub facts: MirFacts,
    pub protocol: PnVerifyReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_smt: Option<DomainVerifyReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<RepairAdvice>,
}

/// Result of Track B Stage 4 code-to-design refinement (`O1 + O2 + O3 + SMT`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeRefinementReport {
    pub overall: Verdict,
    pub o1_ok: bool,
    pub o3_ok: bool,
    pub lock_across_await_ok: bool,
    pub toctou_ok: bool,
    pub soundness_boundary: SoundnessBoundary,
    pub facts: MirFacts,
    pub refinement: RefinementReport,
    pub domain_smt: DomainVerifyReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<RepairAdvice>,
}

/// Track A: extract MIR from `crate_dir` and verify protocol health, MIR facts, and optional contract.
pub fn analyze_rust_crate(
    crate_dir: &Path,
    contract: Option<&ConcUnit>,
    require_init: bool,
    solver: SolverKind,
) -> Result<CodeAuditReport, String> {
    let extracted = extract_crate_mir(crate_dir)?;
    let boundary = extracted.cs.facts.soundness_boundary.clone();
    let bounds = ExplorationBounds::default();

    let mut verify_blocks: Vec<VerifyBlock> = Vec::new();
    if let Some(unit) = contract {
        verify_blocks.extend(unit.verifies.iter().cloned());
        for d in &unit.designs {
            verify_blocks.extend(d.verifies.iter().cloned());
        }
    }
    if verify_blocks.is_empty() {
        verify_blocks.push(VerifyBlock {
            name: Some("DefaultHealth".into()),
            rules: vec![VerifyRule {
                id: Some("deadlock_free".into()),
                kind: VerifyRuleKind::DeadlockFree,
                non_vacuous: true,
                loc: Location::Unknown,
            }],
            loc: Location::Unknown,
        });
    }

    let graph = explore_pn(&extracted.impl_net, bounds);
    let protocol = verify_pn_obligations(&extracted.impl_net, &graph, &verify_blocks);

    let domain_smt = contract.map(|_| {
        verify_domain_invariants_with_options(&extracted.cs, &verify_blocks, solver, require_init)
    });

    let mut overall =
        Verdict::sound_pass(&boundary, ApproximationKind::Exact, PropertyPolarity::Safety);
    let mut advice = advise_from_mir_facts(contract, &extracted.cs.facts);

    if let Some(ref adv) = advice {
        let v = match adv.failure_class {
            FailureClass::SoundnessBoundaryIncomplete => {
                Verdict::unknown(boundary.clone(), adv.summary.clone())
            }
            _ => Verdict::fail(
                adv.summary.clone(),
                adv.blame_locations.first().cloned().unwrap_or(Location::Unknown),
            ),
        };
        merge_verdict(&mut overall, &v);
    }

    if let Some(ref smt) = domain_smt {
        merge_verdict(&mut overall, &smt.overall);
        if !matches!(smt.overall, Verdict::Pass)
            && advice.is_none()
            && let Some(row) = smt.rows.iter().find(|r| !matches!(r.verdict, Verdict::Pass))
        {
            let fallback_unit = contract.cloned().unwrap_or_default();
            let detail = row.model.as_deref().unwrap_or("counterexample");
            advice = Some(advise_from_smt_failure(
                &fallback_unit,
                &row.rule_id,
                row.exit_kind,
                detail,
                row.loc.clone(),
            ));
        }
    }

    merge_verdict(&mut overall, &protocol.overall);
    if !matches!(protocol.overall, Verdict::Pass) && advice.is_none() {
        let fallback_unit = contract.cloned().unwrap_or_default();
        advice = Some(advise_from_pn_report(
            &fallback_unit,
            &extracted.impl_net,
            &protocol,
        ));
    }

    Ok(CodeAuditReport {
        overall,
        crate_name: extracted.crate_name,
        mir_functions: extracted.mir_functions,
        soundness_boundary: boundary,
        facts: extracted.cs.facts,
        protocol,
        domain_smt,
        advice,
    })
}

/// Track B Stage 4: verify Anchor Safe Rust crate against its `.cir` `design` spec
/// using `O1` purity, `O2` stuttering refinement (`check_pn_refinement`), `O3` data guards,
/// `lock_across_await`, `toctou_splits`, `soundness_boundary`, and Z3/cvc5 domain SMT.
pub fn verify_code_refinement(
    unit: &ConcUnit,
    crate_dir: &Path,
    solver: SolverKind,
) -> Result<CodeRefinementReport, String> {
    let design = unit
        .designs
        .first()
        .ok_or_else(|| "no `design` block found in unit".to_string())?;
    let refined_spec = design.refines.as_ref().and_then(|p| unit.find_spec(p));
    let pn_design = lower_design_to_pn(design, refined_spec)
        .map_err(|diags| format!("failed lowering design to pn: {diags:?}"))?;

    let extracted = extract_crate_mir(crate_dir)?;
    let boundary = extracted.cs.facts.soundness_boundary.clone();
    let facts = &extracted.cs.facts;

    let o1_ok = facts.o1_purity.iter().all(|f| f.pure);
    let o3_ok = facts.o3_data_guards.iter().all(|f| match &f.required_lock {
        Some(req) => f.definitely_held_locks.contains(req),
        None => true,
    });
    let lock_across_await_ok = facts.lock_across_await.is_empty();
    let toctou_ok = facts.toctou_splits.is_empty();

    let cfg = RefinementConfig {
        alphabet_filter: AlphabetFilter::SyncAndCompletion,
        gluing_rules: Vec::new(),
        require_milestone_liveness: false,
        forbid_new_deadlocks: true,
        forbid_lock_divergence: true,
    };
    let refinement = check_pn_refinement(
        &pn_design,
        &extracted.impl_net,
        &cfg,
        ExplorationBounds::default(),
    );
    let domain_smt =
        verify_domain_invariants_with_options(&extracted.cs, &design.verifies, solver, true);

    let mut overall =
        Verdict::sound_pass(&boundary, ApproximationKind::Exact, PropertyPolarity::Relational);
    let mut advice = advise_from_mir_facts(Some(unit), facts);

    if let Some(ref adv) = advice {
        let v = match adv.failure_class {
            FailureClass::SoundnessBoundaryIncomplete => {
                Verdict::unknown(boundary.clone(), adv.summary.clone())
            }
            _ => Verdict::fail(
                adv.summary.clone(),
                adv.blame_locations.first().cloned().unwrap_or(Location::Unknown),
            ),
        };
        merge_verdict(&mut overall, &v);
    }

    merge_verdict(&mut overall, &refinement.verdict);
    if !matches!(refinement.verdict, Verdict::Pass) && advice.is_none() {
        let mut adv = advise_from_refinement(unit, &extracted.impl_net, &refinement);
        if matches!(
            adv.failure_class,
            FailureClass::RefinementMilestoneOrder | FailureClass::RefinementMissingMilestone
        ) {
            adv.failure_class = FailureClass::RefinementSyncMismatch;
        }
        adv.target_loop = RepairLoop::Loop2DesignEscalation;
        advice = Some(adv);
    }

    merge_verdict(&mut overall, &domain_smt.overall);
    if !matches!(domain_smt.overall, Verdict::Pass)
        && advice.is_none()
        && let Some(row) = domain_smt
            .rows
            .iter()
            .find(|r| !matches!(r.verdict, Verdict::Pass))
    {
        let detail = row.model.as_deref().unwrap_or("counterexample");
        advice = Some(advise_from_smt_failure(
            unit,
            &row.rule_id,
            row.exit_kind,
            detail,
            row.loc.clone(),
        ));
    }

    Ok(CodeRefinementReport {
        overall,
        o1_ok,
        o3_ok,
        lock_across_await_ok,
        toctou_ok,
        soundness_boundary: boundary,
        facts: extracted.cs.facts,
        refinement,
        domain_smt,
        advice,
    })
}

/// Validate a Rust hole patch ensuring NO code outside `// @hole_begin(<allowed_hole_id>...)`
/// .. `// @hole_end(<allowed_hole_id>)` was modified, then run full [`verify_code_refinement`].
pub fn validate_rust_hole_patch(
    unit: &ConcUnit,
    baseline_crate_dir: &Path,
    candidate_crate_dir: &Path,
    allowed_hole_id: &str,
    solver: SolverKind,
) -> Result<CodeRefinementReport, String> {
    let base_src = fs::read_to_string(baseline_crate_dir.join("src").join("lib.rs"))
        .map_err(|e| format!("failed reading baseline src/lib.rs: {e}"))?;
    let cand_src = fs::read_to_string(candidate_crate_dir.join("src").join("lib.rs"))
        .map_err(|e| format!("failed reading candidate src/lib.rs: {e}"))?;

    let base_masked = mask_hole_body(&base_src, allowed_hole_id);
    let cand_masked = mask_hole_body(&cand_src, allowed_hole_id);

    let mut report = verify_code_refinement(unit, candidate_crate_dir, solver)?;
    if base_masked != cand_masked {
        let msg = format!(
            "Rust patch modified frozen protocol code outside `@hole_begin({allowed_hole_id}) .. @hole_end({allowed_hole_id})`"
        );
        report.overall = Verdict::fail(msg.clone(), Location::Unknown);
        let mut adv = RepairAdvice::new(
            FailureClass::RequirementWeakened,
            RepairLoop::Loop1LocalCode,
            msg,
            unit,
        );
        adv.editable_scope.push(format!("@hole({allowed_hole_id})"));
        adv.repair_guidance.push(
            "Revert all edits outside the blamed `@hole` markers and fix the logic inside the hole only."
                .into(),
        );
        report.advice = Some(adv);
    }
    Ok(report)
}

fn mask_hole_body(src: &str, hole_id: &str) -> String {
    let mut out = String::new();
    let mut in_hole = false;
    let begin_prefix = format!("// @hole_begin({hole_id}");
    let end_exact = format!("// @hole_end({hole_id})");
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(&begin_prefix)
            && trimmed
                .as_bytes()
                .get(begin_prefix.len())
                .is_some_and(|&b| b == b':' || b == b')' || b == b' ')
        {
            in_hole = true;
            out.push_str(line);
            out.push('\n');
            out.push_str("<HOLE_MASKED>\n");
            continue;
        }
        if trimmed == end_exact {
            in_hole = false;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if !in_hole {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn merge_verdict(acc: &mut Verdict, next: &Verdict) {
    match next {
        Verdict::Fail { .. } => {
            if !matches!(acc, Verdict::Fail { .. }) {
                *acc = next.clone();
            }
        }
        Verdict::Unknown { .. } => {
            if matches!(acc, Verdict::Pass) {
                *acc = next.clone();
            }
        }
        Verdict::Pass => {}
    }
}
