//! High-level domain invariant verification across `InitState`s and `CriticalSection`s.

use std::collections::{BTreeMap, BTreeSet};

use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::{ApproximationKind, PropertyPolarity, SoundnessBoundary, Verdict};
use concir_dialects::cs::{CsModule, ExitKind, InitState};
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

    // Collect known field types across all critical sections for framing unheld locks (SMT-1).
    let mut known_types: BTreeMap<String, Type> = BTreeMap::new();
    for sec in &cs.sections {
        for (k, ty) in &sec.inputs {
            known_types.entry(k.clone()).or_insert_with(|| ty.clone());
        }
    }
    let known_locks: BTreeSet<String> = cs
        .initializations
        .iter()
        .map(|i| i.lock.clone())
        .chain(cs.sections.iter().flat_map(|s| s.locks.iter().cloned()))
        .collect();

    // Build merged multi-lock InitState views grouped by constructor function (SMT-2).
    let mut merged_inits: Vec<InitState> = Vec::new();
    let mut by_fn: BTreeMap<String, Vec<&InitState>> = BTreeMap::new();
    for init in &cs.initializations {
        by_fn.entry(init.function.clone()).or_default().push(init);
    }
    for (func, group) in &by_fn {
        if group.len() > 1 {
            let mut values = BTreeMap::new();
            let mut complete = true;
            for g in group {
                for (k, v) in &g.values {
                    values.insert(k.clone(), v.clone());
                }
                complete &= g.complete;
            }
            merged_inits.push(InitState {
                function: func.clone(),
                lock: group
                    .iter()
                    .map(|g| g.lock.as_str())
                    .collect::<Vec<_>>()
                    .join("+"),
                values,
                complete,
                loc: group[0].loc.clone(),
            });
        }
    }
    let all_init_vars: BTreeSet<String> = cs
        .initializations
        .iter()
        .flat_map(|i| i.values.keys().cloned())
        .collect();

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
                let init_candidates: Vec<&InitState> = if scope.len() > 1 {
                    merged_inits
                        .iter()
                        .chain(cs.initializations.iter())
                        .collect()
                } else {
                    cs.initializations
                        .iter()
                        .chain(merged_inits.iter())
                        .collect()
                };
                for init in init_candidates {
                    let scope_match = scope.is_empty()
                        || if init.lock.contains('+') {
                            let locks: BTreeSet<&str> = init.lock.split('+').collect();
                            scope.iter().all(|s| locks.contains(s.as_str()))
                        } else {
                            scope.contains(&init.lock)
                        };
                    if !scope_match {
                        continue;
                    }
                    let available: BTreeSet<String> = init.values.keys().cloned().collect();
                    let q_expr = qualify_rule_expr(expr, scope, &available);
                    let referenced = collect_expr_vars(&q_expr);
                    let vars_covered = referenced.iter().all(|v| available.contains(v));
                    if !vars_covered {
                        if !init.complete && (require_init || scope.contains(&init.lock)) {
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
                    if !init.complete {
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
                        if scope.len() > 1 || init.lock.contains('+') {
                            break;
                        }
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
                    if init.lock.contains('+') {
                        break;
                    }
                }
                if !matched_init {
                    let ref_all = collect_expr_vars(&qualify_rule_expr(expr, scope, &all_init_vars));
                    if ref_all.is_empty() {
                        // Constant non-relational rule (e.g. `invariant bad: false`) must be evaluated even without InitState.
                        let dummy_init = InitState {
                            function: "<const_rule>".into(),
                            lock: scope.join("+"),
                            values: BTreeMap::new(),
                            complete: true,
                            loc: rule.loc.clone(),
                        };
                        let row = check_init_row(
                            &dummy_init,
                            rule,
                            &rule_id,
                            &rule_kind,
                            solver,
                            &boundary,
                            &mut solver_used,
                        );
                        rows.push(row);
                    } else if require_init {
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
            }

            // 2. Inductive critical-section exit-path checks.
            let mut matched_any_section = false;
            for section in &cs.sections {
                let scope_match =
                    scope.is_empty() || scope.iter().any(|s| section.locks.contains(s));
                if !scope_match {
                    continue;
                }
                let mut combined_inputs = section.inputs.clone();
                let mut known_or_section: BTreeSet<String> = known_types.keys().cloned().collect();
                known_or_section.extend(combined_inputs.keys().cloned());
                let q_expr = qualify_rule_expr(expr, scope, &known_or_section);
                let referenced = collect_expr_vars(&q_expr);

                // Frame variables from unheld locks whose types are known (SMT-1).
                let mut missing_held_or_unknown = Vec::new();
                for v in &referenced {
                    if combined_inputs.contains_key(v) {
                        continue;
                    }
                    let held_prefix = section
                        .locks
                        .iter()
                        .any(|lk| v.starts_with(&format!("{lk}.")));
                    if !held_prefix && let Some(ty) = known_types.get(v) {
                        combined_inputs.insert(v.clone(), ty.clone());
                    } else {
                        missing_held_or_unknown.push(v.clone());
                    }
                }
                if !missing_held_or_unknown.is_empty() {
                    if scope.iter().any(|s| section.locks.contains(s)) {
                        matched_any_section = true;
                        rows.push(DomainCheckRow {
                            rule_id: rule_id.clone(),
                            rule_kind: rule_kind.clone(),
                            function: section.function.clone(),
                            exit_kind: ExitKind::Normal,
                            verdict: Verdict::unknown(
                                boundary.clone(),
                                format!(
                                    "missing variable(s) {:?} in section '{}' for rule '{rule_id}'",
                                    missing_held_or_unknown, section.function
                                ),
                            ),
                            model: None,
                            smt2: String::new(),
                            loc: section.loc.clone(),
                        });
                    }
                    continue;
                }
                matched_any_section = true;
                let mut framed_section = section.clone();
                framed_section.inputs = combined_inputs;
                let q_rule = with_domain_expr(rule, q_expr);
                let mut section_failed = false;
                match encode_section_exit_queries(&framed_section, &q_rule) {
                    Ok(queries) => {
                        for (exit_kind, smt2) in queries {
                            let (used, status) = run_smt2(&smt2, solver);
                            if solver_used.is_empty() || used != "none" {
                                solver_used = used;
                            }
                            let (verdict, model) = status_to_verdict(
                                status,
                                &boundary,
                                &rule_id,
                                exit_kind,
                                &rule.loc,
                            );
                            if matches!(verdict, Verdict::Fail { .. }) {
                                section_failed = true;
                            }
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
                // Never claim Pass when a critical section is marked incomplete (SMT-6 / PASS-2 / MIR-4).
                if !section.complete && !section_failed {
                    let mut sec_bnd = boundary.clone();
                    sec_bnd.push_reason(
                        "incomplete_critical_section",
                        format!(
                            "critical section '{}' is incomplete for rule '{rule_id}'",
                            section.function
                        ),
                        section.loc.clone(),
                    );
                    rows.push(DomainCheckRow {
                        rule_id: rule_id.clone(),
                        rule_kind: rule_kind.clone(),
                        function: section.function.clone(),
                        exit_kind: ExitKind::Normal,
                        verdict: Verdict::unknown(
                            sec_bnd,
                            format!(
                                "critical section '{}' contains unmodeled constructs",
                                section.function
                            ),
                        ),
                        model: None,
                        smt2: String::new(),
                        loc: section.loc.clone(),
                    });
                }
            }

            // Detect rules whose scoped lock(s) or referenced vars do not exist anywhere in `cs` (SMT-2).
            if !matched_any_section {
                let scope_known = scope.is_empty() || scope.iter().all(|s| known_locks.contains(s));
                let known_vars: BTreeSet<String> = known_types
                    .keys()
                    .cloned()
                    .chain(all_init_vars.iter().cloned())
                    .collect();
                let q_vars = collect_expr_vars(&qualify_rule_expr(expr, scope, &known_vars));
                let vars_exist = q_vars.iter().all(|v| known_vars.contains(v));
                if !scope_known || (!q_vars.is_empty() && !vars_exist) {
                    let mut miss_bnd = boundary.clone();
                    miss_bnd.push_reason(
                        "unmatched_domain_rule",
                        format!("rule '{rule_id}' references unknown lock or field"),
                        rule.loc.clone(),
                    );
                    rows.push(DomainCheckRow {
                        rule_id: rule_id.clone(),
                        rule_kind: rule_kind.clone(),
                        function: "<unmatched_rule>".into(),
                        exit_kind: ExitKind::Normal,
                        verdict: Verdict::unknown(
                            miss_bnd,
                            format!("domain rule '{rule_id}' matched no modeled fields or locks"),
                        ),
                        model: None,
                        smt2: String::new(),
                        loc: rule.loc.clone(),
                    });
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
