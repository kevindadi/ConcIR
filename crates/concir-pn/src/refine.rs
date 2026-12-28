//! Unified Stuttering Refinement engine (`check_pn_refinement`) covering BOTH:
//! - Stage 2: $N_{\text{req}} \sqsubseteq_{\text{ext}} N_{\text{design}}$ (`MilestoneOnly` + `gluing`)
//! - Stage 4: $N_{\text{impl}} \preceq_{\text{ref}} N_{\text{design}}$ (`SyncAndCompletion`)

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use concir_core::expr::{eval_expr, Value, ValueEnv};
use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::verdict::{PropertyPolarity, SoundnessBoundary, Verdict};
use serde::{Deserialize, Serialize};
use unipn::analysis::refinement::check_stuttering_refinement;

use crate::explore::{explore_pn, ExplorationBounds, ExploredGraph, PnState, PnValueEnv, WitnessStep};
use crate::model::{AlphabetFilter, GluingRule, PlaceRole, PnModule};

/// Configuration shared across requirement->design and design->code refinement checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefinementConfig {
    pub alphabet_filter: AlphabetFilter,
    #[serde(default)]
    pub gluing_rules: Vec<GluingRule>,
    #[serde(default = "yes")]
    pub require_milestone_liveness: bool,
    #[serde(default = "yes")]
    pub forbid_new_deadlocks: bool,
    #[serde(default = "yes")]
    pub forbid_lock_divergence: bool,
}

fn yes() -> bool {
    true
}

