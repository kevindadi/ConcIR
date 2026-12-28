//! Obligation verification over an explored [`PnModule`] via `unipn::analysis::temporal`
//! and sound three-valued verdict construction.

use std::collections::{BTreeMap, BTreeSet};

use concir_core::expr::{eval_expr, CoreExpr, EvalError, Value, ValueEnv};
use concir_core::interfaces::{ActionLabel, VerifiableObligationInterface};
use concir_core::loc::Location;
use concir_core::verdict::{ApproximationKind, PropertyPolarity, SoundnessBoundary, Verdict};
use concir_dialects::spec::{TemporalFormula, VerifyBlock, VerifyRule, VerifyRuleKind};
use serde::{Deserialize, Serialize};
use unipn::analysis::temporal::{
    ActionAtomEvaluator, AtomEvaluator, BuiltinCtlChecker, BuiltinLtlChecker,
    BuiltinPastLtlChecker, CtlChecker, CtlFormula, FairnessConstraint, LassoTrace, LtlChecker,
    LtlFormula, PastLtlChecker, PastLtlFormula, TemporalError,
};
use unipn::analysis::{ActionTransition, StateGraph};

use crate::explore::{
    make_witness_step, state_has_active_control, ExploredGraph, PnState, PnValueEnv,
    WitnessAnimation, WitnessStep,
};
use crate::model::PnModule;

/// Atomic proposition oracle backed by any [`StateGraph`] whose states are [`PnState`].
pub struct PnAtomEvaluator<'a, G: StateGraph<State = PnState>> {
    pub net: &'a PnModule,
    pub graph: &'a G,
}

impl<G: StateGraph<State = PnState>> AtomEvaluator<CoreExpr> for PnAtomEvaluator<'_, G> {
    fn eval_state(&self, state: usize, atom: &CoreExpr) -> bool {
        self.graph
            .state(state)
            .is_some_and(|st| eval_bool_state(self.net, st, atom))
    }

    fn format_atom(&self, atom: &CoreExpr) -> String {
        atom.to_string()
    }
}

