//! High-level domain invariant verification across `InitState`s and `CriticalSection`s.

use std::collections::BTreeSet;

use concir_core::loc::Location;
use concir_core::verdict::{ApproximationKind, PropertyPolarity, SoundnessBoundary, Verdict};
use concir_dialects::cs::{CsModule, ExitKind};
use concir_dialects::spec::{VerifyBlock, VerifyRule};
use serde::{Deserialize, Serialize};

use crate::encode::{
    collect_expr_vars, encode_init_query, encode_section_exit_queries, qualify_rule_expr,
    rule_domain_expr, with_domain_expr,
};
use crate::solver::{run_smt2, SolverKind, SolverStatus};

/// One individual SMT proof obligation result (`Init` or critical-section exit path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainCheckRow {
    pub rule_id: String,
    pub rule_kind: String,
    pub function: String,
    pub exit_kind: ExitKind,
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub smt2: String,
    #[serde(default)]
    pub loc: Location,
}

/// Complete SMT verification summary for a [`CsModule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainVerifyReport {
    pub overall: Verdict,
    pub solver_used: String,
    pub rows: Vec<DomainCheckRow>,
}

/// Prove all SMT-eligible domain rules (`conserves`, `bounds`, `monotonic`, `invariant`)
/// across all matching `InitState`s and `CriticalSection`s in `cs`.
pub fn verify_domain_invariants(
    cs: &CsModule,
    blocks: &[VerifyBlock],
    solver: SolverKind,
) -> DomainVerifyReport {
    verify_domain_invariants_with_options(cs, blocks, solver, false)
}

/// Prove all SMT-eligible domain rules with optional `require_init` enforcement
/// (Track A / Stage 4 reject non-relational rules missing a complete constructor `InitState`).
pub fn verify_domain_invariants_with_options(
    cs: &CsModule,
    blocks: &[VerifyBlock],
    solver: SolverKind,
    require_init: bool,
) -> DomainVerifyReport {
    let mut rows = Vec::new();
    let mut solver_used = String::new();
    let boundary = cs.facts.soundness_boundary.clone();

    for block in blocks {
        for rule in &block.rules {
            let Some(expr) = rule_domain_expr(rule) else {
                continue;
            };
            let scope = rule.kind.scope();
            let rule_id = rule.stable_key();
            let rule_kind = rule.kind.variant_name().to_string();

            // 1. Base-case `InitState` checks (only for non-relational rules).
            if !expr.contains_pre() {
                let mut matched_init = false;
                for init in &cs.initializations {
                    let scope_match = scope.is_empty() || scope.contains(&init.lock);
                    if !scope_match {
                        continue;
                    }
                    let available: BTreeSet<String> = init.values.keys().cloned().collect();
                    let q_expr = qualify_rule_expr(expr, scope, &available);
                    let referenced = collect_expr_vars(&q_expr);
                    let vars_covered =
                        !referenced.is_empty() && referenced.iter().all(|v| available.contains(v));
                    if !vars_covered {
                        if require_init && !init.complete && !scope.is_empty() {
                            matched_init = true;
                            rows.push(DomainCheckRow {
                                rule_id: rule_id.clone(),
                                rule_kind: rule_kind.clone(),
                                function: init.function.clone(),
                                exit_kind: ExitKind::Init,
                                verdict: Verdict::unknown(
                                    boundary.clone(),
                                    format!(
                                        "incomplete InitState constructor for lock '{}' while checking rule '{rule_id}'",
                                        init.lock
                                    ),
                                ),
                                model: None,
                                smt2: String::new(),
                                loc: init.loc.clone(),
                            });
                        }
                        continue;
                    }
                    matched_init = true;
                    if require_init && !init.complete {
                        rows.push(DomainCheckRow {
                            rule_id: rule_id.clone(),
                            rule_kind: rule_kind.clone(),
                            function: init.function.clone(),
                            exit_kind: ExitKind::Init,
                            verdict: Verdict::unknown(
                                boundary.clone(),
                                format!(
                                    "incomplete InitState constructor for lock '{}' while checking rule '{rule_id}'",
                                    init.lock
                                ),
                            ),
                            model: None,
                            smt2: String::new(),
                            loc: init.loc.clone(),
                        });
                        continue;
                    }
                    let q_rule = with_domain_expr(rule, q_expr);
                    let row = check_init_row(
                        init,
                        &q_rule,
                        &rule_id,
                        &rule_kind,
                        solver,
                        &boundary,
                        &mut solver_used,
                    );
                    rows.push(row);
                }
                if require_init && !matched_init {
                    rows.push(DomainCheckRow {
                        rule_id: rule_id.clone(),
                        rule_kind: rule_kind.clone(),
                        function: "<missing_init>".to_string(),
                        exit_kind: ExitKind::Init,
                        verdict: Verdict::fail(
                            format!("missing InitState constructor for domain rule '{rule_id}'"),
                            rule.loc.clone(),
                        ),
                        model: None,
                        smt2: String::new(),
                        loc: rule.loc.clone(),
                    });
                }
            }

            // 2. Inductive critical-section exit-path checks.
            for section in &cs.sections {
                let scope_match = scope.is_empty() || scope.iter().any(|s| section.locks.contains(s));
                if !scope_match {
                    continue;
                }
                let available: BTreeSet<String> = section.inputs.keys().cloned().collect();
                let q_expr = qualify_rule_expr(expr, scope, &available);
                let referenced = collect_expr_vars(&q_expr);
                let vars_covered =
                    !referenced.is_empty() && referenced.iter().all(|v| available.contains(v));
                if !vars_covered {
                    continue;
                }
                let q_rule = with_domain_expr(rule, q_expr);
                match encode_section_exit_queries(section, &q_rule) {
                    Ok(queries) => {
                        for (exit_kind, smt2) in queries {
                            let (used, status) = run_smt2(&smt2, solver);
                            if solver_used.is_empty() || used != "none" {
                                solver_used = used;
                            }
                            let (verdict, model) = status_to_verdict(status, &boundary, &rule_id, exit_kind, &rule.loc);
                            rows.push(DomainCheckRow {
                                rule_id: rule_id.clone(),
                                rule_kind: rule_kind.clone(),
                                function: section.function.clone(),
                                exit_kind,
                                verdict,
                                model,
                                smt2,
                                loc: section.loc.clone(),
                            });
                        }
                    }
                    Err(e) => {
                        rows.push(DomainCheckRow {
                            rule_id: rule_id.clone(),
                            rule_kind: rule_kind.clone(),
                            function: section.function.clone(),
                            exit_kind: ExitKind::Normal,
                            verdict: Verdict::unknown(boundary.clone(), e),
                            model: None,
                            smt2: String::new(),
                            loc: section.loc.clone(),
                        });
                    }
                }
            }
        }
    }

    let mut overall = Verdict::sound_pass(&boundary, ApproximationKind::Exact, PropertyPolarity::Safety);
    for row in &rows {
        match &row.verdict {
            Verdict::Fail { .. } => {
                if !matches!(overall, Verdict::Fail { .. }) {
                    overall = row.verdict.clone();
                }
            }
            Verdict::Unknown { .. } => {
                if matches!(overall, Verdict::Pass) {
                    overall = row.verdict.clone();
                }
            }
            Verdict::Pass => {}
        }
    }

    if solver_used.is_empty() {
        solver_used = "none".to_string();
    }
    DomainVerifyReport {
        overall,
        solver_used,
        rows,
    }
}

