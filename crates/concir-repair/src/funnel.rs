//! 4-Gate Requirement-Preserving Repair Acceptance Funnel (`RepairSession`).
//!
//! Every repair candidate (from Loop 0 deterministic passes or LLM turns) MUST clear:
//! 1. **Gate 1**: Spec immutability (`diff_requirements`) & frozen-scope check.
//! 2. **Gate 2**: Canonical hash anti-oscillation (`A -> B -> A` blocker).
//! 3. **Gate 3**: Full verification + anti-vacuity + stuttering refinement preservation + SMT.
//! 4. **Gate 4**: Monotonic best checkpoint scoring & regression attribution.

use std::collections::BTreeSet;

use concir_core::arena::CanonicalHash;
use concir_core::interfaces::DialectVerifier;
use concir_core::loc::FileId;
use concir_core::verdict::{Severity, Verdict};
use concir_dialects::conc::DesignDecl;
use concir_dialects::spec::VerifyBlock;
use concir_dialects::{diff_requirements, ConcUnit, ModuleDecl, ModuleItem};
use concir_dsl::{format_unit, parse_str};
use concir_passes::{extract_design_cs, lower_design_to_pn, lower_req_to_pn};
use concir_pn::{
    check_pn_refinement, explore_pn, verify_pn_obligations, AlphabetFilter, ExplorationBounds,
    RefinementConfig,
};
use concir_smt::{verify_domain_invariants_with_options, SolverKind};
use serde::{Deserialize, Serialize};

use crate::advisor::{
    advise_from_diagnostics, advise_from_pn_report, advise_from_refinement,
    advise_from_requirement_diff, advise_from_smt_failure, FailureClass, RepairAdvice, RepairLoop,
};
use crate::patch::format_cir_diff;

/// Lexicographic quality score preventing "fix A by breaking B" regressions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CandidateScore {
    pub valid_syntax: bool,
    pub preservation_intact: bool,
    pub zero_static_errors: bool,
    pub boundary_complete: bool,
    pub refinement_passed: bool,
    pub protocol_passed: usize,
}

/// Decision returned by [`RepairSession::evaluate_candidate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum GateDecision {
    Accepted {
        score: CandidateScore,
        patched: ConcUnit,
        cir_diff: String,
    },
    Rejected {
        failed_gate: String,
        score: CandidateScore,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        regressions: Vec<String>,
        advice: RepairAdvice,
    },
}

/// Stateful crash-safe repair session enforcing all 4 gates across LLM iterations.
pub struct RepairSession {
    pub baseline: ConcUnit,
    pub frozen_tasks: BTreeSet<String>,
    pub bounds: ExplorationBounds,
    pub solver: SolverKind,
    pub visited_hashes: BTreeSet<String>,
    pub best_score: CandidateScore,
    pub best_unit: ConcUnit,
    pub tried_history: Vec<String>,
}

impl RepairSession {
    pub fn new(
        baseline: ConcUnit,
        frozen_tasks: impl IntoIterator<Item = String>,
        bounds: ExplorationBounds,
    ) -> Self {
        let mut visited_hashes = BTreeSet::new();
        if let Ok(h) = CanonicalHash::hash_json(&baseline.strip_spans()) {
            visited_hashes.insert(h.0);
        }
        let solver = SolverKind::Auto;
        let best_score = score_unit(&baseline, bounds, solver);
        Self {
            best_unit: baseline.clone(),
            baseline,
            frozen_tasks: frozen_tasks.into_iter().collect(),
            bounds,
            solver,
            visited_hashes,
            best_score,
            tried_history: Vec::new(),
        }
    }

    pub fn with_solver(mut self, solver: SolverKind) -> Self {
        self.solver = solver;
        self.best_score = score_unit(&self.baseline, self.bounds, solver);
        self
    }

