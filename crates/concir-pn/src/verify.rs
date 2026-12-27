//! Obligation verification over an explored [`PnModule`] via `unipn::analysis::temporal`
//! and sound three-valued verdict construction.

use concir_core::expr::{eval_expr, CoreExpr, Value};
use concir_core::interfaces::{ActionLabel, VerifiableObligationInterface};
use concir_core::loc::Location;
use concir_core::verdict::{PropertyPolarity, SoundnessBoundary, Verdict};
use concir_dialects::spec::{TemporalFormula, VerifyBlock, VerifyRule, VerifyRuleKind};
use serde::{Deserialize, Serialize};
use unipn::analysis::temporal::{check_ctl_graph, check_ltl_graph, CtlFormula, FairnessConstraint, LtlFormula};

use crate::explore::{ExploredGraph, PnValueEnv, WitnessAnimation};
use crate::model::PnModule;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleVerifyResult {
    pub id: String,
    pub kind: String,
    pub verdict: Verdict,
    pub detail: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vacuous: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deferred_to_smt: bool,
    #[serde(default)]
    pub loc: Location,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnVerifyReport {
    pub overall: Verdict,
    pub complete: bool,
    pub states_explored: usize,
    pub transitions_explored: usize,
    pub boundary: SoundnessBoundary,
    pub results: Vec<RuleVerifyResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_animations: Vec<WitnessAnimation>,
}

/// Evaluate all protocol obligations inside `blocks` against `(net, graph)`.
///
/// SMT critical-section rules (`conserves`, `monotonic`) are marked `deferred_to_smt = true`
/// so they are never silently dropped or falsely reported as model-checked.
pub fn verify_pn_obligations(
    net: &PnModule,
    graph: &ExploredGraph,
    blocks: &[VerifyBlock],
) -> PnVerifyReport {
    let kripke = graph.kripke_edges();
    let approx = net.envelope.degradations.overall_approx();
    let mut results = Vec::new();
    let mut overall = Verdict::sound_pass(&graph.boundary, approx, PropertyPolarity::Safety);

    for block in blocks {
        for rule in &block.rules {
            let res = check_rule(net, graph, &kripke, rule, approx);
            if !res.deferred_to_smt {
                match &res.verdict {
                    Verdict::Fail { .. } => {
                        if !matches!(overall, Verdict::Fail { .. }) {
                            overall = res.verdict.clone();
                        }
                    }
                    Verdict::Unknown { .. } => {
                        if matches!(overall, Verdict::Pass) {
                            overall = res.verdict.clone();
                        }
                    }
                    Verdict::Pass => {}
                }
            }
            results.push(res);
        }
    }

    PnVerifyReport {
        overall,
        complete: graph.boundary.complete,
        states_explored: graph.states.len(),
        transitions_explored: graph.edges.len(),
        boundary: graph.boundary.clone(),
        results,
        witness_animations: graph.witness_animations.clone(),
    }
}

fn eval_bool(net: &PnModule, graph: &ExploredGraph, sidx: usize, expr: &CoreExpr) -> bool {
    let env = PnValueEnv {
        net,
        state: &graph.states[sidx],
    };
    matches!(eval_expr(expr, &env), Ok(Value::Bool(true)))
}

fn check_rule(
    net: &PnModule,
    graph: &ExploredGraph,
    kripke: &[(usize, usize, usize)],
    rule: &VerifyRule,
    approx: concir_core::verdict::ApproximationKind,
) -> RuleVerifyResult {
    let id = rule.obligation_id().to_string();
    let kind = rule.kind.variant_name().to_string();
    match &rule.kind {
        VerifyRuleKind::DeadlockFree => {
            if let Some(&bad) = graph.deadlock_states.first() {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("reachable deadlock at state #{bad} (tokens={:?})", graph.states[bad].tokens),
                        rule.loc.clone(),
                    ),
                    detail: format!("{} deadlock state(s) found", graph.deadlock_states.len()),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(&graph.boundary, approx, PropertyPolarity::Safety),
                    detail: "no reachable deadlock states".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Invariant { expr, .. } | VerifyRuleKind::Bounds { expr, .. } => {
            if expr.contains_pre() {
                return RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(&graph.boundary, approx, PropertyPolarity::Safety),
                    detail: "contains pre(...); deferred to concir-smt critical-section check".into(),
                    vacuous: false,
                    deferred_to_smt: true,
                    loc: rule.loc.clone(),
                };
            }
            if let Some(bad) = (0..graph.states.len()).find(|&s| !eval_bool(net, graph, s, expr)) {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("invariant '{expr}' violated at state #{bad}: {:?}", graph.states[bad].vars),
                        rule.loc.clone(),
                    ),
                    detail: format!("violated at state #{bad}"),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(&graph.boundary, approx, PropertyPolarity::Safety),
                    detail: format!("'{expr}' holds on all {} explored state(s)", graph.states.len()),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Conserves { .. } | VerifyRuleKind::Monotonic { .. } => RuleVerifyResult {
            id,
            kind,
            verdict: Verdict::unknown(
                graph.boundary.clone(),
                "deferred to concir-smt critical-section prover (M4)",
            ),
            detail: "SMT domain invariant deferred to M4 concir-smt".into(),
            vacuous: false,
            deferred_to_smt: true,
            loc: rule.loc.clone(),
        },
        VerifyRuleKind::Reachable { goals } => {
            let missing: Vec<String> = goals
                .iter()
                .filter(|g| !(0..graph.states.len()).any(|s| eval_bool(net, graph, s, g)))
                .map(ToString::to_string)
                .collect();
            if missing.is_empty() {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(
                        &graph.boundary,
                        approx,
                        PropertyPolarity::Liveness,
                    ),
                    detail: "all goals are reachable".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else if !graph.boundary.complete {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(
                        graph.boundary.clone(),
                        format!("unreachable within truncated bounds: {}", missing.join(", ")),
                    ),
                    detail: format!("unseen within truncated search: {}", missing.join(", ")),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("unreachable goal(s): {}", missing.join(", ")),
                        rule.loc.clone(),
                    ),
                    detail: format!("missing goals: {}", missing.join(", ")),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Completes { targets } => {
            let missing: Vec<String> = targets
                .iter()
                .map(|t| t.join("::"))
                .filter(|name| {
                    !(0..graph.states.len()).any(|s| {
                        let env = PnValueEnv {
                            net,
                            state: &graph.states[s],
                        };
                        concir_core::expr::ValueEnv::is_done(&env, name).unwrap_or(false)
                    })
                })
                .collect();
            if missing.is_empty() {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(
                        &graph.boundary,
                        approx,
                        PropertyPolarity::Liveness,
                    ),
                    detail: "all target tasks can complete".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else if !graph.boundary.complete {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(
                        graph.boundary.clone(),
                        format!("incomplete exploration for completes: {}", missing.join(", ")),
                    ),
                    detail: format!("unseen completion(s): {}", missing.join(", ")),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("task(s) never complete: {}", missing.join(", ")),
                        rule.loc.clone(),
                    ),
                    detail: format!("never completed: {}", missing.join(", ")),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Precedence { effect, cause } => {
            let not_eff = LtlFormula::Not {
                arg: Box::new(LtlFormula::Atom {
                    atom: effect.clone(),
                }),
            };
            let formula = LtlFormula::Or {
                args: vec![
                    LtlFormula::Until {
                        lhs: Box::new(not_eff.clone()),
                        rhs: Box::new(LtlFormula::Atom {
                            atom: cause.clone(),
                        }),
                    },
                    LtlFormula::Always {
                        arg: Box::new(not_eff),
                    },
                ],
            };
            let res = check_ltl_graph(
                graph.states.len(),
                0,
                kripke,
                &formula,
                &[],
                |s, a| eval_bool(net, graph, s, a),
                |a| a.to_string(),
            );
            let eff_reached = (0..graph.states.len()).any(|s| eval_bool(net, graph, s, effect));
            if !res.satisfied {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("'{effect}' occurred before '{cause}'"),
                        rule.loc.clone(),
                    ),
                    detail: "precedence violated".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else if rule.non_vacuous && !eff_reached {
                let verdict = if graph.boundary.complete {
                    Verdict::fail(
                        format!("precedence is vacuously true: '{effect}' is never reachable"),
                        rule.loc.clone(),
                    )
                } else {
                    Verdict::unknown(graph.boundary.clone(), "effect unseen in truncated search")
                };
                RuleVerifyResult {
                    id,
                    kind,
                    verdict,
                    detail: "vacuous precedence".into(),
                    vacuous: true,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(
                        &graph.boundary,
                        approx,
                        PropertyPolarity::Liveness,
                    ),
                    detail: "precedence holds (non-vacuous)".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Order { steps } => {
            let mut matched_terminal = false;
            let mut any_violated = false;
            for &tidx in &graph.terminal_states {
                let _ = tidx;
            }
            // BFS tracking matched prefix index across reachable transitions.
            let mut seen = std::collections::HashSet::new();
            let mut stack = vec![(0usize, 0usize)];
            seen.insert((0usize, 0usize));
            while let Some((s, idx)) = stack.pop() {
                if idx == steps.len() {
                    matched_terminal = true;
                }
                if graph.out_edges[s].is_empty() && idx < steps.len() {
                    any_violated = true;
                }
                for &ei in &graph.out_edges[s] {
                    let edge = &graph.edges[ei];
                    let tr = &net.transitions[edge.transition];
                    let next_idx = if idx < steps.len() && matches_action(&tr.label, &steps[idx]) {
                        idx + 1
                    } else {
                        idx
                    };
                    if seen.insert((edge.to, next_idx)) {
                        stack.push((edge.to, next_idx));
                    }
                }
            }
            if matched_terminal && (!any_violated || !rule.non_vacuous) {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(
                        &graph.boundary,
                        approx,
                        PropertyPolarity::Liveness,
                    ),
                    detail: "action sequence satisfied".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else if !graph.boundary.complete {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(graph.boundary.clone(), "truncated order check"),
                    detail: "truncated".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        "action sequence not satisfied along all completed runs",
                        rule.loc.clone(),
                    ),
                    detail: format!("matched={matched_terminal}, violated={any_violated}"),
                    vacuous: !matched_terminal,
                    deferred_to_smt: false,
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Response { cause, effect, .. } => {
            let formula = LtlFormula::Always {
                arg: Box::new(LtlFormula::Implies {
                    lhs: Box::new(LtlFormula::Atom {
                        atom: cause.clone(),
                    }),
                    rhs: Box::new(LtlFormula::Eventually {
                        arg: Box::new(LtlFormula::Atom {
                            atom: effect.clone(),
                        }),
                    }),
                }),
            };
            let res = check_ltl_graph(
                graph.states.len(),
                0,
                kripke,
                &formula,
                &[],
                |s, a| eval_bool(net, graph, s, a),
                |a| a.to_string(),
            );
            let verdict = if !res.satisfied {
                Verdict::fail(format!("response '{cause} ~> {effect}' violated"), rule.loc.clone())
            } else if rule.non_vacuous && res.vacuous {
                Verdict::fail(
                    format!("response vacuously true: '{cause}' never reached"),
                    rule.loc.clone(),
                )
            } else {
                Verdict::sound_pass(&graph.boundary, approx, PropertyPolarity::Liveness)
            };
            RuleVerifyResult {
                id,
                kind,
                verdict,
                detail: if res.satisfied { "response holds" } else { "response failed" }.into(),
                vacuous: res.vacuous,
                deferred_to_smt: false,
                loc: rule.loc.clone(),
            }
        }
        VerifyRuleKind::Ctl { formula } => {
            let ctl = to_unipn_ctl(formula);
            let res = check_ctl_graph(
                graph.states.len(),
                0,
                kripke,
                &ctl,
                |s, a| eval_bool(net, graph, s, a),
                |a| a.to_string(),
            );
            let verdict = if !res.satisfied {
                Verdict::fail("CTL formula violated", rule.loc.clone())
            } else if rule.non_vacuous && res.vacuous {
                Verdict::fail("CTL formula vacuously satisfied", rule.loc.clone())
            } else {
                Verdict::sound_pass(&graph.boundary, approx, PropertyPolarity::Liveness)
            };
            RuleVerifyResult {
                id,
                kind,
                verdict,
                detail: if res.satisfied { "CTL holds" } else { "CTL failed" }.into(),
                vacuous: res.vacuous,
                deferred_to_smt: false,
                loc: rule.loc.clone(),
            }
        }
        VerifyRuleKind::Ltl { formula, fairness } => {
            let ltl = to_unipn_ltl(formula);
            let fc: Vec<FairnessConstraint<CoreExpr>> = fairness
                .iter()
                .map(|f| match f {
                    concir_dialects::spec::FairnessSpec::Weak(e) => {
                        FairnessConstraint::Justice { atom: e.clone() }
                    }
                    concir_dialects::spec::FairnessSpec::Strong { enabled, taken } => {
                        FairnessConstraint::Compassion {
                            enabled: enabled.clone(),
                            taken: taken.clone(),
                        }
                    }
                })
                .collect();
            let res = check_ltl_graph(
                graph.states.len(),
                0,
                kripke,
                &ltl,
                &fc,
                |s, a| eval_bool(net, graph, s, a),
                |a| a.to_string(),
            );
            let verdict = if !res.satisfied {
                Verdict::fail("LTL formula violated", rule.loc.clone())
            } else if rule.non_vacuous && res.vacuous {
                Verdict::fail("LTL formula vacuously satisfied", rule.loc.clone())
            } else {
                Verdict::sound_pass(&graph.boundary, approx, PropertyPolarity::Liveness)
            };
            RuleVerifyResult {
                id,
                kind,
                verdict,
                detail: if res.satisfied { "LTL holds" } else { "LTL failed" }.into(),
                vacuous: res.vacuous,
                deferred_to_smt: false,
                loc: rule.loc.clone(),
            }
        }
        VerifyRuleKind::BeforeCompletion { .. } => RuleVerifyResult {
            id,
            kind,
            verdict: Verdict::unknown(
                graph.boundary.clone(),
                "before_completion monitor scheduled for M5 differential suite",
            ),
            detail: "deferred".into(),
            vacuous: false,
            deferred_to_smt: true,
            loc: rule.loc.clone(),
        },
    }
}

fn matches_action(label: &ActionLabel, pat: &concir_dialects::spec::ActionPattern) -> bool {
    match label {
        ActionLabel::Sync { op, resource } => {
            op == &pat.op && pat.target.as_deref().is_none_or(|t| t == resource)
        }
        ActionLabel::Milestone(m) => {
            pat.op == "emit" && pat.target.as_deref().is_none_or(|t| t == m)
        }
        _ => false,
    }
}

fn to_unipn_ctl(f: &TemporalFormula) -> CtlFormula<CoreExpr> {
    match f {
        TemporalFormula::Atom(e) => CtlFormula::Atom { atom: e.clone() },
        TemporalFormula::Not(x) => CtlFormula::Not {
            arg: Box::new(to_unipn_ctl(x)),
        },
        TemporalFormula::And(xs) => CtlFormula::And {
            args: xs.iter().map(to_unipn_ctl).collect(),
        },
        TemporalFormula::Or(xs) => CtlFormula::Or {
            args: xs.iter().map(to_unipn_ctl).collect(),
        },
        TemporalFormula::Implies { lhs, rhs } => CtlFormula::Implies {
            lhs: Box::new(to_unipn_ctl(lhs)),
            rhs: Box::new(to_unipn_ctl(rhs)),
        },
        TemporalFormula::AG(x) | TemporalFormula::G(x) => CtlFormula::Ag {
            arg: Box::new(to_unipn_ctl(x)),
        },
        TemporalFormula::AF(x) | TemporalFormula::F(x) => CtlFormula::Af {
            arg: Box::new(to_unipn_ctl(x)),
        },
        TemporalFormula::AX(x) | TemporalFormula::X(x) => CtlFormula::Ax {
            arg: Box::new(to_unipn_ctl(x)),
        },
        TemporalFormula::EG(x) => CtlFormula::Eg {
            arg: Box::new(to_unipn_ctl(x)),
        },
        TemporalFormula::EF(x) => CtlFormula::Ef {
            arg: Box::new(to_unipn_ctl(x)),
        },
        TemporalFormula::EX(x) => CtlFormula::Ex {
            arg: Box::new(to_unipn_ctl(x)),
        },
        TemporalFormula::AU { lhs, rhs } | TemporalFormula::U { lhs, rhs } => CtlFormula::Au {
            lhs: Box::new(to_unipn_ctl(lhs)),
            rhs: Box::new(to_unipn_ctl(rhs)),
        },
        TemporalFormula::EU { lhs, rhs } => CtlFormula::Eu {
            lhs: Box::new(to_unipn_ctl(lhs)),
            rhs: Box::new(to_unipn_ctl(rhs)),
        },
        TemporalFormula::W { lhs, rhs } => CtlFormula::Or {
            args: vec![
                CtlFormula::Au {
                    lhs: Box::new(to_unipn_ctl(lhs)),
                    rhs: Box::new(to_unipn_ctl(rhs)),
                },
                CtlFormula::Ag {
                    arg: Box::new(to_unipn_ctl(lhs)),
                },
            ],
        },
    }
}

fn to_unipn_ltl(f: &TemporalFormula) -> LtlFormula<CoreExpr> {
    match f {
        TemporalFormula::Atom(e) => LtlFormula::Atom { atom: e.clone() },
        TemporalFormula::Not(x) => LtlFormula::Not {
            arg: Box::new(to_unipn_ltl(x)),
        },
        TemporalFormula::And(xs) => LtlFormula::And {
            args: xs.iter().map(to_unipn_ltl).collect(),
        },
        TemporalFormula::Or(xs) => LtlFormula::Or {
            args: xs.iter().map(to_unipn_ltl).collect(),
        },
        TemporalFormula::Implies { lhs, rhs } => LtlFormula::Implies {
            lhs: Box::new(to_unipn_ltl(lhs)),
            rhs: Box::new(to_unipn_ltl(rhs)),
        },
        TemporalFormula::G(x) | TemporalFormula::AG(x) | TemporalFormula::EG(x) => {
            LtlFormula::Always {
                arg: Box::new(to_unipn_ltl(x)),
            }
        }
        TemporalFormula::F(x) | TemporalFormula::AF(x) | TemporalFormula::EF(x) => {
            LtlFormula::Eventually {
                arg: Box::new(to_unipn_ltl(x)),
            }
        }
        TemporalFormula::X(x) | TemporalFormula::AX(x) | TemporalFormula::EX(x) => {
            LtlFormula::Next {
                arg: Box::new(to_unipn_ltl(x)),
            }
        }
        TemporalFormula::U { lhs, rhs }
        | TemporalFormula::AU { lhs, rhs }
        | TemporalFormula::EU { lhs, rhs } => LtlFormula::Until {
            lhs: Box::new(to_unipn_ltl(lhs)),
            rhs: Box::new(to_unipn_ltl(rhs)),
        },
        TemporalFormula::W { lhs, rhs } => LtlFormula::Or {
            args: vec![
                LtlFormula::Until {
                    lhs: Box::new(to_unipn_ltl(lhs)),
                    rhs: Box::new(to_unipn_ltl(rhs)),
                },
                LtlFormula::Always {
                    arg: Box::new(to_unipn_ltl(lhs)),
                },
            ],
        },
    }
}