impl Default for RefinementConfig {
    fn default() -> Self {
        Self {
            alphabet_filter: AlphabetFilter::MilestoneOnly,
            gluing_rules: Vec::new(),
            require_milestone_liveness: true,
            forbid_new_deadlocks: true,
            forbid_lock_divergence: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefinementViolation {
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace_transitions: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_steps: Vec<WitnessStep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locs: Vec<Location>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefinementReport {
    pub verdict: Verdict,
    pub complete: bool,
    pub abstract_states: usize,
    pub concrete_states: usize,
    pub realized_milestones: Vec<String>,
    pub missing_milestones: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<RefinementViolation>,
}

fn project_label(label: &ActionLabel, filter: AlphabetFilter) -> Option<String> {
    match (filter, label) {
        (_, ActionLabel::Tau) => None,
        (AlphabetFilter::MilestoneOnly, ActionLabel::Milestone(m)) => Some(m.clone()),
        (AlphabetFilter::MilestoneOnly, _) => None,
        (AlphabetFilter::SyncAndCompletion, ActionLabel::Sync { op, resource }) => {
            Some(format!("{op}:{resource}"))
        }
        (AlphabetFilter::SyncAndCompletion, ActionLabel::FnComplete(f)) => {
            Some(format!("complete:{f}"))
        }
        (AlphabetFilter::SyncAndCompletion, ActionLabel::Milestone(_)) => None,
        (AlphabetFilter::AllObservable, ActionLabel::Milestone(m)) => Some(format!("ms:{m}")),
        (AlphabetFilter::AllObservable, ActionLabel::Sync { op, resource }) => {
            Some(format!("{op}:{resource}"))
        }
        (AlphabetFilter::AllObservable, ActionLabel::FnComplete(f)) => {
            Some(format!("complete:{f}"))
        }
    }
}

/// Verify stuttering refinement of `concrete_net` against `abstract_net`.
pub fn check_pn_refinement(
    abstract_net: &PnModule,
    concrete_net: &PnModule,
    cfg: &RefinementConfig,
    bounds: ExplorationBounds,
) -> RefinementReport {
    let abs_graph = explore_pn(abstract_net, bounds);
    let conc_graph = explore_pn(concrete_net, bounds);

    let mut boundary = SoundnessBoundary::complete();
    if !abs_graph.boundary.complete || !conc_graph.boundary.complete {
        boundary.complete = false;
    }
    for r in abs_graph
        .boundary
        .reasons
        .iter()
        .chain(conc_graph.boundary.reasons.iter())
    {
        boundary.push_reason(r.kind.clone(), r.detail.clone(), r.loc.clone());
    }
    if !boundary.complete && boundary.reasons.is_empty() {
        boundary.push_reason(
            "incomplete_boundary",
            "abstract or concrete model carried an incomplete soundness boundary",
            Location::Unknown,
        );
    }
    let approx = abstract_net
        .envelope
        .degradations
        .overall_approx()
        .combine(concrete_net.envelope.degradations.overall_approx());

    let abs_edges: Vec<(usize, usize, Option<String>)> = abs_graph
        .edges
        .iter()
        .map(|e| {
            let lbl = project_label(&abstract_net.transitions[e.transition].label, cfg.alphabet_filter);
            (e.from, e.to, lbl)
        })
        .collect();
    let conc_edges: Vec<(usize, usize, Option<String>, usize)> = conc_graph
        .edges
        .iter()
        .map(|e| {
            let lbl = project_label(&concrete_net.transitions[e.transition].label, cfg.alphabet_filter);
            (e.from, e.to, lbl, e.transition)
        })
        .collect();

    let abs_deadlocks: HashSet<usize> = abs_graph.deadlock_states.iter().copied().collect();
    let conc_deadlocks: HashSet<usize> = conc_graph.deadlock_states.iter().copied().collect();
    let abs_holds_lock: Vec<bool> = abs_graph
        .states
        .iter()
        .map(|s| {
            abstract_net.places.iter().enumerate().any(|(pi, p)| {
                matches!(p.role, PlaceRole::Mutex | PlaceRole::RwLock)
                    && s.tokens.get(pi).copied().unwrap_or(0) < p.init_tokens
            })
        })
        .collect();
    let conc_holds_lock: Vec<bool> = conc_graph
        .states
        .iter()
        .map(|s| {
            concrete_net.places.iter().enumerate().any(|(pi, p)| {
                matches!(p.role, PlaceRole::Mutex | PlaceRole::RwLock)
                    && s.tokens.get(pi).copied().unwrap_or(0) < p.init_tokens
            })
        })
        .collect();
    let spec_has_lock_tau_cycle =
        has_lock_tau_cycle(abs_graph.states.len(), &abs_edges, &abs_holds_lock);

    let stut = check_stuttering_refinement(
        conc_graph.states.len(),
        0,
        &conc_edges,
        abs_graph.states.len(),
        0,
        &abs_edges,
        |s| conc_deadlocks.contains(&s),
        |s| abs_deadlocks.contains(&s),
        |s| conc_holds_lock.get(s).copied().unwrap_or(false),
        spec_has_lock_tau_cycle,
    );

    let mut violations = Vec::new();
    let mut inconclusive_reasons: Vec<String> = Vec::new();
    if !stut.simulated {
        if !abs_graph.boundary.complete {
            inconclusive_reasons.push(format!(
                "abstract net '{}' exploration is incomplete; simulation mismatch is inconclusive",
                abstract_net.name
            ));
        } else {
            let (witness_actions, failed, trace_transitions) = match &stut.simulation_witness {
                Some(w) => (
                    w.observable_trace.clone(),
                    w.failed_action.clone(),
                    w.impl_edge_tags.clone(),
                ),
                None => (Vec::new(), None, Vec::new()),
            };
            let witness_steps = trace_to_steps(concrete_net, &trace_transitions);
            let locs: Vec<Location> = witness_steps.iter().map(|s| s.loc.clone()).collect();
            let message = match failed {
                Some(act) => format!(
                    "concrete net '{}' can execute '{act}' at a point not permitted by abstract net '{}'",
                    concrete_net.name, abstract_net.name
                ),
                None => format!(
                    "concrete net '{}' fails stuttering simulation against '{}'",
                    concrete_net.name, abstract_net.name
                ),
            };
            violations.push(RefinementViolation {
                kind: "unexpected_milestone_order".into(),
                message,
                witness_actions,
                trace_transitions,
                witness_steps,
                locs,
            });
        }
    }

    if cfg.forbid_new_deadlocks
        && !stut.spec_has_deadlock
        && !stut.deadlocked_impl_states.is_empty()
    {
        let witness_steps = conc_graph.trace_to(concrete_net, stut.deadlocked_impl_states[0]);
        let locs: Vec<Location> = witness_steps.iter().map(|s| s.loc.clone()).collect();
        violations.push(RefinementViolation {
            kind: "deadlock_introduced".into(),
            message: format!(
                "concrete net '{}' introduces {} reachable deadlock state(s): {:?}",
                concrete_net.name,
                stut.deadlocked_impl_states.len(),
                stut.deadlocked_impl_states
            ),
            witness_actions: Vec::new(),
            trace_transitions: witness_steps.iter().map(|s| s.transition_id).collect(),
            witness_steps,
            locs,
        });
    }

    if cfg.forbid_lock_divergence && !stut.lock_divergences.is_empty() {
        let trace_transitions = stut.lock_divergences[0].cycle_edge_tags.clone();
        let witness_steps = trace_to_steps(concrete_net, &trace_transitions);
        let locs: Vec<Location> = witness_steps.iter().map(|s| s.loc.clone()).collect();
        violations.push(RefinementViolation {
            kind: "lock_divergence".into(),
            message: "concrete net exhibits a silent (tau) cycle while holding a lock".into(),
            witness_actions: Vec::new(),
            trace_transitions,
            witness_steps,
            locs,
        });
    }

    let declared: BTreeSet<String> = abstract_net.declared_milestones.iter().cloned().collect();
    let realized: Vec<String> = conc_graph.reachable_milestones.iter().cloned().collect();
    let missing: Vec<String> = declared
        .difference(&conc_graph.reachable_milestones)
        .cloned()
        .collect();
    if cfg.require_milestone_liveness && !missing.is_empty() && boundary.complete {
        for ms in &missing {
            violations.push(RefinementViolation {
                kind: "missing_milestone_capability".into(),
                message: format!(
                    "declared milestone '{ms}' in '{}' is never reachable in '{}'",
                    abstract_net.name, concrete_net.name
                ),
                witness_actions: Vec::new(),
                trace_transitions: Vec::new(),
                witness_steps: Vec::new(),
                locs: Vec::new(),
            });
        }
    }

    if !cfg.gluing_rules.is_empty()
        && stut.simulated
        && let Some(viol) = check_gluing(
            abstract_net,
            &abs_graph,
            concrete_net,
            &conc_graph,
            cfg,
        )
    {
        if !abs_graph.boundary.complete && viol.kind == "gluing_violation" {
            inconclusive_reasons.push(viol.message);
        } else {
            violations.push(viol);
        }
    }

    let verdict = if !violations.is_empty() {
        let first = &violations[0];
        Verdict::fail(
            first.message.clone(),
            first.locs.last().cloned().unwrap_or(Location::Unknown),
        )
    } else if !inconclusive_reasons.is_empty() {
        Verdict::unknown(boundary.clone(), inconclusive_reasons.join("; "))
    } else {
        Verdict::sound_pass(&boundary, approx, PropertyPolarity::Relational)
    };

    RefinementReport {
        verdict,
        complete: boundary.complete,
        abstract_states: abs_graph.states.len(),
        concrete_states: conc_graph.states.len(),
        realized_milestones: realized,
        missing_milestones: missing,
        violations,
    }
}

fn trace_to_steps(net: &PnModule, trace: &[usize]) -> Vec<WitnessStep> {
    trace
        .iter()
        .filter_map(|&tid| {
            net.transitions.get(tid).map(|t| WitnessStep {
                transition_id: t.id,
                transition_name: t.name.clone(),
                label: t.label.clone(),
                loc: t.loc.clone(),
            })
        })
        .collect()
}

fn has_lock_tau_cycle(
    num_states: usize,
    edges: &[(usize, usize, Option<String>)],
    holds_lock: &[bool],
) -> bool {
    let mut adj = vec![Vec::new(); num_states];
    for (u, v, lbl) in edges {
        if lbl.is_none()
            && holds_lock.get(*u).copied().unwrap_or(false)
            && holds_lock.get(*v).copied().unwrap_or(false)
        {
            adj[*u].push(*v);
        }
    }
    let mut index = 0usize;
    let mut indices: Vec<Option<usize>> = vec![None; num_states];
    let mut lowlink = vec![0usize; num_states];
    let mut on_stack = vec![false; num_states];
    let mut stack = Vec::new();
    for start in 0..num_states {
        if !holds_lock.get(start).copied().unwrap_or(false) || indices[start].is_some() {
            continue;
        }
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
                        return true;
                    }
                }
            }
        }
    }
    false
}

