//! Structured LLM-interactive `RepairAdvice` (`concir-repair-advice/2`) with
//! `FusedLoc` causal witness folding and exit-specific SMT guidance.

use std::fmt::Write;

use concir_core::interfaces::{ActionLabel, VerifiableObligationInterface};
use concir_core::loc::Location;
use concir_dialects::cs::{ExitKind, MirFacts};
use concir_dialects::{ConcUnit, RequirementDiffReport};
use concir_pn::{PnModule, PnVerifyReport, RefinementReport};
use serde::{Deserialize, Serialize};

use crate::patch::PatchArtifact;

pub const REPAIR_ADVICE_SCHEMA: &str = "concir-repair-advice/2";

/// Concrete failure class aligned with `ConcPlanVerify`'s diagnostic router.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum FailureClass {
    SchemaInvalid,
    LockOrderDeadlock,
    ProtocolDeadlock,
    RefinementMilestoneOrder,
    RefinementMissingMilestone,
    RefinementGluingViolation,
    RefinementSyncMismatch,
    O1Purity,
    O3DataGuard,
    LockAcrossAwait,
    ToctouSplit,
    DomainInvariantFail(ExitKind),
    RequirementConflict,
    SoundnessBoundaryIncomplete,
    StateSpaceTruncated,
    RequirementWeakened,
    OscillationDetected,
}

/// Target loop tier in the 4-tier repair routing model (`Loop 0..3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairLoop {
    Loop0Auto,
    Loop1LocalCode,
    Loop2DesignEscalation,
    Loop3UserReqClarification,
}

/// Source-level step produced by folding low-level Petri-net micro-transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CausalStep {
    pub seq: usize,
    pub action: String,
    pub label: ActionLabel,
    #[serde(default)]
    pub loc: Location,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req_ids: Vec<String>,
}

/// High-signal, low-token structured advice returned to an LLM/Agent during repair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairAdvice {
    pub schema: String,
    pub failure_class: FailureClass,
    pub target_loop: RepairLoop,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blame_locations: Vec<Location>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folded_causal_witness: Vec<CausalStep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repair_guidance: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub editable_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub must_preserve: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tried_and_failed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_fix: Option<PatchArtifact>,
}

impl RepairAdvice {
    pub fn new(
        failure_class: FailureClass,
        target_loop: RepairLoop,
        summary: impl Into<String>,
        unit: &ConcUnit,
    ) -> Self {
        let mut frozen_scope = Vec::new();
        for s in &unit.specs {
            frozen_scope.push(format!("spec::{}", s.name));
        }
        for v in &unit.verifies {
            let name = v.name.as_deref().unwrap_or("<unnamed>");
            frozen_scope.push(format!("verify::{name}"));
        }
        Self {
            schema: REPAIR_ADVICE_SCHEMA.to_string(),
            failure_class,
            target_loop,
            summary: summary.into(),
            blame_locations: Vec::new(),
            folded_causal_witness: Vec::new(),
            repair_guidance: Vec::new(),
            editable_scope: Vec::new(),
            frozen_scope,
            must_preserve: extract_must_preserve(unit),
            tried_and_failed: Vec::new(),
            auto_fix: None,
        }
    }