    /// Evaluate a candidate `.cir` source string through Gates 1–4.
    pub fn evaluate_candidate(&mut self, candidate_src: &str) -> GateDecision {
        let cand = match parse_str(candidate_src, FileId(0)) {
            Ok(u) => u,
            Err(diags) => {
                let mut advice = advise_from_diagnostics(&self.baseline, &diags);
                advice.tried_and_failed = self.tried_history.clone();
                self.tried_history.push(format!("parse error: {}", advice.summary));
                return GateDecision::Rejected {
                    failed_gate: "gate0_parse".into(),
                    score: CandidateScore::default(),
                    regressions: Vec::new(),
                    advice,
                };
            }
        };

        // ── Gate 1: Spec Immutability & Frozen Scope ──
        let req_diff = diff_requirements(&self.baseline, &cand);
        if !req_diff.preservation_safe {
            let mut advice = advise_from_requirement_diff(&self.baseline, &req_diff);
            advice.tried_and_failed = self.tried_history.clone();
            self.tried_history
                .push("rejected: weakened or dropped requirements".into());
            return GateDecision::Rejected {
                failed_gate: "gate1_requirement_preservation".into(),
                score: CandidateScore {
                    valid_syntax: true,
                    preservation_intact: false,
                    ..Default::default()
                },
                regressions: vec!["requirement preservation violated".into()],
                advice,
            };
        }

        if let Some(violated_task) = self.find_frozen_task_mutation(&cand) {
            let mut advice = RepairAdvice::new(
                FailureClass::RequirementWeakened,
                RepairLoop::Loop1LocalCode,
                format!("Candidate modified frozen task '{violated_task}'."),
                &self.baseline,
            );
            advice.frozen_scope.push(format!("task::{violated_task}"));
            advice.tried_and_failed = self.tried_history.clone();
            self.tried_history
                .push(format!("rejected: mutated frozen task '{violated_task}'"));
            return GateDecision::Rejected {
                failed_gate: "gate1_frozen_scope".into(),
                score: CandidateScore {
                    valid_syntax: true,
                    preservation_intact: false,
                    ..Default::default()
                },
                regressions: vec![format!("frozen task '{violated_task}' altered")],
                advice,
            };
        }

        // ── Gate 2: Anti-Oscillation (Canonical Hash) ──
        let hash = CanonicalHash::hash_json(&cand.strip_spans())
            .map(|h| h.0)
            .unwrap_or_default();
        if !hash.is_empty() && self.visited_hashes.contains(&hash) {
            let mut advice = RepairAdvice::new(
                FailureClass::OscillationDetected,
                RepairLoop::Loop2DesignEscalation,
                "Candidate matches a previously rejected IR state (A -> B -> A oscillation blocked).",
                &self.baseline,
            );
            advice.tried_and_failed = self.tried_history.clone();
            advice.repair_guidance = vec![
                "Choose a structurally different fix strategy instead of reverting to a prior candidate.".into(),
            ];
            return GateDecision::Rejected {
                failed_gate: "gate2_anti_oscillation".into(),
                score: CandidateScore {
                    valid_syntax: true,
                    preservation_intact: true,
                    ..Default::default()
                },
                regressions: Vec::new(),
                advice,
            };
        }
        if !hash.is_empty() {
            self.visited_hashes.insert(hash);
        }

        // ── Gate 3: Dialect Check + Protocol + Refinement + Domain SMT ──
        let static_diags = cand.verify_dialect();
        let static_errors: Vec<_> = static_diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .cloned()
            .collect();
        if !static_errors.is_empty() {
            let score = CandidateScore {
                valid_syntax: true,
                preservation_intact: true,
                zero_static_errors: false,
                boundary_complete: false,
                refinement_passed: false,
                protocol_passed: 0,
            };
            let regressions = self.record_and_diff_score(score, &cand);
            let mut advice = advise_from_diagnostics(&cand, &static_errors);
            advice.tried_and_failed = self.tried_history.clone();
            self.tried_history
                .push(format!("static errors: {}", advice.summary));
            return GateDecision::Rejected {
                failed_gate: "gate3_static_verify".into(),
                score,
                regressions,
                advice,
            };
        }

        let (score, first_advice) = evaluate_unit_gate3(&cand, self.bounds, self.solver);
        let regressions = self.record_and_diff_score(score, &cand);

        if let Some(mut advice) = first_advice {
            advice.tried_and_failed = self.tried_history.clone();
            self.tried_history.push(format!(
                "{:?}: {}",
                advice.failure_class, advice.summary
            ));
            GateDecision::Rejected {
                failed_gate: "gate3_refinement_and_verification".into(),
                score,
                regressions,
                advice,
            }
        } else {
            let cir_diff = format_cir_diff(&self.baseline, &cand);
            GateDecision::Accepted {
                score,
                patched: cand,
                cir_diff,
            }
        }
    }

    fn find_frozen_task_mutation(&self, cand: &ConcUnit) -> Option<String> {
        let base_tasks = collect_tasks_with_scope(&self.baseline);
        let cand_tasks = collect_tasks_with_scope(cand);
        for task_key in &self.frozen_tasks {
            let matches: Vec<_> = base_tasks
                .iter()
                .filter(|(mod_path, dname, tname, _)| task_key_matches(task_key, mod_path, dname, tname))
                .collect();
            for (mod_path, dname, tname, b_task) in matches {
                let c_task = cand_tasks
                    .iter()
                    .find(|(mp, dn, tn, _)| mp == mod_path && dn == dname && tn == tname)
                    .map(|(_, _, _, t)| *t);
                match c_task {
                    Some(c) if b_task.strip_spans() != c.strip_spans() => {
                        return Some(task_key.clone());
                    }
                    None => return Some(task_key.clone()),
                    _ => {}
                }
            }
        }
        None
    }