struct AbsGluingEnv<'a> {
    abs_net: &'a PnModule,
    abs_env: PnValueEnv<'a>,
}

impl ValueEnv for AbsGluingEnv<'_> {
    fn get_var(&self, name: &str) -> Option<Value> {
        if name == self.abs_net.name {
            return Some(Value::Struct(self.abs_env.state.vars.clone()));
        }
        self.abs_env.get_var(name)
    }

    fn get_path(&self, path: &[String]) -> Option<Value> {
        if path.len() == 2 && path[0] == self.abs_net.name {
            return self.abs_env.get_var(&path[1]);
        }
        self.abs_env.get_path(path)
    }

    fn get_enum_variant(&self, name: &str) -> Option<String> {
        self.abs_env.get_enum_variant(name)
    }

    fn is_done(&self, name: &str) -> Option<bool> {
        self.abs_env.is_done(name)
    }

    fn is_held(&self, name: &str) -> Option<bool> {
        self.abs_env.is_held(name)
    }

    fn is_emitted(&self, name: &str) -> Option<bool> {
        self.abs_env.is_emitted(name)
    }

    fn channel_len(&self, name: &str) -> Option<i128> {
        self.abs_env.channel_len(name)
    }
}

struct ConcGluingEnv<'a>(PnValueEnv<'a>);

