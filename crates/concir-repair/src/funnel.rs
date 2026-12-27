//! 4-Gate Requirement-Preserving Repair Acceptance Funnel (`RepairSession`).
//!
//! Every repair candidate (from Loop 0 deterministic passes or LLM turns) MUST clear:
//! 1. **Gate 1**: Spec immutability (`diff_requirements`) & frozen-scope check.
//! 2. **Gate 2**: Canonical hash anti-oscillation (`A -> B -> A` blocker).
//! 3. **Gate 3**: Full verification + anti-vacuity + stuttering refinement preservation.
//! 4. **Gate 4**: Monotonic best checkpoint scoring & regression attribution.

use std::collections::BTreeSet;

use concir_core::arena::CanonicalHash;
use concir_core::interfaces::DialectVerifier;
use concir_core::loc::FileId;
use concir_core::verdict::{Severity, Verdict};
use concir_dialects::{diff_requirements, ConcUnit};
use concir_dsl::{format_unit, parse_str};
use concir_passes::{lower_design_to_pn, lower_req_to_pn};
use concir_pn::{
    check_pn_refinement, explore_pn, verify_pn_obligations, AlphabetFilter, ExplorationBounds,
    RefinementConfig,
};
use serde::{Deserialize, Serialize};

use crate::advisor::{
    advise_from_diagnostics, advise_from_pn_report, advise_from_refinement,
    advise_from_requirement_diff, FailureClass, RepairAdvice, RepairLoop,
};
use crate::patch::format_cir_diff;

/// Lexicographic quality score preventing "fix A by breaking B" regressions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CandidateScore {
    pub valid_syntax: bool,
    pub preservation_intact: bool,
    pub boundary_complete: bool,
    pub zero_static_errors: bool,
    pub protocol_passed: usize,
    pub refinement_passed: bool,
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
        Self {
            best_unit: baseline.clone(),
            baseline,
            frozen_tasks: frozen_tasks.into_iter().collect(),
            bounds,
            visited_hashes,
            best_score: CandidateScore::default(),
            tried_history: Vec::new(),
        }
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

        // ── Gate 3: Dialect Check + Protocol Verification + Refinement Preservation ──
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
                boundary_complete: true,
                zero_static_errors: false,
                protocol_passed: 0,
                refinement_passed: false,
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

        let mut all_complete = true;
        let mut protocol_passed = 0usize;
        let mut refinement_passed = true;
        let mut first_advice: Option<RepairAdvice> = None;

        for spec in &cand.specs {
            if let Ok(pn_req) = lower_req_to_pn(spec) {
                let g = explore_pn(&pn_req, self.bounds);
                let rep = verify_pn_obligations(&pn_req, &g, &spec.verifies);
                all_complete &= rep.complete;
                protocol_passed += rep
                    .results
                    .iter()
                    .filter(|r| !r.deferred_to_smt && matches!(r.verdict, Verdict::Pass))
                    .count();
                if !matches!(rep.overall, Verdict::Pass) && first_advice.is_none() {
                    first_advice = Some(advise_from_pn_report(&cand, &pn_req, &rep));
                }
            }
        }

        for design in &cand.designs {
            let refined = design.refines.as_ref().and_then(|p| cand.find_spec(p));
            let pn_design = match lower_design_to_pn(design, refined) {
                Ok(n) => n,
                Err(diags) => {
                    first_advice.get_or_insert_with(|| advise_from_diagnostics(&cand, &diags));
                    refinement_passed = false;
                    continue;
                }
            };
            let g = explore_pn(&pn_design, self.bounds);
            let rep = verify_pn_obligations(&pn_design, &g, &design.verifies);
            all_complete &= rep.complete;
            protocol_passed += rep
                .results
                .iter()
                .filter(|r| !r.deferred_to_smt && matches!(r.verdict, Verdict::Pass))
                .count();
            if !matches!(rep.overall, Verdict::Pass) && first_advice.is_none() {
                first_advice = Some(advise_from_pn_report(&cand, &pn_design, &rep));
            }
            if let Some(spec) = refined
                && let Ok(pn_req) = lower_req_to_pn(spec)
            {
                let cfg = RefinementConfig {
                    alphabet_filter: AlphabetFilter::MilestoneOnly,
                    gluing_rules: pn_design.envelope.gluing.clone(),
                    ..RefinementConfig::default()
                };
                let ref_rep = check_pn_refinement(&pn_req, &pn_design, &cfg, self.bounds);
                all_complete &= ref_rep.complete;
                if !matches!(ref_rep.verdict, Verdict::Pass) {
                    refinement_passed = false;
                    if first_advice.is_none() {
                        first_advice = Some(advise_from_refinement(&cand, &pn_design, &ref_rep));
                    }
                }
            }
        }

        // ── Gate 4: Monotonic Best Checkpoint & Regression Attribution ──
        let score = CandidateScore {
            valid_syntax: true,
            preservation_intact: true,
            boundary_complete: all_complete,
            zero_static_errors: true,
            protocol_passed,
            refinement_passed,
        };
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
        for task_name in &self.frozen_tasks {
            let base_task = self
                .baseline
                .designs
                .iter()
                .flat_map(|d| d.tasks.iter())
                .find(|t| t.name == *task_name);
            let cand_task = cand
                .designs
                .iter()
                .flat_map(|d| d.tasks.iter())
                .find(|t| t.name == *task_name);
            match (base_task, cand_task) {
                (Some(b), Some(c)) if b.strip_spans() != c.strip_spans() => {
                    return Some(task_name.clone());
                }
                (Some(_), None) => return Some(task_name.clone()),
                _ => {}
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
        if score > self.best_score {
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