    fn record_and_diff_score(&mut self, score: CandidateScore, cand: &ConcUnit) -> Vec<String> {
        let mut regs = Vec::new();
        if score.protocol_passed < self.best_score.protocol_passed {
            regs.push(format!(
                "protocol_passed dropped from {} to {}",
                self.best_score.protocol_passed, score.protocol_passed
            ));
        }
        if self.best_score.refinement_passed && !score.refinement_passed {
            regs.push("refinement regressed from PASS to FAIL/UNKNOWN".into());
        }
        if regs.is_empty() && score > self.best_score {
            self.best_score = score;
            self.best_unit = cand.clone();
        }
        regs
    }

    /// Convenience helper exposing the current best `.cir` snapshot text.
    pub fn best_cir(&self) -> String {
        format_unit(&self.best_unit)
    }
}

fn task_key_matches(key: &str, mod_path: &str, design_name: &str, task_name: &str) -> bool {
    if key == task_name {
        return true;
    }
    if key == format!("{design_name}::{task_name}") {
        return true;
    }
    if !mod_path.is_empty() && key == format!("{mod_path}::{design_name}::{task_name}") {
        return true;
    }
    false
}

fn collect_tasks_with_scope(
    unit: &ConcUnit,
) -> Vec<(String, String, String, &concir_dialects::conc::TaskDecl)> {
    let mut out = Vec::new();
    for d in &unit.designs {
        for t in &d.tasks {
            out.push((String::new(), d.name.clone(), t.name.clone(), t));
        }
    }
    for m in &unit.modules {
        collect_tasks_in_module(m, &m.name, &mut out);
    }
    out
}

fn collect_tasks_in_module<'a>(
    module: &'a ModuleDecl,
    mod_path: &str,
    out: &mut Vec<(String, String, String, &'a concir_dialects::conc::TaskDecl)>,
) {
    for item in &module.items {
        if let ModuleItem::Design(d) = item {
            for t in &d.tasks {
                out.push((mod_path.to_string(), d.name.clone(), t.name.clone(), t));
            }
        }
    }
}

pub(crate) struct ScopedDesign<'a> {
    pub module: Option<&'a ModuleDecl>,
    pub design: &'a DesignDecl,
    pub combined_verifies: Vec<VerifyBlock>,
}

pub(crate) fn collect_specs_recursive<'a>(
    unit: &'a ConcUnit,
) -> Vec<&'a concir_dialects::req::SpecDecl> {
    let mut out: Vec<&'a concir_dialects::req::SpecDecl> = unit.specs.iter().collect();
    for m in &unit.modules {
        for item in &m.items {
            if let ModuleItem::Spec(s) = item {
                out.push(s);
            }
        }
    }
    out
}

pub(crate) fn collect_designs_recursive<'a>(unit: &'a ConcUnit) -> Vec<ScopedDesign<'a>> {
    let mut out = Vec::new();
    for d in &unit.designs {
        let mut combined = d.verifies.clone();
        combined.extend(unit.verifies.iter().cloned());
        out.push(ScopedDesign {
            module: None,
            design: d,
            combined_verifies: combined,
        });
    }
    for m in &unit.modules {
        let mod_verifies: Vec<VerifyBlock> = m
            .items
            .iter()
            .filter_map(|it| match it {
                ModuleItem::Verify(v) => Some(v.clone()),
                _ => None,
            })
            .collect();
        for item in &m.items {
            if let ModuleItem::Design(d) = item {
                let mut combined = d.verifies.clone();
                combined.extend(mod_verifies.iter().cloned());
                combined.extend(unit.verifies.iter().cloned());
                out.push(ScopedDesign {
                    module: Some(m),
                    design: d,
                    combined_verifies: combined,
                });
            }
        }
    }
    out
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