impl ValueEnv for ConcGluingEnv<'_> {
    fn get_var(&self, name: &str) -> Option<Value> {
        self.0.get_var(name)
    }

    fn get_path(&self, path: &[String]) -> Option<Value> {
        self.0.get_path(path)
    }

    fn get_enum_variant(&self, name: &str) -> Option<String> {
        self.0.get_enum_variant(name)
    }

    fn is_done(&self, name: &str) -> Option<bool> {
        self.0.is_done(name)
    }

    fn is_held(&self, name: &str) -> Option<bool> {
        self.0.is_held(name)
    }

    fn is_emitted(&self, name: &str) -> Option<bool> {
        self.0.is_emitted(name)
    }

    fn channel_len(&self, name: &str) -> Option<i128> {
        self.0.channel_len(name)
    }
}

fn check_gluing(
    abs_net: &PnModule,
    abs_graph: &ExploredGraph,
    conc_net: &PnModule,
    conc_graph: &ExploredGraph,
    cfg: &RefinementConfig,
) -> Option<RefinementViolation> {
    // Check initial pair first.
    if let Some(viol) = eval_gluing_pair(
        abs_net,
        &abs_graph.states[0],
        conc_net,
        &conc_graph.states[0],
        &cfg.gluing_rules,
        &[],
    ) {
        return Some(viol);
    }

    let abs_obs = build_observable_map(abs_net, abs_graph, cfg.alphabet_filter);
    let conc_obs = build_observable_map(conc_net, conc_graph, cfg.alphabet_filter);
    let abs_tau_terms = build_tau_terminals(abs_net, abs_graph, cfg.alphabet_filter);
    let conc_tau_terms = build_tau_terminals(conc_net, conc_graph, cfg.alphabet_filter);

    // Check trailing tau-reachable terminal states from (0, 0).
    if let Some(viol) = check_tau_terminals(
        abs_net,
        abs_graph,
        conc_net,
        conc_graph,
        &abs_tau_terms[0],
        &conc_tau_terms[0],
        &cfg.gluing_rules,
        &[],
    ) {
        return Some(viol);
    }

    // Greatest-fixed-point existential gluing simulation over observable pairs (a_s, c_s).
    let mut rel: HashSet<(usize, usize)> = HashSet::new();
    let mut first_eval_err: Option<RefinementViolation> = None;
    for (a_s, a_state) in abs_graph.states.iter().enumerate() {
        for (c_s, c_state) in conc_graph.states.iter().enumerate() {
            match eval_gluing_pair(
                abs_net,
                a_state,
                conc_net,
                c_state,
                &cfg.gluing_rules,
                &[],
            ) {
                None => {
                    rel.insert((a_s, c_s));
                }
                Some(v) if v.kind == "gluing_eval_error" && first_eval_err.is_none() => {
                    first_eval_err = Some(v);
                }
                Some(_) => {}
            }
        }
    }
    if let Some(err) = first_eval_err {
        return Some(err);
    }

    // Prune pairs whose trailing tau-reachable concrete terminal has no gluing-matching abstract terminal.
    rel.retain(|&(a_s, c_s)| {
        conc_tau_terms[c_s].iter().all(|&c_end| {
            abs_tau_terms[a_s].iter().any(|&a_end| {
                eval_gluing_pair(
                    abs_net,
                    &abs_graph.states[a_end],
                    conc_net,
                    &conc_graph.states[c_end],
                    &cfg.gluing_rules,
                    &[],
                )
                .is_none()
            })
        })
    });

    // Shrink to greatest fixed point of weak simulation.
    loop {
        let mut removed = Vec::new();
        for &(a_s, c_s) in &rel {
            let ok = conc_obs[c_s].iter().all(|(lbl, c_next, _)| {
                abs_obs[a_s]
                    .iter()
                    .any(|(a_lbl, a_next, _)| a_lbl == lbl && rel.contains(&(*a_next, *c_next)))
            });
            if !ok {
                removed.push((a_s, c_s));
            }
        }
        if removed.is_empty() {
            break;
        }
        for pair in removed {
            rel.remove(&pair);
        }
    }

    if rel.contains(&(0, 0)) {
        return None;
    }

    // Produce a concrete witness trace explaining the first violated step from (0, 0).
    let mut visited = HashSet::new();
    let mut queue: VecDeque<(usize, usize, Vec<usize>)> = VecDeque::new();
    visited.insert((0usize, 0usize));
    queue.push_back((0, 0, Vec::new()));

    while let Some((a_s, c_s, trace)) = queue.pop_front() {
        if let Some(viol) = check_tau_terminals(
            abs_net,
            abs_graph,
            conc_net,
            conc_graph,
            &abs_tau_terms[a_s],
            &conc_tau_terms[c_s],
            &cfg.gluing_rules,
            &trace,
        ) {
            return Some(viol);
        }
        for (lbl, c_next, c_tr) in &conc_obs[c_s] {
            let matching_abs: Vec<usize> = abs_obs[a_s]
                .iter()
                .filter(|(a_lbl, _, _)| a_lbl == lbl)
                .map(|(_, a_next, _)| *a_next)
                .collect();
            if matching_abs.is_empty() {
                continue;
            }
            let mut next_trace = trace.clone();
            next_trace.push(*c_tr);
            let good_abs: Vec<usize> = matching_abs
                .iter()
                .copied()
                .filter(|&a_next| {
                    eval_gluing_pair(
                        abs_net,
                        &abs_graph.states[a_next],
                        conc_net,
                        &conc_graph.states[*c_next],
                        &cfg.gluing_rules,
                        &next_trace,
                    )
                    .is_none()
                })
                .collect();
            if good_abs.is_empty() {
                return eval_gluing_pair(
                    abs_net,
                    &abs_graph.states[matching_abs[0]],
                    conc_net,
                    &conc_graph.states[*c_next],
                    &cfg.gluing_rules,
                    &next_trace,
                );
            }
            for a_next in good_abs {
                if visited.insert((a_next, *c_next)) {
                    queue.push_back((a_next, *c_next, next_trace.clone()));
                }
            }
        }
    }

    Some(RefinementViolation {
        kind: "gluing_violation".into(),
        message: "no gluing-consistent weak simulation exists from the initial state".into(),
        witness_actions: Vec::new(),
        trace_transitions: Vec::new(),
        witness_steps: Vec::new(),
        locs: cfg.gluing_rules.iter().map(|r| r.loc.clone()).collect(),
    })
}

