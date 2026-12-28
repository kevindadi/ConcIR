//! Code-level verification (`Track A` standalone Rust audit & `Track B Stage 4`
//! unified code-to-design refinement) and `@hole` patch scope validation.

use std::collections::BTreeMap;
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

fn advice_is_concrete(adv: &Option<RepairAdvice>) -> bool {
    adv.as_ref().is_some_and(|a| {
        !matches!(
            a.failure_class,
            FailureClass::SoundnessBoundaryIncomplete | FailureClass::StateSpaceTruncated
        )
    })
}

fn set_advice(slot: &mut Option<RepairAdvice>, next: RepairAdvice) {
    let next_concrete = !matches!(
        next.failure_class,
        FailureClass::SoundnessBoundaryIncomplete | FailureClass::StateSpaceTruncated
    );
    if slot.is_none() || (next_concrete && !advice_is_concrete(slot)) {
        *slot = Some(next);
    }
}

fn smt_advice_from_report(
    unit: &ConcUnit,
    smt: &DomainVerifyReport,
) -> Option<RepairAdvice> {
    if let Some(row) = smt
        .rows
        .iter()
        .find(|r| matches!(r.verdict, Verdict::Fail { .. }))
    {
        let detail = row.model.as_deref().unwrap_or("counterexample");
        return Some(advise_from_smt_failure(
            unit,
            &row.rule_id,
            row.exit_kind,
            detail,
            row.loc.clone(),
        ));
    }
    if let Some(row) = smt
        .rows
        .iter()
        .find(|r| matches!(r.verdict, Verdict::Unknown { .. }))
    {
        let reason = match &row.verdict {
            Verdict::Unknown { reason, .. } => reason.as_str(),
            _ => "unknown",
        };
        let mut adv = RepairAdvice::new(
            FailureClass::SoundnessBoundaryIncomplete,
            RepairLoop::Loop1LocalCode,
            format!("SMT check for '{}' returned Unknown: {reason}", row.rule_id),
            unit,
        );
        adv.blame_locations.push(row.loc.clone());
        return Some(adv);
    }
    if let Verdict::Unknown { reason, .. } = &smt.overall {
        return Some(RepairAdvice::new(
            FailureClass::SoundnessBoundaryIncomplete,
            RepairLoop::Loop1LocalCode,
            format!("SMT domain check returned Unknown: {reason}"),
            unit,
        ));
    }
    None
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
        if !matches!(smt.overall, Verdict::Pass) {
            let fallback_unit = contract.cloned().unwrap_or_default();
            if let Some(adv) = smt_advice_from_report(&fallback_unit, smt) {
                set_advice(&mut advice, adv);
            }
        }
    }

    merge_verdict(&mut overall, &protocol.overall);
    if !matches!(protocol.overall, Verdict::Pass) {
        let fallback_unit = contract.cloned().unwrap_or_default();
        set_advice(
            &mut advice,
            advise_from_pn_report(&fallback_unit, &extracted.impl_net, &protocol),
        );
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
    let refined_spec = if let Some(ref path) = design.refines {
        Some(unit.find_spec(path).ok_or_else(|| {
            format!(
                "design '{}' refines unresolved spec '{}'",
                design.name,
                path.join("::")
            )
        })?)
    } else {
        None
    };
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
    let mut all_verifies = design.verifies.clone();
    all_verifies.extend(unit.verifies.iter().cloned());
    let domain_smt =
        verify_domain_invariants_with_options(&extracted.cs, &all_verifies, solver, true);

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
    if !matches!(refinement.verdict, Verdict::Pass) {
        let mut adv = advise_from_refinement(unit, &extracted.impl_net, &refinement);
        if matches!(
            adv.failure_class,
            FailureClass::RefinementMilestoneOrder | FailureClass::RefinementMissingMilestone
        ) {
            adv.failure_class = FailureClass::RefinementSyncMismatch;
        }
        adv.target_loop = RepairLoop::Loop2DesignEscalation;
        set_advice(&mut advice, adv);
    }

    merge_verdict(&mut overall, &domain_smt.overall);
    if !matches!(domain_smt.overall, Verdict::Pass)
        && let Some(adv) = smt_advice_from_report(unit, &domain_smt)
    {
        set_advice(&mut advice, adv);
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

fn scope_violation_report(unit: &ConcUnit, allowed_hole_id: &str, msg: String) -> CodeRefinementReport {
    let mut adv = RepairAdvice::new(
        FailureClass::RequirementWeakened,
        RepairLoop::Loop1LocalCode,
        msg.clone(),
        unit,
    );
    adv.editable_scope.push(format!("@hole({allowed_hole_id})"));
    adv.repair_guidance.push(
        "Revert all edits outside the blamed `@hole` markers and fix the logic inside the hole only."
            .into(),
    );
    CodeRefinementReport {
        overall: Verdict::fail(msg.clone(), Location::Unknown),
        o1_ok: false,
        o3_ok: false,
        lock_across_await_ok: false,
        toctou_ok: false,
        soundness_boundary: SoundnessBoundary::complete(),
        facts: MirFacts::default(),
        refinement: RefinementReport {
            verdict: Verdict::fail(msg.clone(), Location::Unknown),
            complete: false,
            abstract_states: 0,
            concrete_states: 0,
            realized_milestones: Vec::new(),
            missing_milestones: Vec::new(),
            violations: Vec::new(),
        },
        domain_smt: DomainVerifyReport {
            overall: Verdict::fail(msg, Location::Unknown),
            solver_used: "skipped".to_string(),
            rows: Vec::new(),
        },
        advice: Some(adv),
    }
}

fn collect_crate_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed reading dir '{}': {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry error: {e}"))?;
        let p = entry.path();
        if p.is_dir() {
            if p.file_name().and_then(|s| s.to_str()) == Some("target") {
                continue;
            }
            collect_crate_files(root, &p, out)?;
        } else if p.is_file() {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&p)
                .map_err(|e| format!("failed reading '{}': {e}", p.display()))?;
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

/// Validate a Rust hole patch ensuring NO file or code outside the single balanced
/// `// @hole_begin(<allowed_hole_id>...) .. // @hole_end(<allowed_hole_id>)` region
/// was modified (and no anchor markers were injected inside the hole), BEFORE running
/// `rustc` / `verify_code_refinement`.
pub fn validate_rust_hole_patch(
    unit: &ConcUnit,
    baseline_crate_dir: &Path,
    candidate_crate_dir: &Path,
    allowed_hole_id: &str,
    solver: SolverKind,
) -> Result<CodeRefinementReport, String> {
    let mut base_files = BTreeMap::new();
    let mut cand_files = BTreeMap::new();
    collect_crate_files(baseline_crate_dir, baseline_crate_dir, &mut base_files)?;
    collect_crate_files(candidate_crate_dir, candidate_crate_dir, &mut cand_files)?;

    // Reject added or deleted files anywhere outside `target/`.
    for rel in base_files.keys() {
        if !cand_files.contains_key(rel) {
            return Ok(scope_violation_report(
                unit,
                allowed_hole_id,
                format!("Rust patch deleted frozen file '{rel}'"),
            ));
        }
    }
    for rel in cand_files.keys() {
        if !base_files.contains_key(rel) {
            return Ok(scope_violation_report(
                unit,
                allowed_hole_id,
                format!("Rust patch added unauthorized file '{rel}'"),
            ));
        }
    }

    let changed_files: Vec<String> = base_files
        .iter()
        .filter(|(rel, bytes)| cand_files.get(*rel).is_some_and(|cb| cb != *bytes))
        .map(|(rel, _)| rel.clone())
        .collect();

    // Locate the unique baseline `.rs` file holding `allowed_hole_id`.
    let mut hole_files = Vec::new();
    for (rel, bytes) in &base_files {
        if !rel.ends_with(".rs") {
            continue;
        }
        if let Ok(text) = std::str::from_utf8(bytes)
            && count_hole_begins(text, allowed_hole_id) > 0
        {
            hole_files.push(rel.clone());
        }
    }
    if hole_files.len() != 1 {
        return Ok(scope_violation_report(
            unit,
            allowed_hole_id,
            format!(
                "expected exactly one baseline .rs file containing `@hole_begin({allowed_hole_id})`, found {}",
                hole_files.len()
            ),
        ));
    }
    let hole_rel = &hole_files[0];

    for rel in &changed_files {
        if rel != hole_rel {
            return Ok(scope_violation_report(
                unit,
                allowed_hole_id,
                format!(
                    "Rust patch modified frozen file '{rel}' outside `@hole({allowed_hole_id})` in '{hole_rel}'"
                ),
            ));
        }
    }

    let base_src = std::str::from_utf8(&base_files[hole_rel])
        .map_err(|e| format!("baseline '{hole_rel}' is not valid UTF-8: {e}"))?;
    let cand_src = std::str::from_utf8(&cand_files[hole_rel])
        .map_err(|e| format!("candidate '{hole_rel}' is not valid UTF-8: {e}"))?;

    let base_masked = match mask_hole_body(base_src, allowed_hole_id) {
        Ok(m) => m,
        Err(reason) => return Ok(scope_violation_report(unit, allowed_hole_id, reason)),
    };
    let cand_masked = match mask_hole_body(cand_src, allowed_hole_id) {
        Ok(m) => m,
        Err(reason) => return Ok(scope_violation_report(unit, allowed_hole_id, reason)),
    };

    if base_masked != cand_masked {
        return Ok(scope_violation_report(
            unit,
            allowed_hole_id,
            format!(
                "Rust patch modified frozen protocol code outside `@hole_begin({allowed_hole_id}) .. @hole_end({allowed_hole_id})`"
            ),
        ));
    }

    verify_code_refinement(unit, candidate_crate_dir, solver)
}

fn parse_hole_begin_id(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("// @hole_begin(")?;
    let inner = rest.strip_suffix(')')?;
    let id = inner.split_once(':').map_or(inner, |(a, _)| a).trim();
    Some(id)
}

fn parse_hole_end_id(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("// @hole_end(")?;
    let inner = rest.strip_suffix(')')?;
    Some(inner.trim())
}

fn count_hole_begins(src: &str, hole_id: &str) -> usize {
    src.lines()
        .filter(|l| parse_hole_begin_id(l.trim()) == Some(hole_id))
        .count()
}

fn mask_hole_body(src: &str, hole_id: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut in_hole = false;
    let mut seen_pairs = 0usize;

    for line in src.lines() {
        let trimmed = line.trim();
        if let Some(bid) = parse_hole_begin_id(trimmed) {
            if in_hole {
                return Err(format!(
                    "Rust patch injected nested `@hole_begin({bid})` inside `@hole({hole_id})`"
                ));
            }
            if bid == hole_id {
                in_hole = true;
                out.push_str(line);
                out.push('\n');
                out.push_str("<HOLE_MASKED>\n");
                continue;
            }
        }
        if let Some(eid) = parse_hole_end_id(trimmed) {
            if in_hole {
                if eid == hole_id {
                    in_hole = false;
                    seen_pairs += 1;
                    out.push_str(line);
                    out.push('\n');
                    continue;
                }
                return Err(format!(
                    "Rust patch injected mismatched `@hole_end({eid})` inside `@hole({hole_id})`"
                ));
            }
            if eid == hole_id {
                return Err(format!(
                    "unmatched `@hole_end({hole_id})` outside hole region"
                ));
            }
        }
        if in_hole {
            if trimmed.starts_with("// @fn_begin(") || trimmed.starts_with("// @fn_end(") {
                return Err(format!(
                    "Rust patch injected anchor marker inside `@hole({hole_id})`"
                ));
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }

    if in_hole {
        return Err(format!(
            "unclosed `@hole_begin({hole_id})` without matching `@hole_end({hole_id})`"
        ));
    }
    if seen_pairs != 1 {
        return Err(format!(
            "expected exactly one balanced `@hole_begin({hole_id}) .. @hole_end({hole_id})` pair, found {seen_pairs}"
        ));
    }
    Ok(out)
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