    /// Render a compact, deterministic Markdown prompt fragment for an LLM repair turn.
    pub fn to_prompt_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "## Repair Advice ({:?} -> {:?})", self.failure_class, self.target_loop);
        let _ = writeln!(out, "\n**Summary**: {}\n", self.summary);

        if !self.blame_locations.is_empty() {
            out.push_str("### Blame Locations\n");
            for loc in &self.blame_locations {
                let _ = writeln!(out, "- {loc}");
            }
            out.push('\n');
        }
        if !self.folded_causal_witness.is_empty() {
            out.push_str("### Folded Causal Witness\n");
            for st in &self.folded_causal_witness {
                let req_suffix = if st.req_ids.is_empty() {
                    String::new()
                } else {
                    format!(" [{}]", st.req_ids.join(", "))
                };
                let _ = writeln!(out, "{}. `{}` @ {}{}", st.seq, st.action, st.loc, req_suffix);
            }
            out.push('\n');
        }
        if !self.repair_guidance.is_empty() {
            out.push_str("### Repair Guidance\n");
            for g in &self.repair_guidance {
                let _ = writeln!(out, "- {g}");
            }
            out.push('\n');
        }
        if !self.editable_scope.is_empty() {
            out.push_str("### Editable Scope\n");
            for s in &self.editable_scope {
                let _ = writeln!(out, "- `{s}`");
            }
            out.push('\n');
        }
        if !self.frozen_scope.is_empty() {
            out.push_str("### Frozen Scope (DO NOT MODIFY)\n");
            for s in &self.frozen_scope {
                let _ = writeln!(out, "- `{s}`");
            }
            out.push('\n');
        }
        if !self.must_preserve.is_empty() {
            out.push_str("### Must-Preserve Requirements\n");
            for m in &self.must_preserve {
                let _ = writeln!(out, "- {m}");
            }
            out.push('\n');
        }
        if !self.tried_and_failed.is_empty() {
            out.push_str("### Previously Tried & Failed (Do Not Repeat)\n");
            for t in &self.tried_and_failed {
                let _ = writeln!(out, "- {t}");
            }
        }
        out
    }
}

/// Extract all immutable requirement obligations (milestones + verify rules + `@req` tags)
/// from `unit` so every repair prompt explicitly reminds the LLM what must stay intact.
pub fn extract_must_preserve(unit: &ConcUnit) -> Vec<String> {
    let mut out = Vec::new();
    for spec in &unit.specs {
        for ms in &spec.milestones {
            out.push(format!("milestone {}::{} must remain reachable", spec.name, ms.name));
        }
        for vb in &spec.verifies {
            for r in &vb.rules {
                let tags = r.req_tags();
                let tag_str = if tags.is_empty() {
                    String::new()
                } else {
                    format!(" [@req({})]", tags.join(", "))
                };
                out.push(format!("{}{}", r.explain_nl(), tag_str));
            }
        }
    }
    for design in &unit.designs {
        for vb in &design.verifies {
            for r in &vb.rules {
                let tags = r.req_tags();
                let tag_str = if tags.is_empty() {
                    String::new()
                } else {
                    format!(" [@req({})]", tags.join(", "))
                };
                out.push(format!("{}{}", r.explain_nl(), tag_str));
            }
        }
    }
    for vb in &unit.verifies {
        for r in &vb.rules {
            out.push(r.explain_nl());
        }
    }
    out
}

/// Collapse low-level Petri-net transitions into a concise sequence of observable causal steps.
pub fn fold_causal_witness(net: &PnModule, transition_ids: &[usize]) -> Vec<CausalStep> {
    let mut steps = Vec::new();
    for &tid in transition_ids {
        let Some(tr) = net.transitions.get(tid) else {
            continue;
        };
        if matches!(tr.label, ActionLabel::Tau) {
            continue;
        }
        let action = match &tr.label {
            ActionLabel::Milestone(m) => format!("emit {m}"),
            ActionLabel::Sync { op, resource } => format!("{op}({resource})"),
            ActionLabel::FnComplete(f) => format!("complete({f})"),
            ActionLabel::Tau => unreachable!(),
        };
        let req_ids = tr.loc.req_ids().into_iter().map(str::to_string).collect();
        steps.push(CausalStep {
            seq: steps.len() + 1,
            action,
            label: tr.label.clone(),
            loc: tr.loc.clone(),
            req_ids,
        });
    }
    steps
}