fn evaluate_unit_gate3(
    cand: &ConcUnit,
    bounds: ExplorationBounds,
    solver: SolverKind,
) -> (CandidateScore, Option<RepairAdvice>) {
    let mut all_complete = true;
    let mut protocol_passed = 0usize;
    let mut refinement_passed = true;
    let mut first_advice: Option<RepairAdvice> = None;

    for spec in collect_specs_recursive(cand) {
        let pn_req = match lower_req_to_pn(spec) {
            Ok(n) => n,
            Err(diags) => {
                all_complete = false;
                refinement_passed = false;
                set_advice(&mut first_advice, advise_from_diagnostics(cand, &diags));
                continue;
            }
        };
        let g = explore_pn(&pn_req, bounds);
        let rep = verify_pn_obligations(&pn_req, &g, &spec.verifies);
        all_complete &= rep.complete;
        protocol_passed += rep
            .results
            .iter()
            .filter(|r| !r.deferred_to_smt && matches!(r.verdict, Verdict::Pass))
            .count();
        if !matches!(rep.overall, Verdict::Pass) {
            set_advice(&mut first_advice, advise_from_pn_report(cand, &pn_req, &rep));
        }
    }

    for sd in collect_designs_recursive(cand) {
        let refined = if let Some(ref p) = sd.design.refines {
            match cand.find_spec_in_module(p, sd.module) {
                Some(s) => Some(s),
                None => {
                    refinement_passed = false;
                    all_complete = false;
                    set_advice(
                        &mut first_advice,
                        RepairAdvice::new(
                            FailureClass::SchemaInvalid,
                            RepairLoop::Loop2DesignEscalation,
                            format!(
                                "design '{}' refines unresolved spec '{}'",
                                sd.design.name,
                                p.join("::")
                            ),
                            cand,
                        ),
                    );
                    None
                }
            }
        } else {
            None
        };
        let pn_design = match lower_design_to_pn(sd.design, refined) {
            Ok(n) => n,
            Err(diags) => {
                all_complete = false;
                refinement_passed = false;
                set_advice(&mut first_advice, advise_from_diagnostics(cand, &diags));
                continue;
            }
        };
        let g = explore_pn(&pn_design, bounds);
        let rep = verify_pn_obligations(&pn_design, &g, &sd.combined_verifies);
        all_complete &= rep.complete;
        protocol_passed += rep
            .results
            .iter()
            .filter(|r| !r.deferred_to_smt && matches!(r.verdict, Verdict::Pass))
            .count();
        if !matches!(rep.overall, Verdict::Pass) {
            set_advice(
                &mut first_advice,
                advise_from_pn_report(cand, &pn_design, &rep),
            );
        }
        if let Some(spec) = refined {
            match lower_req_to_pn(spec) {
                Ok(pn_req) => {
                    let cfg = RefinementConfig {
                        alphabet_filter: AlphabetFilter::MilestoneOnly,
                        gluing_rules: pn_design.envelope.gluing.clone(),
                        ..RefinementConfig::default()
                    };
                    let ref_rep = check_pn_refinement(&pn_req, &pn_design, &cfg, bounds);
                    all_complete &= ref_rep.complete;
                    if !matches!(ref_rep.verdict, Verdict::Pass) {
                        refinement_passed = false;
                        set_advice(
                            &mut first_advice,
                            advise_from_refinement(cand, &pn_design, &ref_rep),
                        );
                    }
                }
                Err(diags) => {
                    all_complete = false;
                    refinement_passed = false;
                    set_advice(&mut first_advice, advise_from_diagnostics(cand, &diags));
                }
            }
        }

        // Design-time domain SMT verification.
        let cs = extract_design_cs(sd.design);
        let smt_rep =
            verify_domain_invariants_with_options(&cs, &sd.combined_verifies, solver, true);
        match &smt_rep.overall {
            Verdict::Pass => {}
            Verdict::Fail { .. } => {
                if let Some(row) = smt_rep
                    .rows
                    .iter()
                    .find(|r| matches!(r.verdict, Verdict::Fail { .. }))
                {
                    let detail = row.model.as_deref().unwrap_or("counterexample");
                    set_advice(
                        &mut first_advice,
                        advise_from_smt_failure(
                            cand,
                            &row.rule_id,
                            row.exit_kind,
                            detail,
                            row.loc.clone(),
                        ),
                    );
                }
            }
            Verdict::Unknown { reason, .. } => {
                all_complete = false;
                set_advice(
                    &mut first_advice,
                    RepairAdvice::new(
                        FailureClass::SoundnessBoundaryIncomplete,
                        RepairLoop::Loop1LocalCode,
                        format!(
                            "SMT domain check for design '{}' returned Unknown: {reason}",
                            sd.design.name
                        ),
                        cand,
                    ),
                );
            }
        }
    }

    let score = CandidateScore {
        valid_syntax: true,
        preservation_intact: true,
        zero_static_errors: true,
        boundary_complete: all_complete,
        refinement_passed,
        protocol_passed,
    };
    (score, first_advice)
}

fn score_unit(unit: &ConcUnit, bounds: ExplorationBounds, solver: SolverKind) -> CandidateScore {
    let has_static_errors = unit
        .verify_dialect()
        .iter()
        .any(|d| d.severity == Severity::Error);
    if has_static_errors {
        return CandidateScore {
            valid_syntax: true,
            preservation_intact: true,
            zero_static_errors: false,
            boundary_complete: false,
            refinement_passed: false,
            protocol_passed: 0,
        };
    }
    evaluate_unit_gate3(unit, bounds, solver).0
}