fn check_init_row(
    init: &concir_dialects::cs::InitState,
    rule: &VerifyRule,
    rule_id: &str,
    rule_kind: &str,
    solver: SolverKind,
    boundary: &SoundnessBoundary,
    solver_used: &mut String,
) -> DomainCheckRow {
    match encode_init_query(init, rule) {
        Ok(smt2) => {
            let (used, status) = run_smt2(&smt2, solver);
            if solver_used.is_empty() || used != "none" {
                *solver_used = used;
            }
            let (verdict, model) = status_to_verdict(status, boundary, rule_id, ExitKind::Init, &init.loc);
            DomainCheckRow {
                rule_id: rule_id.to_string(),
                rule_kind: rule_kind.to_string(),
                function: init.function.clone(),
                exit_kind: ExitKind::Init,
                verdict,
                model,
                smt2,
                loc: init.loc.clone(),
            }
        }
        Err(e) => DomainCheckRow {
            rule_id: rule_id.to_string(),
            rule_kind: rule_kind.to_string(),
            function: init.function.clone(),
            exit_kind: ExitKind::Init,
            verdict: Verdict::unknown(boundary.clone(), e),
            model: None,
            smt2: String::new(),
            loc: init.loc.clone(),
        },
    }
}

fn status_to_verdict(
    status: SolverStatus,
    boundary: &SoundnessBoundary,
    rule_id: &str,
    exit_kind: ExitKind,
    loc: &Location,
) -> (Verdict, Option<String>) {
    match status {
        SolverStatus::Unsat => (
            Verdict::sound_pass(boundary, ApproximationKind::Exact, PropertyPolarity::Safety),
            None,
        ),
        SolverStatus::Sat { model } => (
            Verdict::fail(
                format!("domain invariant '{rule_id}' violated on {exit_kind:?} exit"),
                loc.clone(),
            ),
            Some(model),
        ),
        SolverStatus::Unknown { reason } | SolverStatus::Unavailable { reason } => {
            (Verdict::unknown(boundary.clone(), reason), None)
        }
    }
}