#[allow(clippy::too_many_arguments)]
fn check_tau_terminals(
    abs_net: &PnModule,
    abs_graph: &ExploredGraph,
    conc_net: &PnModule,
    conc_graph: &ExploredGraph,
    abs_terms: &[usize],
    conc_terms: &[usize],
    rules: &[GluingRule],
    trace: &[usize],
) -> Option<RefinementViolation> {
    for &c_end in conc_terms {
        let matched = abs_terms.iter().any(|&a_end| {
            eval_gluing_pair(
                abs_net,
                &abs_graph.states[a_end],
                conc_net,
                &conc_graph.states[c_end],
                rules,
                trace,
            )
            .is_none()
        });
        if !matched {
            let mut full_trace = trace.to_vec();
            if full_trace.is_empty() {
                full_trace = conc_graph
                    .trace_to(conc_net, c_end)
                    .into_iter()
                    .map(|s| s.transition_id)
                    .collect();
            }
            let witness_steps = trace_to_steps(conc_net, &full_trace);
            if let Some(&a_end) = abs_terms.first()
                && let Some(mut viol) = eval_gluing_pair(
                    abs_net,
                    &abs_graph.states[a_end],
                    conc_net,
                    &conc_graph.states[c_end],
                    rules,
                    &full_trace,
                )
            {
                viol.witness_steps = witness_steps;
                return Some(viol);
            }
            return Some(RefinementViolation {
                kind: "gluing_violation".into(),
                message: format!(
                    "concrete terminal state #{c_end} reachable via tau violates state gluing"
                ),
                witness_actions: Vec::new(),
                trace_transitions: full_trace,
                witness_steps,
                locs: rules.iter().map(|r| r.loc.clone()).collect(),
            });
        }
    }
    None
}