/// Synthesize [`RepairAdvice`] from static dialect diagnostics.
pub fn advise_from_diagnostics(
    unit: &ConcUnit,
    diags: &[concir_core::verdict::Diagnostic],
) -> RepairAdvice {
    let first_code = diags.first().map(|d| d.code.as_str()).unwrap_or("");
    let (class, loop_tier) = match first_code {
        "C401" | "C402" => (FailureClass::LockAcrossAwait, RepairLoop::Loop1LocalCode),
        "C501" => (FailureClass::O1Purity, RepairLoop::Loop1LocalCode),
        "C301" | "C302" => (FailureClass::O3DataGuard, RepairLoop::Loop1LocalCode),
        "R001" | "R002" | "R003" | "R004" | "R005" | "R006" | "R007" => {
            (FailureClass::RequirementConflict, RepairLoop::Loop3UserReqClarification)
        }
        _ => (FailureClass::SchemaInvalid, RepairLoop::Loop1LocalCode),
    };
    let summary = diags
        .iter()
        .map(|d| format!("[{}] {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("; ");
    let mut advice = RepairAdvice::new(class, loop_tier, summary, unit);
    advice.blame_locations = diags.iter().map(|d| d.loc.clone()).collect();
    advice.repair_guidance = diags
        .iter()
        .filter_map(|d| d.fix_hint.clone())
        .collect();
    advice
}

/// Synthesize [`RepairAdvice`] from a [`RefinementReport`].
pub fn advise_from_refinement(
    unit: &ConcUnit,
    concrete_net: &PnModule,
    report: &RefinementReport,
) -> RepairAdvice {
    let Some(first) = report.violations.first() else {
        return RepairAdvice::new(
            FailureClass::StateSpaceTruncated,
            RepairLoop::Loop2DesignEscalation,
            "Refinement check did not reach complete PASS (exploration truncated or unsound approximation).",
            unit,
        );
    };
    let class = match first.kind.as_str() {
        "unexpected_milestone_order" => FailureClass::RefinementMilestoneOrder,
        "missing_milestone_capability" => FailureClass::RefinementMissingMilestone,
        "gluing_violation" => FailureClass::RefinementGluingViolation,
        "deadlock_introduced" => FailureClass::ProtocolDeadlock,
        _ => FailureClass::RefinementSyncMismatch,
    };
    let mut advice = RepairAdvice::new(class, RepairLoop::Loop2DesignEscalation, first.message.clone(), unit);
    advice.blame_locations = first.locs.clone();
    advice.folded_causal_witness = fold_causal_witness(concrete_net, &first.trace_transitions);
    advice.repair_guidance = match first.kind.as_str() {
        "unexpected_milestone_order" => vec![
            "Synchronize tasks (e.g. via channel/condvar/lock) so observable milestones obey the refined spec ordering.".into(),
            "Do not remove or rename the milestone emit; enforce causal ordering instead.".into(),
        ],
        "missing_milestone_capability" => vec![
            "Ensure at least one reachable path executes and emits the missing milestone without deadlocking.".into(),
        ],
        "gluing_violation" => vec![
            "Ensure concrete modeled updates preserve the `glue` relation before emitting the milestone.".into(),
        ],
        _ => vec![
            "Inspect the folded causal witness and adjust synchronization inside `design`.".into(),
        ],
    };
    advice
}

/// Synthesize [`RepairAdvice`] from a [`PnVerifyReport`].
pub fn advise_from_pn_report(
    unit: &ConcUnit,
    net: &PnModule,
    report: &PnVerifyReport,
) -> RepairAdvice {
    let is_req_net = unit.specs.iter().any(|s| s.name == net.name);
    let failed = report
        .results
        .iter()
        .find(|r| !r.deferred_to_smt && matches!(r.verdict, concir_core::verdict::Verdict::Fail { .. }));
    if let Some(r) = failed {
        let (class, tier, msg) = if is_req_net {
            (
                FailureClass::RequirementConflict,
                RepairLoop::Loop3UserReqClarification,
                format!("{}: {}", r.id, r.detail),
            )
        } else if r.kind == "deadlock_free" {
            (
                FailureClass::ProtocolDeadlock,
                RepairLoop::Loop2DesignEscalation,
                r.detail.clone(),
            )
        } else {
            (
                FailureClass::RefinementSyncMismatch,
                RepairLoop::Loop2DesignEscalation,
                format!("{}: {}", r.id, r.detail),
            )
        };
        let mut advice = RepairAdvice::new(class, tier, msg, unit);
        advice.blame_locations.push(r.loc.clone());
        if !r.witness_steps.is_empty() {
            advice.folded_causal_witness = r
                .witness_steps
                .iter()
                .filter(|st| !matches!(st.label, ActionLabel::Tau))
                .enumerate()
                .map(|(i, st)| {
                    let action = match &st.label {
                        ActionLabel::Milestone(m) => format!("emit {m}"),
                        ActionLabel::Sync { op, resource } => format!("{op}({resource})"),
                        ActionLabel::FnComplete(f) => format!("complete({f})"),
                        ActionLabel::Tau => unreachable!(),
                    };
                    CausalStep {
                        seq: i + 1,
                        action,
                        label: st.label.clone(),
                        loc: st.loc.clone(),
                        req_ids: st.loc.req_ids().into_iter().map(str::to_string).collect(),
                    }
                })
                .collect();
        }
        return advice;
    }

    let is_truncated = report.boundary.reasons.iter().any(|b| {
        b.kind.contains("truncat")
            || b.kind.contains("bound")
            || b.kind.contains("max_states")
            || b.kind.contains("max_depth")
    });
    if !report.complete && (is_truncated || report.boundary.reasons.is_empty()) {
        let mut advice = RepairAdvice::new(
            FailureClass::StateSpaceTruncated,
            RepairLoop::Loop2DesignEscalation,
            "State-space exploration was truncated; increase bounds before claiming PASS.",
            unit,
        );
        advice
            .repair_guidance
            .push("Increase max_states/max_depth once or tighten bounded domains without weakening verify rules.".into());
        return advice;
    }

    RepairAdvice::new(
        FailureClass::SoundnessBoundaryIncomplete,
        RepairLoop::Loop1LocalCode,
        "Verification did not produce a sound PASS (soundness boundary incomplete).",
        unit,
    )
}

/// Synthesize [`RepairAdvice`] when `diff_requirements` catches dropped or weakened requirements.
pub fn advise_from_requirement_diff(
    baseline: &ConcUnit,
    diff: &RequirementDiffReport,
) -> RepairAdvice {
    let bad: Vec<String> = diff
        .changes
        .iter()
        .filter(|c| {
            matches!(
                c.change,
                concir_dialects::RequirementChangeKind::Dropped
                    | concir_dialects::RequirementChangeKind::Weakened
            )
        })
        .map(|c| format!("{:?} {} `{}` ({})", c.change, c.item_kind, c.name, c.detail))
        .collect();
    let mut advice = RepairAdvice::new(
        FailureClass::RequirementWeakened,
        RepairLoop::Loop1LocalCode,
        format!("Candidate patch modified frozen requirements: {}", bad.join("; ")),
        baseline,
    );
    advice.repair_guidance = vec![
        "Restore all deleted or weakened milestones, glue invariants, and verify rules verbatim.".into(),
        "Fix the concurrency logic inside mutable tasks or @hole blocks instead of relaxing the spec.".into(),
    ];
    advice
}

/// Synthesize exit-kind-specific [`RepairAdvice`] for SMT domain invariant counterexamples.
pub fn advise_from_smt_failure(
    unit: &ConcUnit,
    invariant_id: &str,
    exit_kind: ExitKind,
    model_summary: &str,
    loc: Location,
) -> RepairAdvice {
    let guidance = match exit_kind {
        ExitKind::UnwindExit => vec![
            "Compute updated values with `checked_add`/`checked_sub` or bounds checks BEFORE mutating any guarded field so panics cannot leave partial writes.".into(),
        ],
        ExitKind::EarlyReturnErr => vec![
            "Move validation checks and fallible `?` operations BEFORE mutating any guarded field.".into(),
        ],
        ExitKind::Init => vec![
            "Update the `Mutex::new(...)` / `RwLock::new(...)` constructor initializer so the base case satisfies the invariant.".into(),
        ],
        ExitKind::DropExit | ExitKind::Normal => vec![
            "Restore the domain invariant before releasing the lock guard.".into(),
        ],
    };
    let mut advice = RepairAdvice::new(
        FailureClass::DomainInvariantFail(exit_kind),
        RepairLoop::Loop1LocalCode,
        format!("Invariant '{invariant_id}' failed on {exit_kind:?} exit: {model_summary}"),
        unit,
    );
    advice.blame_locations.push(loc);
    advice.repair_guidance = guidance;
    advice
}

/// Synthesize code-level [`RepairAdvice`] from static Rust [`MirFacts`]
/// (`O1`, `O3`, `lock_across_await`, `toctou_splits`, `soundness_boundary`).
pub fn advise_from_mir_facts(unit: Option<&ConcUnit>, facts: &MirFacts) -> Option<RepairAdvice> {
    let base = unit.cloned().unwrap_or_default();

    if let Some(bad_hole) = facts.o1_purity.iter().find(|p| !p.pure) {
        let mut advice = RepairAdvice::new(
            FailureClass::O1Purity,
            RepairLoop::Loop1LocalCode,
            format!(
                "O1 purity violation: `@hole({})` invokes synchronization/async call(s): {}",
                bad_hole.hole_id,
                bad_hole.chain.join(", ")
            ),
            &base,
        );
        advice.blame_locations.push(bad_hole.loc.clone());
        advice.editable_scope.push(format!("@hole({})", bad_hole.hole_id));
        advice.repair_guidance.push(
            "Remove all lock/channel/condvar/semaphore/spawn/.await calls from inside the `@hole` block; keep only pure sequential logic.".into(),
        );
        return Some(advice);
    }

    if let Some(bad_guard) = facts.o3_data_guards.iter().find(|f| match &f.required_lock {
        Some(req) => !f.definitely_held_locks.contains(req),
        None => false,
    }) {
        let req = bad_guard.required_lock.as_deref().unwrap_or("<lock>");
        let mut advice = RepairAdvice::new(
            FailureClass::O3DataGuard,
            RepairLoop::Loop1LocalCode,
            format!(
                "O3 data-guard violation: {:?} of '{}' without holding required lock '{req}'",
                bad_guard.access_kind, bad_guard.field
            ),
            &base,
        );
        advice.blame_locations.push(bad_guard.loc.clone());
        advice.repair_guidance.push(format!(
            "Move the field inside `Mutex<Guarded_*>` / `RwLock<Guarded_*>` and acquire '{req}' before accessing '{}'.",
            bad_guard.field
        ));
        return Some(advice);
    }

    if let Some(await_fact) = facts.lock_across_await.first() {
        let mut advice = RepairAdvice::new(
            FailureClass::LockAcrossAwait,
            RepairLoop::Loop1LocalCode,
            format!(
                "Blocking guard `{}` held across `.await` in `{}`",
                await_fact.held_guard_type, await_fact.fn_name
            ),
            &base,
        );
        advice.blame_locations.push(await_fact.loc.clone());
        advice.editable_scope.push(format!("fn {}", await_fact.fn_name));
        advice.repair_guidance.push(
            "Copy out needed values and explicitly `drop(guard)` before `.await`, or switch to an async-aware mutex.".into(),
        );
        return Some(advice);
    }

    if let Some(toctou) = facts.toctou_splits.first() {
        let mut advice = RepairAdvice::new(
            FailureClass::ToctouSplit,
            RepairLoop::Loop1LocalCode,
            format!(
                "TOCTOU split in `{}`: value `{}` read under '{}' is reused after releasing and reacquiring '{}'",
                toctou.fn_name, toctou.carried_var, toctou.resource, toctou.resource
            ),
            &base,
        );
        advice.blame_locations.push(toctou.loc.clone());
        advice.editable_scope.push(format!("fn {}", toctou.fn_name));
        advice.repair_guidance.push(format!(
            "Merge the check and update into a single critical section holding '{}', or re-validate `{}` after reacquiring.",
            toctou.resource, toctou.carried_var
        ));
        return Some(advice);
    }

    if !facts.soundness_boundary.complete {
        let details: Vec<String> = facts
            .soundness_boundary
            .reasons
            .iter()
            .map(|r| format!("{}: {}", r.kind, r.detail))
            .collect();
        let mut advice = RepairAdvice::new(
            FailureClass::SoundnessBoundaryIncomplete,
            RepairLoop::Loop1LocalCode,
            format!(
                "Soundness boundary is incomplete (cannot claim PASS): {}",
                details.join("; ")
            ),
            &base,
        );
        advice.blame_locations = facts
            .soundness_boundary
            .reasons
            .iter()
            .map(|r| r.loc.clone())
            .collect();
        advice.repair_guidance.push(
            "Replace `unsafe`, raw pointers, `static mut`, `extern` FFI, or dynamic lock collections with bounded safe Anchor primitives.".into(),
        );
        return Some(advice);
    }

    None
}

/// Convert any JSON report emitted by `concir` (`check`, `verify-req`, `verify-design`,
/// `verify-domain`, `analyze-crate`, `verify-refinement`) into structured [`RepairAdvice`],
/// returning `None` when the report passed cleanly with no errors or incomplete boundaries.
pub fn advise_from_json_report(unit: &ConcUnit, report: &serde_json::Value) -> Option<RepairAdvice> {
    let embedded = report
        .get("advice")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<RepairAdvice>(v.clone()).ok());
    if let Some(ref adv) = embedded
        && !matches!(
            adv.failure_class,
            FailureClass::SoundnessBoundaryIncomplete | FailureClass::StateSpaceTruncated
        )
    {
        return Some(adv.clone());
    }

    // 1. Concrete SMT failures.
    if let Some(rows) = report
        .get("domain_smt")
        .and_then(|d| d.get("rows"))
        .or_else(|| report.get("rows"))
        .and_then(|r| r.as_array())
    {
        for row in rows {
            if row
                .get("verdict")
                .and_then(|v| v.get("status"))
                .and_then(|s| s.as_str())
                == Some("fail")
            {
                let rule_id = row
                    .get("rule_id")
                    .and_then(|s| s.as_str())
                    .unwrap_or("unknown_rule");
                let exit_kind: ExitKind = row
                    .get("exit_kind")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or(ExitKind::Normal);
                let model = row
                    .get("model")
                    .and_then(|s| s.as_str())
                    .unwrap_or("counterexample");
                let loc: Location = row
                    .get("loc")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or(Location::Unknown);
                return Some(advise_from_smt_failure(unit, rule_id, exit_kind, model, loc));
            }
        }
    }

    // 2. Concrete refinement violations (preserving blame locations).
    if let Some(viols) = report
        .get("refinement")
        .and_then(|r| r.get("violations"))
        .or_else(|| report.get("violations"))
        .and_then(|v| v.as_array())
        && let Some(first) = viols.first()
    {
        let kind = first.get("kind").and_then(|s| s.as_str()).unwrap_or("");
        let msg = first
            .get("message")
            .and_then(|s| s.as_str())
            .unwrap_or("refinement failure");
        let class = match kind {
            "unexpected_milestone_order" => FailureClass::RefinementMilestoneOrder,
            "missing_milestone_capability" => FailureClass::RefinementMissingMilestone,
            "gluing_violation" => FailureClass::RefinementGluingViolation,
            "deadlock_introduced" => FailureClass::ProtocolDeadlock,
            _ => FailureClass::RefinementSyncMismatch,
        };
        let mut advice = RepairAdvice::new(class, RepairLoop::Loop2DesignEscalation, msg, unit);
        if let Some(locs) = first.get("locs").and_then(|l| l.as_array()) {
            for lv in locs {
                if let Ok(loc) = serde_json::from_value::<Location>(lv.clone()) {
                    advice.blame_locations.push(loc);
                }
            }
        }
        advice.repair_guidance.push(
            "Adjust synchronization in `design` so refinement holds without weakening any requirement.".into(),
        );
        return Some(advice);
    }

    // 3. Concrete protocol failures (`results` or `protocol.results`).
    if let Some(results) = report
        .get("protocol")
        .and_then(|p| p.get("results"))
        .or_else(|| report.get("results"))
        .and_then(|r| r.as_array())
    {
        for row in results {
            if row
                .get("verdict")
                .and_then(|v| v.get("status"))
                .and_then(|s| s.as_str())
                == Some("fail")
            {
                let id = row.get("id").and_then(|s| s.as_str()).unwrap_or("rule");
                let kind = row.get("kind").and_then(|s| s.as_str()).unwrap_or("");
                let detail = row
                    .get("detail")
                    .and_then(|s| s.as_str())
                    .unwrap_or("protocol failure");
                let loc: Location = row
                    .get("loc")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or(Location::Unknown);
                let class = if kind == "deadlock_free" {
                    FailureClass::ProtocolDeadlock
                } else {
                    FailureClass::RefinementSyncMismatch
                };
                let mut advice = RepairAdvice::new(
                    class,
                    RepairLoop::Loop2DesignEscalation,
                    format!("{id}: {detail}"),
                    unit,
                );
                advice.blame_locations.push(loc);
                return Some(advice);
            }
        }
    }

    // 4. Static diagnostics (`check` report).
    if let Some(diags_val) = report.get("diagnostics")
        && let Ok(diags) =
            serde_json::from_value::<Vec<concir_core::verdict::Diagnostic>>(diags_val.clone())
    {
        let errors: Vec<_> = diags
            .into_iter()
            .filter(|d| d.severity == concir_core::verdict::Severity::Error)
            .collect();
        if !errors.is_empty() {
            return Some(advise_from_diagnostics(unit, &errors));
        }
    }

    // 5. Fallback to embedded Unknown advice if present.
    if let Some(adv) = embedded {
        return Some(adv);
    }

    let overall_status = report
        .get("overall")
        .and_then(|o| o.get("status"))
        .and_then(|s| s.as_str());
    let valid_flag = report.get("valid").and_then(|v| v.as_bool());
    let complete_flag = report.get("complete").and_then(|v| v.as_bool());
    let boundary_complete = report
        .get("soundness_boundary")
        .and_then(|b| b.get("complete"))
        .and_then(|v| v.as_bool());

    if overall_status == Some("pass")
        && complete_flag != Some(false)
        && boundary_complete != Some(false)
    {
        return None;
    }
    if valid_flag == Some(true) && overall_status.is_none() {
        return None;
    }

    let reason = report
        .get("overall")
        .and_then(|o| o.get("witness").or_else(|| o.get("reason")))
        .and_then(|s| s.as_str())
        .unwrap_or("verification did not pass");

    let is_truncated = report
        .get("soundness_boundary")
        .or_else(|| report.get("boundary"))
        .and_then(|b| b.get("reasons"))
        .and_then(|r| r.as_array())
        .is_some_and(|reasons| {
            reasons.iter().any(|r| {
                r.get("kind")
                    .and_then(|k| k.as_str())
                    .is_some_and(|k| k.contains("truncat") || k.contains("bound"))
            })
        })
        || (complete_flag == Some(false) && boundary_complete != Some(false));

    let (class, tier) = if is_truncated {
        (
            FailureClass::StateSpaceTruncated,
            RepairLoop::Loop2DesignEscalation,
        )
    } else if overall_status == Some("unknown") || boundary_complete == Some(false) {
        (
            FailureClass::SoundnessBoundaryIncomplete,
            RepairLoop::Loop1LocalCode,
        )
    } else {
        (
            FailureClass::ProtocolDeadlock,
            RepairLoop::Loop2DesignEscalation,
        )
    };
    Some(RepairAdvice::new(class, tier, reason, unit))
}