impl<G: StateGraph<State = PnState>> ActionAtomEvaluator<G::Action, CoreExpr>
    for PnAtomEvaluator<'_, G>
{
    fn eval_action_step(
        &self,
        from: usize,
        _action: &G::Action,
        _to: usize,
        atom: &CoreExpr,
    ) -> bool {
        self.eval_state(from, atom)
    }
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_steps: Vec<WitnessStep>,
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

/// Evaluate all protocol obligations inside `blocks` against `(net, graph)`
/// using UniPN's built-in CTL, LTL, and past-time LTL checkers.
///
/// SMT critical-section rules (`conserves`, `monotonic`) are marked `deferred_to_smt = true`
/// so they are never silently dropped or falsely reported as model-checked.
pub fn verify_pn_obligations(
    net: &PnModule,
    graph: &ExploredGraph,
    blocks: &[VerifyBlock],
) -> PnVerifyReport {
    verify_pn_obligations_with(
        net,
        graph,
        &graph.boundary,
        &graph.witness_animations,
        blocks,
        &BuiltinCtlChecker,
        &BuiltinLtlChecker,
        &BuiltinPastLtlChecker,
    )
}

/// Evaluate all protocol obligations inside `blocks` against any [`StateGraph`]
/// using caller-supplied [`CtlChecker`], [`LtlChecker`], and [`PastLtlChecker`]
/// implementations.
#[allow(clippy::too_many_arguments)]
pub fn verify_pn_obligations_with<G, C, L, P>(
    net: &PnModule,
    graph: &G,
    boundary: &SoundnessBoundary,
    witness_animations: &[WitnessAnimation],
    blocks: &[VerifyBlock],
    ctl_checker: &C,
    ltl_checker: &L,
    past_checker: &P,
) -> PnVerifyReport
where
    G: StateGraph<State = PnState>,
    G::Action: ActionTransition,
    C: CtlChecker<G>,
    L: LtlChecker<G>,
    P: PastLtlChecker<G>,
{
    let mut effective_boundary = boundary.clone();
    if graph.is_truncated() && effective_boundary.complete {
        effective_boundary.push_reason(
            "state_space_truncated",
            "state graph reported truncation",
            Location::Unknown,
        );
    }
    let eval = PnAtomEvaluator { net, graph };
    let approx = net.envelope.degradations.overall_approx();
    let mut results = Vec::new();
    let mut overall = Verdict::sound_pass(&effective_boundary, approx, PropertyPolarity::Safety);

    for block in blocks {
        for rule in &block.rules {
            let res = check_rule(
                net,
                graph,
                &effective_boundary,
                &eval,
                ctl_checker,
                ltl_checker,
                past_checker,
                rule,
                approx,
            );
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
        complete: effective_boundary.complete,
        states_explored: graph.state_count(),
        transitions_explored: graph.edge_count(),
        boundary: effective_boundary,
        results,
        witness_animations: witness_animations.to_vec(),
    }
}

fn eval_bool_checked_state(
    net: &PnModule,
    state: &PnState,
    expr: &CoreExpr,
) -> Result<bool, EvalError> {
    let env = PnValueEnv { net, state };
    match eval_expr(expr, &env)? {
        Value::Bool(b) => Ok(b),
        other => Err(EvalError::TypeMismatch(format!(
            "expected Bool predicate, got {other:?}"
        ))),
    }
}

fn eval_bool_state(net: &PnModule, state: &PnState, expr: &CoreExpr) -> bool {
    matches!(eval_bool_checked_state(net, state, expr), Ok(true))
}

fn action_trace_to_steps<A: ActionTransition>(net: &PnModule, actions: &[A]) -> Vec<WitnessStep> {
    actions
        .iter()
        .filter_map(|act| net.transitions.get(act.transition_id().index()))
        .map(make_witness_step)
        .collect()
}

/// Decode a CTL/LTL [`LassoTrace`] whose `prefix_edges` and `cycle_edges` store
/// `TransitionId::index()` values.
fn lasso_transition_steps(net: &PnModule, trace: &LassoTrace) -> Vec<WitnessStep> {
    trace
        .prefix_edges
        .iter()
        .chain(trace.cycle_edges.iter())
        .filter_map(|&tr_idx| net.transitions.get(tr_idx))
        .map(make_witness_step)
        .collect()
}

/// Decode a past-time LTL [`LassoTrace`] whose `prefix_edges` store 0-based
/// local indices into `graph.out_edges_vec(src)`.
fn past_lasso_witness_steps<G>(
    net: &PnModule,
    graph: &G,
    trace: &LassoTrace,
) -> Vec<WitnessStep>
where
    G: StateGraph,
    G::Action: ActionTransition,
{
    let mut steps = Vec::new();
    for (i, &local_edge_idx) in trace.prefix_edges.iter().enumerate() {
        let Some(&src) = trace.prefix_states.get(i) else {
            break;
        };
        let out = graph.out_edges_vec(src);
        if let Some((_, act)) = out.get(local_edge_idx)
            && let Some(tr) = net.transitions.get(act.transition_id().index())
        {
            steps.push(make_witness_step(tr));
        }
    }
    steps
}

fn temporal_error_result(
    id: String,
    kind: String,
    boundary: &SoundnessBoundary,
    loc: Location,
    err: TemporalError,
) -> RuleVerifyResult {
    let mut bnd = boundary.clone();
    bnd.push_reason("temporal_checker_error", err.to_string(), loc.clone());
    RuleVerifyResult {
        id,
        kind,
        verdict: Verdict::unknown(bnd, err.to_string()),
        detail: err.to_string(),
        vacuous: false,
        deferred_to_smt: false,
        witness_steps: Vec::new(),
        loc,
    }
}

fn qualify_scoped_expr(expr: &CoreExpr, scope: &[String], net: &PnModule) -> CoreExpr {
    if scope.len() != 1 {
        return expr.clone();
    }
    let lock = &scope[0];
    let prefix = format!("{lock}.");
    let fields: BTreeSet<String> = net
        .vars
        .iter()
        .filter_map(|v| v.name.strip_prefix(&prefix).map(ToString::to_string))
        .collect();
    if fields.is_empty() {
        return expr.clone();
    }
    qualify_rec(expr, lock, &fields)
}

fn qualify_rec(expr: &CoreExpr, lock: &str, fields: &BTreeSet<String>) -> CoreExpr {
    match expr {
        CoreExpr::Ident(n) if fields.contains(n) => CoreExpr::Field {
            base: Box::new(CoreExpr::Ident(lock.to_string())),
            field: n.clone(),
        },
        CoreExpr::Unary { op, operand } => CoreExpr::Unary {
            op: *op,
            operand: Box::new(qualify_rec(operand, lock, fields)),
        },
        CoreExpr::Binary { op, lhs, rhs } => CoreExpr::Binary {
            op: *op,
            lhs: Box::new(qualify_rec(lhs, lock, fields)),
            rhs: Box::new(qualify_rec(rhs, lock, fields)),
        },
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => CoreExpr::If {
            cond: Box::new(qualify_rec(cond, lock, fields)),
            then_br: Box::new(qualify_rec(then_br, lock, fields)),
            else_br: Box::new(qualify_rec(else_br, lock, fields)),
        },
        CoreExpr::Builtin { func, args } => CoreExpr::Builtin {
            func: *func,
            args: args.iter().map(|a| qualify_rec(a, lock, fields)).collect(),
        },
        CoreExpr::StructLit { fields: sf } => CoreExpr::StructLit {
            fields: sf
                .iter()
                .map(|(k, v)| (k.clone(), qualify_rec(v, lock, fields)))
                .collect(),
        },
        other => other.clone(),
    }
}

fn translate_fairness(
    fairness: &[concir_dialects::spec::FairnessSpec],
) -> Vec<FairnessConstraint<CoreExpr>> {
    fairness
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
        .collect()
}

fn has_reachable_non_accepting_cycle(
    num_states: usize,
    edges: &[(usize, usize)],
    is_non_accepting: impl Fn(usize) -> bool,
) -> bool {
    let mut adj = vec![Vec::new(); num_states];
    for &(u, v) in edges {
        if is_non_accepting(u) && is_non_accepting(v) {
            adj[u].push(v);
        }
    }
    let mut index = 0usize;
    let mut indices: Vec<Option<usize>> = vec![None; num_states];
    let mut lowlink: Vec<usize> = vec![0; num_states];
    let mut on_stack = vec![false; num_states];
    let mut stack: Vec<usize> = Vec::new();
    let mut found = false;

    for start in 0..num_states {
        if !is_non_accepting(start) || indices[start].is_some() {
            continue;
        }
        // Iterative Tarjan SCC to avoid stack overflow on large product graphs.
        let mut call_stack: Vec<(usize, usize)> = vec![(start, 0)];
        indices[start] = Some(index);
        lowlink[start] = index;
        index += 1;
        stack.push(start);
        on_stack[start] = true;

        while let Some((v, ni)) = call_stack.last_mut() {
            let v = *v;
            if *ni < adj[v].len() {
                let w = adj[v][*ni];
                *ni += 1;
                if indices[w].is_none() {
                    indices[w] = Some(index);
                    lowlink[w] = index;
                    index += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call_stack.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(indices[w].unwrap());
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v]);
                }
                if lowlink[v] == indices[v].unwrap() {
                    let mut scc = Vec::new();
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        scc.push(w);
                        if w == v {
                            break;
                        }
                    }
                    if scc.len() > 1 || adj[v].contains(&v) {
                        found = true;
                        break;
                    }
                }
            }
        }
        if found {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn check_rule<G, C, L, P>(
    net: &PnModule,
    graph: &G,
    boundary: &SoundnessBoundary,
    eval: &PnAtomEvaluator<'_, G>,
    ctl_checker: &C,
    ltl_checker: &L,
    past_checker: &P,
    rule: &VerifyRule,
    approx: ApproximationKind,
) -> RuleVerifyResult
where
    G: StateGraph<State = PnState>,
    G::Action: ActionTransition,
    C: CtlChecker<G>,
    L: LtlChecker<G>,
    P: PastLtlChecker<G>,
{
    let id = rule.obligation_id().to_string();
    let kind = rule.kind.variant_name().to_string();
    match &rule.kind {
        VerifyRuleKind::DeadlockFree => {
            if !matches!(approx, ApproximationKind::Exact | ApproximationKind::Extension) {
                let mut bnd = boundary.clone();
                bnd.push_reason(
                    "unsound_approximation",
                    format!("{approx:?} cannot soundly verify deadlock_free"),
                    rule.loc.clone(),
                );
                return RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(
                        bnd,
                        format!("deadlock_free requires Exact or Extension approximation, got {approx:?}"),
                    ),
                    detail: format!("inconclusive under {approx:?}"),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                };
            }
            let deadlocks: Vec<usize> = graph
                .blocked_states()
                .iter()
                .copied()
                .filter(|&s| {
                    graph
                        .state(s)
                        .is_some_and(|st| state_has_active_control(net, st))
                })
                .collect();
            if let Some(&bad) = deadlocks.first() {
                let tokens = graph
                    .state(bad)
                    .map(|st| st.tokens.as_slice())
                    .unwrap_or(&[]);
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("reachable deadlock at state #{bad} (tokens={tokens:?})"),
                        rule.loc.clone(),
                    ),
                    detail: format!("{} deadlock state(s) found", deadlocks.len()),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: action_trace_to_steps(net, &graph.trace_to(bad)),
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(boundary, approx, PropertyPolarity::Safety),
                    detail: "no reachable deadlock states".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Invariant { scope, expr } | VerifyRuleKind::Bounds { scope, expr } => {
            if expr.contains_pre() {
                return RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(
                        boundary.clone(),
                        "contains pre(...); deferred to concir-smt critical-section check",
                    ),
                    detail: "contains pre(...); deferred to concir-smt critical-section check".into(),
                    vacuous: false,
                    deferred_to_smt: true,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                };
            }
            let q_expr = qualify_scoped_expr(expr, scope, net);
            let is_bounds = matches!(rule.kind, VerifyRuleKind::Bounds { .. });
            let mut eval_err: Option<(usize, EvalError)> = None;
            let mut violated: Option<usize> = None;
            let mut checked = 0usize;
            for s in 0..graph.state_count() {
                let Some(st) = graph.state(s) else {
                    continue;
                };
                if is_bounds && !scope.is_empty() {
                    let env = PnValueEnv { net, state: st };
                    if scope.iter().any(|l| env.is_held(l).unwrap_or(false)) {
                        continue;
                    }
                }
                checked += 1;
                match eval_bool_checked_state(net, st, &q_expr) {
                    Ok(true) => {}
                    Ok(false) => {
                        violated = Some(s);
                        break;
                    }
                    Err(e) => {
                        eval_err = Some((s, e));
                        break;
                    }
                }
            }
            if let Some(bad) = violated {
                let vars = graph.state(bad).map(|st| &st.vars);
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("invariant '{expr}' violated at state #{bad}: {vars:?}"),
                        rule.loc.clone(),
                    ),
                    detail: format!("violated at state #{bad}"),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: action_trace_to_steps(net, &graph.trace_to(bad)),
                    loc: rule.loc.clone(),
                }
            } else if let Some((s, err)) = eval_err {
                let mut bnd = boundary.clone();
                bnd.push_reason("eval_error", err.to_string(), rule.loc.clone());
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(
                        bnd,
                        format!("could not evaluate '{expr}' at state #{s}: {err}"),
                    ),
                    detail: format!("eval error: {err}"),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(boundary, approx, PropertyPolarity::Safety),
                    detail: format!("'{expr}' holds on {checked} checked state(s)"),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Conserves { .. } | VerifyRuleKind::Monotonic { .. } => RuleVerifyResult {
            id,
            kind,
            verdict: Verdict::unknown(
                boundary.clone(),
                "deferred to concir-smt critical-section prover (M4)",
            ),
            detail: "SMT domain invariant deferred to M4 concir-smt".into(),
            vacuous: false,
            deferred_to_smt: true,
            witness_steps: Vec::new(),
            loc: rule.loc.clone(),
        },
        VerifyRuleKind::Reachable { goals } => {
            let missing: Vec<String> = goals
                .iter()
                .filter(|g| !(0..graph.state_count()).any(|s| eval.eval_state(s, g)))
                .map(ToString::to_string)
                .collect();
            if missing.is_empty() {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(boundary, approx, PropertyPolarity::Liveness),
                    detail: "all goals are reachable".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            } else if !boundary.complete {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(
                        boundary.clone(),
                        format!("unreachable within truncated bounds: {}", missing.join(", ")),
                    ),
                    detail: format!("unseen within truncated search: {}", missing.join(", ")),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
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
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Completes { targets } => {
            let missing: Vec<String> = targets
                .iter()
                .map(|t| t.join("::"))
                .filter(|name| {
                    !(0..graph.state_count()).any(|s| {
                        let Some(st) = graph.state(s) else {
                            return false;
                        };
                        let env = PnValueEnv { net, state: st };
                        env.is_done(name).unwrap_or(false)
                    })
                })
                .collect();
            if missing.is_empty() {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(boundary, approx, PropertyPolarity::Liveness),
                    detail: "all target tasks can complete".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            } else if !boundary.complete {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(
                        boundary.clone(),
                        format!("incomplete exploration for completes: {}", missing.join(", ")),
                    ),
                    detail: format!("unseen completion(s): {}", missing.join(", ")),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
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
                    witness_steps: Vec::new(),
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
            let res = match ltl_checker.check_ltl(graph, &formula, &[], eval) {
                Ok(r) => r,
                Err(err) => return temporal_error_result(id, kind, boundary, rule.loc.clone(), err),
            };
            let eff_reached = (0..graph.state_count()).any(|s| eval.eval_state(s, effect));
            if !res.satisfied {
                if !boundary.complete {
                    return RuleVerifyResult {
                        id,
                        kind,
                        verdict: Verdict::unknown(
                            boundary.clone(),
                            "precedence check inconclusive on incomplete/truncated graph",
                        ),
                        detail: "inconclusive".into(),
                        vacuous: false,
                        deferred_to_smt: false,
                        witness_steps: Vec::new(),
                        loc: rule.loc.clone(),
                    };
                }
                let witness_steps = res
                    .trace
                    .as_ref()
                    .map(|t| lasso_transition_steps(net, t))
                    .unwrap_or_default();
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
                    witness_steps,
                    loc: rule.loc.clone(),
                }
            } else if rule.non_vacuous && !eff_reached {
                let verdict = if boundary.complete {
                    Verdict::fail(
                        format!("precedence is vacuously true: '{effect}' is never reachable"),
                        rule.loc.clone(),
                    )
                } else {
                    Verdict::unknown(boundary.clone(), "effect unseen in truncated search")
                };
                RuleVerifyResult {
                    id,
                    kind,
                    verdict,
                    detail: "vacuous precedence".into(),
                    vacuous: true,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            } else {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(boundary, approx, PropertyPolarity::Liveness),
                    detail: "precedence holds (non-vacuous)".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Order { steps } => {
            let mut matched_terminal = false;
            let mut any_violated = false;
            let mut out_of_order: Option<(usize, String)> = None;
            let mut node_index: BTreeMap<(usize, usize), usize> = BTreeMap::new();
            let mut prod_idx: Vec<usize> = Vec::new();
            let mut prod_state: Vec<usize> = Vec::new();
            let mut prod_edges: Vec<(usize, usize)> = Vec::new();
            let mut stack = Vec::new();
            let init = graph.initial_state();
            if init < graph.state_count() {
                node_index.insert((init, 0), 0);
                prod_state.push(init);
                prod_idx.push(0);
                stack.push(0usize);
            }

            while let Some(pid) = stack.pop() {
                let s = prod_state[pid];
                let idx = prod_idx[pid];
                if idx == steps.len() {
                    matched_terminal = true;
                }
                let out = graph.out_edges_vec(s);
                if out.is_empty() && idx < steps.len() {
                    any_violated = true;
                }
                for (dst, act) in out {
                    let Some(tr) = net.transitions.get(act.transition_id().index()) else {
                        continue;
                    };
                    let next_idx = if idx < steps.len() && matches_action(&tr.label, &steps[idx]) {
                        idx + 1
                    } else if idx < steps.len()
                        && steps[idx + 1..].iter().any(|p| matches_action(&tr.label, p))
                    {
                        if out_of_order.is_none() {
                            out_of_order = Some((dst, tr.name.clone()));
                        }
                        any_violated = true;
                        idx
                    } else {
                        idx
                    };
                    let next_pid = if let Some(&existing) = node_index.get(&(dst, next_idx)) {
                        existing
                    } else {
                        let nid = prod_state.len();
                        node_index.insert((dst, next_idx), nid);
                        prod_state.push(dst);
                        prod_idx.push(next_idx);
                        stack.push(nid);
                        nid
                    };
                    prod_edges.push((pid, next_pid));
                }
            }

            if out_of_order.is_none()
                && has_reachable_non_accepting_cycle(prod_state.len(), &prod_edges, |pid| {
                    prod_idx[pid] < steps.len()
                })
            {
                any_violated = true;
            }

            if let Some((bad_s, tr_name)) = out_of_order {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("action '{tr_name}' occurred out of order before expected step"),
                        rule.loc.clone(),
                    ),
                    detail: format!("out-of-order transition '{tr_name}'"),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: action_trace_to_steps(net, &graph.trace_to(bad_s)),
                    loc: rule.loc.clone(),
                }
            } else if !any_violated && (matched_terminal || !rule.non_vacuous) {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::sound_pass(boundary, approx, PropertyPolarity::Liveness),
                    detail: "action sequence satisfied".into(),
                    vacuous: !matched_terminal,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            } else if !boundary.complete {
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(boundary.clone(), "truncated order check"),
                    detail: "truncated".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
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
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                }
            }
        }
        VerifyRuleKind::Response {
            cause,
            effect,
            fairness,
        } => {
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
            let fc = fairness
                .as_ref()
                .map(|f| translate_fairness(std::slice::from_ref(f)))
                .unwrap_or_default();
            let res = match ltl_checker.check_ltl(graph, &formula, &fc, eval) {
                Ok(r) => r,
                Err(err) => return temporal_error_result(id, kind, boundary, rule.loc.clone(), err),
            };
            let (verdict, witness_steps) = if !boundary.complete {
                (
                    Verdict::unknown(
                        boundary.clone(),
                        format!(
                            "response '{cause} ~> {effect}' inconclusive on incomplete/truncated graph"
                        ),
                    ),
                    Vec::new(),
                )
            } else if !res.satisfied {
                (
                    Verdict::fail(
                        format!("response '{cause} ~> {effect}' violated"),
                        rule.loc.clone(),
                    ),
                    res.trace
                        .as_ref()
                        .map(|t| lasso_transition_steps(net, t))
                        .unwrap_or_default(),
                )
            } else if rule.non_vacuous && res.vacuous {
                (
                    Verdict::fail(
                        format!("response vacuously true: '{cause}' never reached"),
                        rule.loc.clone(),
                    ),
                    Vec::new(),
                )
            } else {
                (
                    Verdict::sound_pass(boundary, approx, PropertyPolarity::Liveness),
                    Vec::new(),
                )
            };
            RuleVerifyResult {
                id,
                kind,
                verdict,
                detail: if res.satisfied {
                    "response holds"
                } else {
                    "response failed"
                }
                .into(),
                vacuous: res.vacuous,
                deferred_to_smt: false,
                witness_steps,
                loc: rule.loc.clone(),
            }
        }
        VerifyRuleKind::Ctl { formula } => {
            let ctl = to_unipn_ctl(formula);
            let res = match ctl_checker.check_ctl(graph, &ctl, &[], eval) {
                Ok(r) => r,
                Err(err) => return temporal_error_result(id, kind, boundary, rule.loc.clone(), err),
            };
            let (verdict, witness_steps) = if !boundary.complete {
                (
                    Verdict::unknown(
                        boundary.clone(),
                        "CTL check inconclusive on incomplete/truncated graph",
                    ),
                    Vec::new(),
                )
            } else if !res.satisfied {
                (
                    Verdict::fail("CTL formula violated", rule.loc.clone()),
                    res.trace
                        .as_ref()
                        .map(|t| lasso_transition_steps(net, t))
                        .unwrap_or_default(),
                )
            } else if rule.non_vacuous && res.vacuous {
                (
                    Verdict::fail("CTL formula vacuously satisfied", rule.loc.clone()),
                    Vec::new(),
                )
            } else {
                (
                    Verdict::sound_pass(boundary, approx, PropertyPolarity::Liveness),
                    Vec::new(),
                )
            };
            RuleVerifyResult {
                id,
                kind,
                verdict,
                detail: if res.satisfied {
                    "CTL holds"
                } else {
                    "CTL failed"
                }
                .into(),
                vacuous: res.vacuous,
                deferred_to_smt: false,
                witness_steps,
                loc: rule.loc.clone(),
            }
        }
        VerifyRuleKind::Ltl { formula, fairness } => {
            let ltl = match to_unipn_ltl(formula) {
                Ok(f) => f,
                Err(msg) => {
                    let mut bnd = boundary.clone();
                    bnd.push_reason("invalid_ltl_formula", msg.clone(), rule.loc.clone());
                    return RuleVerifyResult {
                        id,
                        kind,
                        verdict: Verdict::unknown(bnd, msg.clone()),
                        detail: msg,
                        vacuous: false,
                        deferred_to_smt: false,
                        witness_steps: Vec::new(),
                        loc: rule.loc.clone(),
                    };
                }
            };
            let fc = translate_fairness(fairness);
            let res = match ltl_checker.check_ltl(graph, &ltl, &fc, eval) {
                Ok(r) => r,
                Err(err) => return temporal_error_result(id, kind, boundary, rule.loc.clone(), err),
            };
            let (verdict, witness_steps) = if !boundary.complete {
                (
                    Verdict::unknown(
                        boundary.clone(),
                        "LTL check inconclusive on incomplete/truncated graph",
                    ),
                    Vec::new(),
                )
            } else if !res.satisfied {
                (
                    Verdict::fail("LTL formula violated", rule.loc.clone()),
                    res.trace
                        .as_ref()
                        .map(|t| lasso_transition_steps(net, t))
                        .unwrap_or_default(),
                )
            } else if rule.non_vacuous && res.vacuous {
                (
                    Verdict::fail("LTL formula vacuously satisfied", rule.loc.clone()),
                    Vec::new(),
                )
            } else {
                (
                    Verdict::sound_pass(boundary, approx, PropertyPolarity::Liveness),
                    Vec::new(),
                )
            };
            RuleVerifyResult {
                id,
                kind,
                verdict,
                detail: if res.satisfied {
                    "LTL holds"
                } else {
                    "LTL failed"
                }
                .into(),
                vacuous: res.vacuous,
                deferred_to_smt: false,
                witness_steps,
                loc: rule.loc.clone(),
            }
        }
        VerifyRuleKind::BeforeCompletion {
            witness,
            completion,
            per_invocation,
        } => {
            if per_invocation.is_some() {
                let mut bnd = boundary.clone();
                bnd.push_reason(
                    "per_invocation_unmodeled",
                    "per_invocation before_completion requires per-token invocation tracking not represented by scalar PnState",
                    rule.loc.clone(),
                );
                return RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::unknown(
                        bnd,
                        "per_invocation before_completion is not supported on scalar PnState",
                    ),
                    detail: "per_invocation unmodeled".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps: Vec::new(),
                    loc: rule.loc.clone(),
                };
            }
            let past_body = PastLtlFormula::Implies {
                lhs: Box::new(PastLtlFormula::Atom {
                    atom: completion.clone(),
                }),
                rhs: Box::new(PastLtlFormula::Once {
                    arg: Box::new(PastLtlFormula::Atom {
                        atom: witness.clone(),
                    }),
                }),
            };
            let res = match past_checker.check_globally_past(graph, &past_body, eval) {
                Ok(r) => r,
                Err(err) => return temporal_error_result(id, kind, boundary, rule.loc.clone(), err),
            };
            if !res.satisfied {
                if !boundary.complete {
                    return RuleVerifyResult {
                        id,
                        kind,
                        verdict: Verdict::unknown(
                            boundary.clone(),
                            "before_completion check inconclusive on incomplete/truncated graph",
                        ),
                        detail: "inconclusive".into(),
                        vacuous: false,
                        deferred_to_smt: false,
                        witness_steps: Vec::new(),
                        loc: rule.loc.clone(),
                    };
                }
                let witness_steps = res
                    .trace
                    .as_ref()
                    .map(|t| past_lasso_witness_steps(net, graph, t))
                    .unwrap_or_default();
                RuleVerifyResult {
                    id,
                    kind,
                    verdict: Verdict::fail(
                        format!("'{completion}' occurred without prior '{witness}'"),
                        rule.loc.clone(),
                    ),
                    detail: "before_completion violated".into(),
                    vacuous: false,
                    deferred_to_smt: false,
                    witness_steps,
                    loc: rule.loc.clone(),
                }
            } else {
                let completion_reached =
                    (0..graph.state_count()).any(|s| eval.eval_state(s, completion));
                if rule.non_vacuous && !completion_reached {
                    let verdict = if boundary.complete {
                        Verdict::fail(
                            format!(
                                "before_completion is vacuously true: '{completion}' is never reachable"
                            ),
                            rule.loc.clone(),
                        )
                    } else {
                        Verdict::unknown(
                            boundary.clone(),
                            "completion unseen in truncated search",
                        )
                    };
                    RuleVerifyResult {
                        id,
                        kind,
                        verdict,
                        detail: "vacuous before_completion".into(),
                        vacuous: true,
                        deferred_to_smt: false,
                        witness_steps: Vec::new(),
                        loc: rule.loc.clone(),
                    }
                } else {
                    let polarity = if rule.non_vacuous {
                        PropertyPolarity::Liveness
                    } else {
                        PropertyPolarity::Safety
                    };
                    RuleVerifyResult {
                        id,
                        kind,
                        verdict: Verdict::sound_pass(boundary, approx, polarity),
                        detail: "before_completion holds".into(),
                        vacuous: false,
                        deferred_to_smt: false,
                        witness_steps: Vec::new(),
                        loc: rule.loc.clone(),
                    }
                }
            }
        }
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
        ActionLabel::FnComplete(f) => {
            matches!(pat.op.as_str(), "complete" | "done")
                && pat.target.as_deref().is_none_or(|t| t == f)
        }
        ActionLabel::Tau => false,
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
        TemporalFormula::W { lhs, rhs } => CtlFormula::Not {
            arg: Box::new(CtlFormula::Eu {
                lhs: Box::new(CtlFormula::Not {
                    arg: Box::new(to_unipn_ctl(rhs)),
                }),
                rhs: Box::new(CtlFormula::And {
                    args: vec![
                        CtlFormula::Not {
                            arg: Box::new(to_unipn_ctl(lhs)),
                        },
                        CtlFormula::Not {
                            arg: Box::new(to_unipn_ctl(rhs)),
                        },
                    ],
                }),
            }),
        },
    }
}

fn to_unipn_ltl(f: &TemporalFormula) -> Result<LtlFormula<CoreExpr>, String> {
    Ok(match f {
        TemporalFormula::Atom(e) => LtlFormula::Atom { atom: e.clone() },
        TemporalFormula::Not(x) => LtlFormula::Not {
            arg: Box::new(to_unipn_ltl(x)?),
        },
        TemporalFormula::And(xs) => LtlFormula::And {
            args: xs
                .iter()
                .map(to_unipn_ltl)
                .collect::<Result<Vec<_>, _>>()?,
        },
        TemporalFormula::Or(xs) => LtlFormula::Or {
            args: xs
                .iter()
                .map(to_unipn_ltl)
                .collect::<Result<Vec<_>, _>>()?,
        },
        TemporalFormula::Implies { lhs, rhs } => LtlFormula::Implies {
            lhs: Box::new(to_unipn_ltl(lhs)?),
            rhs: Box::new(to_unipn_ltl(rhs)?),
        },
        TemporalFormula::G(x) | TemporalFormula::AG(x) => LtlFormula::Always {
            arg: Box::new(to_unipn_ltl(x)?),
        },
        TemporalFormula::F(x) | TemporalFormula::AF(x) => LtlFormula::Eventually {
            arg: Box::new(to_unipn_ltl(x)?),
        },
        TemporalFormula::X(x) | TemporalFormula::AX(x) => LtlFormula::Next {
            arg: Box::new(to_unipn_ltl(x)?),
        },
        TemporalFormula::U { lhs, rhs } | TemporalFormula::AU { lhs, rhs } => LtlFormula::Until {
            lhs: Box::new(to_unipn_ltl(lhs)?),
            rhs: Box::new(to_unipn_ltl(rhs)?),
        },
        TemporalFormula::EG(_)
        | TemporalFormula::EF(_)
        | TemporalFormula::EX(_)
        | TemporalFormula::EU { .. } => {
            return Err(
                "existential CTL path quantifier (EG/EF/EX/EU) cannot be checked as an LTL formula"
                    .to_string(),
            );
        }
        TemporalFormula::W { lhs, rhs } => LtlFormula::Or {
            args: vec![
                LtlFormula::Until {
                    lhs: Box::new(to_unipn_ltl(lhs)?),
                    rhs: Box::new(to_unipn_ltl(rhs)?),
                },
                LtlFormula::Always {
                    arg: Box::new(to_unipn_ltl(lhs)?),
                },
            ],
        },
    })
}