fn build_tau_terminals(
    net: &PnModule,
    graph: &ExploredGraph,
    filter: AlphabetFilter,
) -> Vec<Vec<usize>> {
    let mut result = vec![Vec::new(); graph.states.len()];
    for (s, slot) in result.iter_mut().enumerate() {
        let mut seen = HashSet::new();
        let mut q = VecDeque::new();
        seen.insert(s);
        q.push_back(s);
        let mut terms = Vec::new();
        while let Some(cur) = q.pop_front() {
            if graph.out_edges[cur].is_empty() {
                terms.push(cur);
                continue;
            }
            for &ei in &graph.out_edges[cur] {
                let edge = &graph.edges[ei];
                if project_label(&net.transitions[edge.transition].label, filter).is_none()
                    && seen.insert(edge.to)
                {
                    q.push_back(edge.to);
                }
            }
        }
        *slot = terms;
    }
    result
}

fn eval_gluing_pair(
    abs_net: &PnModule,
    abs_state: &PnState,
    conc_net: &PnModule,
    conc_state: &PnState,
    rules: &[GluingRule],
    trace: &[usize],
) -> Option<RefinementViolation> {
    let abs_env = AbsGluingEnv {
        abs_net,
        abs_env: PnValueEnv {
            net: abs_net,
            state: abs_state,
        },
    };
    let conc_env = ConcGluingEnv(PnValueEnv {
        net: conc_net,
        state: conc_state,
    });
    for rule in rules {
        let lhs = match eval_expr(&rule.abstract_expr, &abs_env) {
            Ok(v) => v,
            Err(e) => {
                return Some(RefinementViolation {
                    kind: "gluing_eval_error".into(),
                    message: format!(
                        "failed evaluating abstract side '{}' of gluing rule: {e}",
                        rule.abstract_expr
                    ),
                    witness_actions: Vec::new(),
                    trace_transitions: trace.to_vec(),
                    witness_steps: trace_to_steps(conc_net, trace),
                    locs: vec![rule.loc.clone()],
                });
            }
        };
        let rhs = match eval_expr(&rule.concrete_expr, &conc_env) {
            Ok(v) => v,
            Err(e) => {
                return Some(RefinementViolation {
                    kind: "gluing_eval_error".into(),
                    message: format!(
                        "failed evaluating concrete side '{}' of gluing rule: {e}",
                        rule.concrete_expr
                    ),
                    witness_actions: Vec::new(),
                    trace_transitions: trace.to_vec(),
                    witness_steps: trace_to_steps(conc_net, trace),
                    locs: vec![rule.loc.clone()],
                });
            }
        };
        if lhs != rhs {
            return Some(RefinementViolation {
                kind: "gluing_violation".into(),
                message: format!(
                    "state gluing '{}' == '{}' violated: {lhs:?} != {rhs:?}",
                    rule.abstract_expr, rule.concrete_expr
                ),
                witness_actions: Vec::new(),
                trace_transitions: trace.to_vec(),
                witness_steps: trace_to_steps(conc_net, trace),
                locs: vec![rule.loc.clone()],
            });
        }
    }
    None
}

fn build_observable_map(
    net: &PnModule,
    graph: &ExploredGraph,
    filter: AlphabetFilter,
) -> Vec<Vec<(String, usize, usize)>> {
    let mut result = vec![Vec::new(); graph.states.len()];
    for (s, slot) in result.iter_mut().enumerate() {
        // BFS over tau edges from s to reach immediate observable transitions.
        let mut seen_tau = HashSet::new();
        let mut q = VecDeque::new();
        seen_tau.insert(s);
        q.push_back(s);
        let mut out_set: BTreeMap<(String, usize), usize> = BTreeMap::new();
        while let Some(cur) = q.pop_front() {
            for &ei in &graph.out_edges[cur] {
                let edge = &graph.edges[ei];
                match project_label(&net.transitions[edge.transition].label, filter) {
                    None => {
                        if seen_tau.insert(edge.to) {
                            q.push_back(edge.to);
                        }
                    }
                    Some(lbl) => {
                        out_set.entry((lbl, edge.to)).or_insert(edge.transition);
                    }
                }
            }
        }
        *slot = out_set
            .into_iter()
            .map(|((lbl, nxt), tr)| (lbl, nxt, tr))
            .collect();
    }
    result
}
