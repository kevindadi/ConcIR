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

use crate::explore::{explore_pn, ExplorationBounds, ExploredGraph, PnState, PnValueEnv};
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
    for r in abs_graph
        .boundary
        .reasons
        .iter()
        .chain(conc_graph.boundary.reasons.iter())
    {
        boundary.push_reason(r.kind.clone(), r.detail.clone(), r.loc.clone());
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
    let conc_holds_lock: Vec<bool> = conc_graph
        .states
        .iter()
        .map(|s| {
            concrete_net.places.iter().any(|p| {
                matches!(p.role, PlaceRole::Mutex | PlaceRole::RwLock)
                    && s.tokens[p.id] < p.init_tokens
            })
        })
        .collect();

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
        false,
    );

    let mut violations = Vec::new();
    if !stut.simulated {
        let (witness_actions, failed, trace_transitions) = match &stut.simulation_witness {
            Some(w) => (
                w.observable_trace.clone(),
                w.failed_action.clone(),
                w.impl_edge_tags.clone(),
            ),
            None => (Vec::new(), None, Vec::new()),
        };
        let locs: Vec<Location> = trace_transitions
            .iter()
            .filter_map(|&tid| concrete_net.transitions.get(tid).map(|t| t.loc.clone()))
            .collect();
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
            locs,
        });
    }

    if cfg.forbid_new_deadlocks && !stut.deadlocked_impl_states.is_empty() {
        violations.push(RefinementViolation {
            kind: "deadlock_introduced".into(),
            message: format!(
                "concrete net '{}' introduces {} reachable deadlock state(s): {:?}",
                concrete_net.name,
                stut.deadlocked_impl_states.len(),
                stut.deadlocked_impl_states
            ),
            witness_actions: Vec::new(),
            trace_transitions: Vec::new(),
            locs: Vec::new(),
        });
    }

    if cfg.forbid_lock_divergence && !stut.lock_divergences.is_empty() {
        let trace_transitions = stut.lock_divergences[0].cycle_edge_tags.clone();
        let locs = trace_transitions
            .iter()
            .filter_map(|&tid| concrete_net.transitions.get(tid).map(|t| t.loc.clone()))
            .collect();
        violations.push(RefinementViolation {
            kind: "lock_divergence".into(),
            message: "concrete net exhibits a silent (tau) cycle while holding a lock".into(),
            witness_actions: Vec::new(),
            trace_transitions,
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
        violations.push(viol);
    }

    let verdict = if !violations.is_empty() {
        let first = &violations[0];
        Verdict::fail(
            first.message.clone(),
            first.locs.last().cloned().unwrap_or(Location::Unknown),
        )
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

struct GluingEnv<'a> {
    abs_net: &'a PnModule,
    abs_state: &'a PnState,
    conc_net: &'a PnModule,
    conc_state: &'a PnState,
}

impl ValueEnv for GluingEnv<'_> {
    fn get_var(&self, name: &str) -> Option<Value> {
        let conc_env = PnValueEnv {
            net: self.conc_net,
            state: self.conc_state,
        };
        if let Some(v) = conc_env.get_var(name) {
            return Some(v);
        }
        if name == self.abs_net.name {
            return Some(Value::Struct(self.abs_state.vars.clone()));
        }
        let abs_env = PnValueEnv {
            net: self.abs_net,
            state: self.abs_state,
        };
        abs_env.get_var(name)
    }

    fn get_path(&self, path: &[String]) -> Option<Value> {
        if path.len() == 2 && path[0] == self.abs_net.name {
            let abs_env = PnValueEnv {
                net: self.abs_net,
                state: self.abs_state,
            };
            if let Some(v) = abs_env.get_var(&path[1]) {
                return Some(v);
            }
        }
        let conc_env = PnValueEnv {
            net: self.conc_net,
            state: self.conc_state,
        };
        conc_env.get_path(path).or_else(|| {
            let abs_env = PnValueEnv {
                net: self.abs_net,
                state: self.abs_state,
            };
            abs_env.get_path(path)
        })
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

    // Build observable successor maps for both graphs: state -> Vec<(label, next_state, tr_id)>.
    let abs_obs = build_observable_map(abs_net, abs_graph, cfg.alphabet_filter);
    let conc_obs = build_observable_map(conc_net, conc_graph, cfg.alphabet_filter);

    let mut visited = HashSet::new();
    let mut queue: VecDeque<(usize, usize, Vec<usize>)> = VecDeque::new();
    visited.insert((0usize, 0usize));
    queue.push_back((0, 0, Vec::new()));

    while let Some((a_s, c_s, trace)) = queue.pop_front() {
        for (lbl, c_next, c_tr) in &conc_obs[c_s] {
            for (a_lbl, a_next, _) in &abs_obs[a_s] {
                if lbl != a_lbl {
                    continue;
                }
                if visited.insert((*a_next, *c_next)) {
                    let mut next_trace = trace.clone();
                    next_trace.push(*c_tr);
                    if let Some(viol) = eval_gluing_pair(
                        abs_net,
                        &abs_graph.states[*a_next],
                        conc_net,
                        &conc_graph.states[*c_next],
                        &cfg.gluing_rules,
                        &next_trace,
                    ) {
                        return Some(viol);
                    }
                    queue.push_back((*a_next, *c_next, next_trace));
                }
            }
        }
    }
    None
}

fn eval_gluing_pair(
    abs_net: &PnModule,
    abs_state: &PnState,
    conc_net: &PnModule,
    conc_state: &PnState,
    rules: &[GluingRule],
    trace: &[usize],
) -> Option<RefinementViolation> {
    let env = GluingEnv {
        abs_net,
        abs_state,
        conc_net,
        conc_state,
    };
    for rule in rules {
        let lhs = match eval_expr(&rule.abstract_expr, &env) {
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
                    locs: vec![rule.loc.clone()],
                });
            }
        };
        let rhs = match eval_expr(&rule.concrete_expr, &env) {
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
