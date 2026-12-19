use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use unipn::analysis::obligations::{check_obligations_graph, BugKind, ObligationStateView};
use unipn::net::PlaceId;

use concir_engine::graph::StateGraph;
use concir_ir::fqn;
use concir_sem::ids::{FunctionId, ResourceId, ThreadId};
use concir_sem::outcome::{Outcome, Phase, StepLabel};
use concir_sem::program::{ResKind, SemOp, SemProgram};
use concir_sem::system::{BlockKind, Predicate, TransitionSystem};
use concir_sem::value::Value;

use crate::contract::{ActionSequenceMode, ActionStep, BeforeCompletionScope, Property};

use super::diagnostics::{cir_ref, doom_hints, doom_view, render_step_label};
use super::{DiagnosticRecord, PropertyResult};

pub(super) fn check_property<S: TransitionSystem>(
    system: &S,
    program: &SemProgram,
    graph: &StateGraph<S::State>,
    id: &str,
    property: &Property,
    complete: bool,
    diagnostics: &mut Vec<DiagnosticRecord>,
) -> PropertyResult {
    match property {
        Property::Safety { invariant } => {
            let found = graph
                .states
                .iter()
                .position(|s| !system.satisfied(s, invariant));
            match found {
                Some(idx) => {
                    diagnostics.push(super::diagnostics::make_diagnostic(
                        system,
                        program,
                        graph,
                        id,
                        Outcome::Fail,
                        "safety invariant violated",
                        idx,
                        complete,
                    ));
                    PropertyResult::simple(
                        id,
                        Outcome::Fail,
                        "counterexample reached a violating state",
                    )
                }
                None => PropertyResult::simple(
                    id,
                    if complete {
                        Outcome::Pass
                    } else {
                        Outcome::Unknown
                    },
                    if complete {
                        "invariant held in all reachable states"
                    } else {
                        "no violation found, but the search was incomplete"
                    },
                ),
            }
        }
        Property::Unreachable { bad } => {
            let found = graph.states.iter().position(|s| system.satisfied(s, bad));
            match found {
                Some(idx) => {
                    diagnostics.push(super::diagnostics::make_diagnostic(
                        system,
                        program,
                        graph,
                        id,
                        Outcome::Fail,
                        "forbidden state reached",
                        idx,
                        complete,
                    ));
                    PropertyResult::simple(
                        id,
                        Outcome::Fail,
                        "counterexample reached a forbidden state",
                    )
                }
                None => PropertyResult::simple(
                    id,
                    if complete {
                        Outcome::Pass
                    } else {
                        Outcome::Unknown
                    },
                    if complete {
                        "forbidden state is unreachable"
                    } else {
                        "not found, but the search was incomplete"
                    },
                ),
            }
        }
        Property::DeadlockFree => {
            let deadlock = graph.states.iter().enumerate().position(|(i, s)| {
                graph.processed[i]
                    && !graph.had_boundary[i]
                    && graph.edges[i].is_empty()
                    && !system.is_finished(s)
            });
            match deadlock {
                Some(idx) => {
                    let mut d = super::diagnostics::make_diagnostic(
                        system,
                        program,
                        graph,
                        id,
                        Outcome::Fail,
                        "reachable global deadlock",
                        idx,
                        complete,
                    );
                    d.repair_hints.push(
                        "check lock acquisition order, channel capacity, and missing notify/join"
                            .into(),
                    );
                    diagnostics.push(d);
                    PropertyResult::simple(
                        id,
                        Outcome::Fail,
                        "a reachable state has no enabled step and unfinished threads",
                    )
                }
                None => PropertyResult::simple(
                    id,
                    if complete {
                        Outcome::Pass
                    } else {
                        Outcome::Unknown
                    },
                    if complete {
                        "no deadlock state reachable"
                    } else {
                        "no deadlock found, but the search was incomplete"
                    },
                ),
            }
        }
        Property::Reachability { goal } => {
            let found = graph.states.iter().position(|s| system.satisfied(s, goal));
            match found {
                Some(idx) => {
                    let ce = super::diagnostics::counterexample(graph, idx);
                    PropertyResult::simple(
                        id,
                        Outcome::Pass,
                        format!(
                            "goal reachable via {} step(s) ({})",
                            ce.len(),
                            goal.description()
                        ),
                    )
                }
                None => {
                    let outcome = if complete {
                        Outcome::Fail
                    } else {
                        Outcome::Unknown
                    };
                    if outcome == Outcome::Fail {
                        let (ce_names, doom_state, mut hints) =
                            doom_view(system, graph, super::diagnostics::best_doom_index(system, graph));
                        hints.push(
                            "a goal that is unreachable cannot be fixed by reordering; check whether the goal is ever produced".into(),
                        );
                        diagnostics.push(DiagnosticRecord {
                            property: id.into(),
                            outcome,
                            message: format!("goal '{}' is unreachable", goal.description()),
                            complete,
                            counterexample: Vec::new(),
                            final_instances: Vec::new(),
                            blocked: Vec::new(),
                            cir_statements: Vec::new(),
                            proven_facts: vec![format!(
                                "exhaustively explored {} reachable states",
                                graph.states.len()
                            )],
                            repair_hints: hints,
                            counterexample_names: ce_names,
                            doom_state,
                            causal_trace: Vec::new(),
                            triage_category: Some("unreachable_goal".into()),
                        });
                    }
                    PropertyResult::simple(
                        id,
                        outcome,
                        if outcome == Outcome::Fail {
                            format!(
                                "goal '{}' is not reachable in any execution",
                                goal.description()
                            )
                        } else {
                            format!("goal '{}' not found; search incomplete", goal.description())
                        },
                    )
                }
            }
        }
        Property::AlwaysReachable { goal } => {
            let goal_states: Vec<usize> = graph
                .states
                .iter()
                .enumerate()
                .filter(|(_, s)| system.satisfied(s, goal))
                .map(|(i, _)| i)
                .collect();
            let can_reach_goal = if goal_states.is_empty() {
                HashSet::new()
            } else {
                super::diagnostics::reverse_reachable(graph, &goal_states)
            };
            if complete {
                let bad = (0..graph.states.len()).find(|i| !can_reach_goal.contains(i));
                match bad {
                    Some(_idx) if goal_states.is_empty() => {
                        let (ce_names, doom_state, mut hints) = doom_view(
                            system,
                            graph,
                            super::diagnostics::best_doom_index(system, graph),
                        );
                        hints.push("make the goal reachable before requiring AG EF".into());
                        diagnostics.push(DiagnosticRecord {
                            property: id.into(),
                            outcome: Outcome::Fail,
                            message: format!(
                                "goal '{}' is unreachable, so AG EF fails",
                                goal.description()
                            ),
                            complete,
                            counterexample: Vec::new(),
                            final_instances: Vec::new(),
                            blocked: Vec::new(),
                            cir_statements: Vec::new(),
                            proven_facts: vec![format!(
                                "exhaustively explored {} reachable states",
                                graph.states.len()
                            )],
                            repair_hints: hints,
                            counterexample_names: ce_names,
                            doom_state,
                            causal_trace: Vec::new(),
                            triage_category: Some("unreachable_goal".into()),
                        });
                        PropertyResult::simple(id, Outcome::Fail, "goal never reachable")
                    }
                    Some(idx) => {
                        let mut d = super::diagnostics::make_diagnostic(
                            system,
                            program,
                            graph,
                            id,
                            Outcome::Fail,
                            "reachable state that can no longer reach the goal",
                            idx,
                            complete,
                        );
                        d.repair_hints.push(
                            "ensure every branch can still reach the goal (avoid a terminal state that blocks it)"
                                .into(),
                        );
                        diagnostics.push(d);
                        PropertyResult::simple(
                            id,
                            Outcome::Fail,
                            "AG EF violated: a reachable state cannot reach the goal",
                        )
                    }
                    None => PropertyResult::simple(
                        id,
                        Outcome::Pass,
                        "every reachable state can reach the goal",
                    ),
                }
            } else {
                // Bounded / truncated search: a state proves `AG EF goal` false ONLY if it is
                // trapped in a closed explored subgraph that can reach neither `goal` nor any
                // unexpanded frontier state.
                let can_reach_frontier = super::diagnostics::frontier_reachable_set(graph);
                let trapped = (0..graph.states.len())
                    .find(|i| !can_reach_goal.contains(i) && !can_reach_frontier.contains(i));
                match trapped {
                    Some(idx) => {
                        let mut d = super::diagnostics::make_diagnostic(
                            system,
                            program,
                            graph,
                            id,
                            Outcome::Fail,
                            "closed finite subgraph cannot reach the goal or any unexpanded frontier",
                            idx,
                            complete,
                        );
                        d.repair_hints.push(
                            "a reachable branch entered a closed trap unable to reach the goal; fix control flow/locks".into(),
                        );
                        diagnostics.push(d);
                        PropertyResult::simple(
                            id,
                            Outcome::Fail,
                            "AG EF violated: closed reachable subgraph cannot reach goal or frontier",
                        )
                    }
                    None => PropertyResult::simple(
                        id,
                        Outcome::Unknown,
                        if goal_states.is_empty() {
                            "goal not reached within bounded search; exploration truncated before frontier exhaustion"
                        } else {
                            "AG EF held on states closed from frontier, but frontier states remain unexpanded"
                        },
                    ),
                }
            }
        }
        Property::Ctl {
            formula,
            non_vacuous,
            explanation,
        } => {
            let (edges, edge_labels) = flatten_graph_edges(graph);
            let res = unipn::analysis::temporal::check_ctl_graph(
                graph.states.len(),
                0,
                &edges,
                formula,
                |s, pred| system.satisfied(&graph.states[s], pred),
                |pred| pred.description(),
            );
            finalize_temporal_result(
                system,
                program,
                graph,
                id,
                "CTL",
                *non_vacuous,
                explanation,
                res,
                &edge_labels,
                complete,
                diagnostics,
            )
        }
        Property::Ltl {
            formula,
            fairness,
            non_vacuous,
            explanation,
        } => {
            let (edges, edge_labels) = flatten_graph_edges(graph);
            let res = unipn::analysis::temporal::check_ltl_graph(
                graph.states.len(),
                0,
                &edges,
                formula,
                fairness,
                |s, pred| system.satisfied(&graph.states[s], pred),
                |pred| pred.description(),
            );
            finalize_temporal_result(
                system,
                program,
                graph,
                id,
                "LTL",
                *non_vacuous,
                explanation,
                res,
                &edge_labels,
                complete,
                diagnostics,
            )
        }
        Property::PatternLtl {
            formula,
            fairness,
            non_vacuous,
            witness_reachable,
            witness_desc,
            explanation,
        } => {
            let (edges, edge_labels) = flatten_graph_edges(graph);
            let res = unipn::analysis::temporal::check_ltl_graph(
                graph.states.len(),
                0,
                &edges,
                formula,
                fairness,
                |s, pred| system.satisfied(&graph.states[s], pred),
                |pred| pred.description(),
            );
            let mut prop_res = finalize_temporal_result(
                system,
                program,
                graph,
                id,
                "Pattern-LTL",
                *non_vacuous,
                explanation,
                res,
                &edge_labels,
                complete,
                diagnostics,
            );
            if prop_res.outcome == Outcome::Pass
                && *non_vacuous
                && let Some(witness) = witness_reachable
                && !graph.states.iter().any(|s| system.satisfied(s, witness))
            {
                let desc = witness_desc
                    .clone()
                    .unwrap_or_else(|| witness.description());
                diagnostics.push(DiagnosticRecord {
                    property: id.into(),
                    outcome: Outcome::Fail,
                    message: format!(
                        "Pattern '{id}' passed vacuously because target effect [{desc}] is never reachable in any execution"
                    ),
                    complete,
                    counterexample: Vec::new(),
                    final_instances: Vec::new(),
                    blocked: Vec::new(),
                    cir_statements: Vec::new(),
                    proven_facts: vec![
                        format!("exhaustively explored {} reachable states", graph.states.len()),
                        format!("unreachable effect: {desc}"),
                    ],
                    repair_hints: vec![
                        "ensure the modeled program can reach the target condition rather than failing trivially before trigger".into(),
                    ],
                    counterexample_names: Vec::new(),
                    doom_state: Default::default(),
                    causal_trace: Vec::new(),
                    triage_category: Some("vacuous_implication".into()),
                });
                prop_res.outcome = Outcome::Fail;
                prop_res.vacuous = true;
                prop_res.vacuous_antecedents = vec![desc.clone()];
                prop_res.detail = format!(
                    "vacuous pass rejected (non_vacuous=true): target effect [{desc}] is never reachable in any execution"
                );
            }
            prop_res
        }
        Property::Health { checks, explanation } => {
            check_health_property(system, program, graph, id, checks, explanation, complete, diagnostics)
        }
        Property::BeforeCompletion {
            witness,
            completion,
            target_function,
            scope,
            explanation,
        } => match scope {
            BeforeCompletionScope::Execution => check_before_completion(
                system,
                program,
                graph,
                id,
                witness,
                completion,
                explanation,
                complete,
                diagnostics,
            ),
            BeforeCompletionScope::PerInvocation => check_before_completion_per_invocation(
                system,
                program,
                graph,
                id,
                witness,
                target_function.expect("resolved in contract::resolve"),
                explanation,
                complete,
                diagnostics,
            ),
        },
        Property::ActionSequence {
            steps,
            mode,
            completion,
            explanation,
        } => check_action_sequence(
            system,
            program,
            graph,
            id,
            steps,
            *mode,
            completion.as_ref(),
            explanation,
            complete,
            diagnostics,
        ),
        Property::ChannelDelivery {
            channel,
            sender,
            receiver,
            expected_value,
            completion,
            explanation,
        } => check_channel_delivery(
            system,
            program,
            graph,
            id,
            *channel,
            *sender,
            *receiver,
            expected_value.as_ref(),
            completion.as_ref(),
            explanation,
            complete,
            diagnostics,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn check_before_completion<S: TransitionSystem>(
    system: &S,
    program: &SemProgram,
    graph: &StateGraph<S::State>,
    id: &str,
    witness: &Predicate,
    completion: &Predicate,
    explanation: &str,
    complete: bool,
    diagnostics: &mut Vec<DiagnosticRecord>,
) -> PropertyResult {
    if graph.states.is_empty() {
        return PropertyResult::simple(id, Outcome::Unknown, "empty state graph");
    }
    let init_seen = system.satisfied(&graph.states[0], witness);
    let init_key = usize::from(init_seen);
    let n = graph.states.len();
    let mut visited = vec![false; n * 2];
    let mut parent: Vec<Option<(usize, StepLabel)>> = vec![None; n * 2];
    let mut queue = VecDeque::new();
    visited[init_key] = true;
    queue.push_back((0usize, init_seen));

    let mut violating_key: Option<usize> = None;
    let mut witnessed_completion = false;
    let mut any_witness = init_seen;

    while let Some((s_idx, seen)) = queue.pop_front() {
        let state = &graph.states[s_idx];
        if system.satisfied(state, completion) {
            if !seen {
                violating_key = Some(s_idx * 2);
                break;
            }
            witnessed_completion = true;
        }
        if seen {
            any_witness = true;
        }
        for (next_idx, label) in &graph.edges[s_idx] {
            let next_seen = seen || system.satisfied(&graph.states[*next_idx], witness);
            let next_key = next_idx * 2 + usize::from(next_seen);
            if !visited[next_key] {
                visited[next_key] = true;
                parent[next_key] = Some((s_idx * 2 + usize::from(seen), label.clone()));
                queue.push_back((*next_idx, next_seen));
            }
        }
    }

    if let Some(bad_key) = violating_key {
        let ce = reconstruct_product_trace(&parent, bad_key);
        let final_idx = bad_key / 2;
        let state = &graph.states[final_idx];
        let instances = system.instances(state);
        let blocked = system.blocked(state);
        let cir_statements = instances
            .iter()
            .map(|i| cir_ref(program, i.function, i.sid))
            .collect();
        let ce_names: Vec<String> = ce.iter().map(|l| render_step_label(program, l)).collect();
        let causal_trace = super::diagnostics::fold_causal_trace(program, &ce);
        let doom_state = system.doom_snapshot(state);
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: format!(
                "before_completion '{id}' violated: '{}' reached before observing '{}'",
                completion.description(),
                witness.description()
            ),
            complete,
            counterexample: ce,
            final_instances: instances,
            blocked,
            cir_statements,
            proven_facts: vec![format!("explored {} reachable states", graph.states.len())],
            repair_hints: vec![
                "ensure every execution path witnesses the required condition before completion (no skipping branch or early-return stub)".into(),
            ],
            counterexample_names: ce_names,
            doom_state,
            causal_trace,
            triage_category: Some("missing_witness_before_completion".into()),
        });
        let mut r = PropertyResult::simple(
            id,
            Outcome::Fail,
            format!(
                "execution reached '{}' without first witnessing '{}'",
                completion.description(),
                witness.description()
            ),
        );
        r.explanation = Some(explanation.to_string());
        return r;
    }

    if !complete {
        let mut r = PropertyResult::simple(
            id,
            Outcome::Unknown,
            "no completion without witness observed on explored fragment, but search was incomplete",
        );
        r.explanation = Some(explanation.to_string());
        return r;
    }

    if !witnessed_completion {
        let reason = if !any_witness {
            format!(
                "witness '{}' and completion '{}' were never achieved (vacuous/dead obligation)",
                witness.description(),
                completion.description()
            )
        } else {
            format!(
                "completion '{}' was never reached after witnessing '{}'",
                completion.description(),
                witness.description()
            )
        };
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: format!("before_completion '{id}' failed non-vacuity: {reason}"),
            complete,
            counterexample: Vec::new(),
            final_instances: Vec::new(),
            blocked: Vec::new(),
            cir_statements: Vec::new(),
            proven_facts: vec![format!(
                "exhaustively explored {} reachable states",
                graph.states.len()
            )],
            repair_hints: vec![
                "ensure at least one execution witnesses the required condition and reaches completion cleanly".into(),
            ],
            counterexample_names: Vec::new(),
            doom_state: Default::default(),
            causal_trace: Vec::new(),
            triage_category: Some("vacuous_obligation".into()),
        });
        let mut r = PropertyResult::simple(id, Outcome::Fail, reason);
        r.vacuous = true;
        r.vacuous_antecedents = vec![witness.description()];
        r.explanation = Some(explanation.to_string());
        return r;
    }

    let mut r = PropertyResult::simple(
        id,
        Outcome::Pass,
        format!(
            "all {} states verified: '{}' witnessed on every path before '{}'",
            graph.states.len(),
            witness.description(),
            completion.description()
        ),
    );
    r.explanation = Some(explanation.to_string());
    r
}

#[allow(clippy::too_many_arguments)]
fn check_before_completion_per_invocation<S: TransitionSystem>(
    system: &S,
    program: &SemProgram,
    graph: &StateGraph<S::State>,
    id: &str,
    witness: &Predicate,
    target_func: FunctionId,
    explanation: &str,
    complete: bool,
    diagnostics: &mut Vec<DiagnosticRecord>,
) -> PropertyResult {
    if graph.states.is_empty() {
        return PropertyResult::simple(id, Outcome::Unknown, "empty state graph");
    }
    type InvKey = (u64, u64);
    type InvMap = BTreeMap<InvKey, bool>;

    let build_init = |st: &S::State| -> InvMap {
        let mut m = BTreeMap::new();
        for (tid, fid) in system.active_invocations(st, target_func) {
            let sat = system.invocation_satisfies(st, tid, fid, target_func, witness);
            m.insert((tid.0, fid.0), sat);
        }
        m
    };

    let init_map = build_init(&graph.states[0]);
    let mut node_id_of: HashMap<(usize, InvMap), usize> = HashMap::new();
    let mut nodes: Vec<(usize, InvMap)> = vec![(0, init_map.clone())];
    let mut parent: Vec<Option<(usize, StepLabel)>> = vec![None];
    node_id_of.insert((0, init_map), 0);
    let mut queue = VecDeque::new();
    queue.push_back(0usize);

    let mut violating: Option<(usize, String)> = None;
    let mut any_completed = false;
    let fn_name = program.function(target_func).name.clone();

    while let Some(nid) = queue.pop_front() {
        let (s_idx, cur_map) = nodes[nid].clone();
        let src_state = &graph.states[s_idx];

        for (next_idx, label) in &graph.edges[s_idx] {
            let dst_state = &graph.states[*next_idx];
            let next_active = system.active_invocations(dst_state, target_func);
            let next_active_set: BTreeSet<InvKey> =
                next_active.iter().map(|(t, f)| (t.0, f.0)).collect();

            // Any activation present in `src` that is no longer active in `dst` has returned/exited.
            let mut exited_bad: Option<String> = None;
            for (&(tid_v, fid_v), &seen) in &cur_map {
                if !next_active_set.contains(&(tid_v, fid_v)) {
                    if !seen {
                        exited_bad = Some(format!(
                            "invocation (thread={tid_v}, frame={fid_v}) of '{fn_name}' completed without first witnessing '{}'",
                            witness.description()
                        ));
                        break;
                    }
                    any_completed = true;
                }
            }

            let mut next_map: InvMap = BTreeMap::new();
            for (tid, fid) in next_active {
                let prev = cur_map.get(&(tid.0, fid.0)).copied().unwrap_or(false);
                let now = system.invocation_satisfies(dst_state, tid, fid, target_func, witness);
                next_map.insert((tid.0, fid.0), prev || now);
            }

            let key = (*next_idx, next_map.clone());
            let next_nid = if let Some(&existing) = node_id_of.get(&key) {
                existing
            } else {
                let new_id = nodes.len();
                nodes.push((*next_idx, next_map));
                parent.push(Some((nid, label.clone())));
                node_id_of.insert(key, new_id);
                new_id
            };

            if let Some(msg) = exited_bad {
                if parent[next_nid].is_none() && next_nid != 0 {
                    parent[next_nid] = Some((nid, label.clone()));
                }
                violating = Some((next_nid, msg));
                break;
            }

            // Enqueue newly discovered product nodes.
            if next_nid + 1 == nodes.len() {
                let _ = src_state;
                queue.push_back(next_nid);
            }
        }
        if violating.is_some() {
            break;
        }
    }

    if let Some((bad_nid, msg)) = violating {
        let ce = reconstruct_product_trace(&parent, bad_nid);
        let final_idx = nodes[bad_nid].0;
        let state = &graph.states[final_idx];
        let instances = system.instances(state);
        let blocked = system.blocked(state);
        let cir_statements = instances
            .iter()
            .map(|i| cir_ref(program, i.function, i.sid))
            .collect();
        let ce_names: Vec<String> = ce.iter().map(|l| render_step_label(program, l)).collect();
        let causal_trace = super::diagnostics::fold_causal_trace(program, &ce);
        let doom_state = system.doom_snapshot(state);
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: format!("before_completion(per_invocation) '{id}' violated: {msg}"),
            complete,
            counterexample: ce,
            final_instances: instances,
            blocked,
            cir_statements,
            proven_facts: vec![format!("explored {} reachable states ({} product states)", graph.states.len(), nodes.len())],
            repair_hints: vec![
                "ensure every dynamic invocation of the target function satisfies the required condition before returning".into(),
            ],
            counterexample_names: ce_names,
            doom_state,
            causal_trace,
            triage_category: Some("missing_witness_per_invocation".into()),
        });
        let mut r = PropertyResult::simple(id, Outcome::Fail, msg);
        r.explanation = Some(explanation.to_string());
        return r;
    }

    if !complete {
        let mut r = PropertyResult::simple(
            id,
            Outcome::Unknown,
            "no per-invocation violation observed on explored fragment, but search was incomplete",
        );
        r.explanation = Some(explanation.to_string());
        return r;
    }

    if !any_completed {
        let reason = format!(
            "no invocation of '{fn_name}' ever completed after witnessing '{}' (vacuous/dead obligation)",
            witness.description()
        );
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: format!("before_completion(per_invocation) '{id}' failed non-vacuity: {reason}"),
            complete,
            counterexample: Vec::new(),
            final_instances: Vec::new(),
            blocked: Vec::new(),
            cir_statements: Vec::new(),
            proven_facts: vec![format!("exhaustively explored {} reachable states", graph.states.len())],
            repair_hints: vec!["ensure at least one invocation completes after witnessing the obligation".into()],
            counterexample_names: Vec::new(),
            doom_state: Default::default(),
            causal_trace: Vec::new(),
            triage_category: Some("vacuous_obligation".into()),
        });
        let mut r = PropertyResult::simple(id, Outcome::Fail, reason);
        r.vacuous = true;
        r.vacuous_antecedents = vec![witness.description()];
        r.explanation = Some(explanation.to_string());
        return r;
    }

    let mut r = PropertyResult::simple(
        id,
        Outcome::Pass,
        format!(
            "all {} states ({} product states) verified: every invocation of '{fn_name}' witnessed '{}' before returning",
            graph.states.len(),
            nodes.len(),
            witness.description()
        ),
    );
    r.explanation = Some(explanation.to_string());
    r
}

#[allow(clippy::too_many_arguments)]
fn check_channel_delivery<S: TransitionSystem>(
    system: &S,
    program: &SemProgram,
    graph: &StateGraph<S::State>,
    id: &str,
    channel: ResourceId,
    sender: Option<FunctionId>,
    receiver: FunctionId,
    expected_value: Option<&Value>,
    completion: Option<&Predicate>,
    explanation: &str,
    complete: bool,
    diagnostics: &mut Vec<DiagnosticRecord>,
) -> PropertyResult {
    if graph.states.is_empty() {
        return PropertyResult::simple(id, Outcome::Unknown, "empty state graph");
    }
    let cap = program.resource(channel).capacity;
    let init_len = system.channel_buffer(&graph.states[0], channel).len();
    let init_q = vec![false; init_len];

    #[derive(Clone, PartialEq, Eq, Hash)]
    struct DelivKey {
        s_idx: usize,
        q: Vec<bool>,
        delivered: bool,
    }

    let init_key = DelivKey {
        s_idx: 0,
        q: init_q,
        delivered: false,
    };
    let mut visited: HashMap<DelivKey, usize> = HashMap::new();
    let mut keys: Vec<DelivKey> = vec![init_key.clone()];
    let mut parent: Vec<Option<(usize, StepLabel)>> = vec![None];
    visited.insert(init_key, 0);
    let mut queue = VecDeque::new();
    queue.push_back(0usize);

    let mut violating: Option<(usize, String)> = None;
    let mut any_delivered_completion = false;
    let recv_name = program.function(receiver).name.clone();
    let send_name = sender
        .map(|sf| program.function(sf).name.clone())
        .unwrap_or_else(|| "*".into());

    while let Some(nid) = queue.pop_front() {
        let cur = keys[nid].clone();
        let src = &graph.states[cur.s_idx];
        let is_chk = match completion {
            Some(c) => system.satisfied(src, c),
            None => graph.processed[cur.s_idx] && !graph.had_boundary[cur.s_idx] && graph.edges[cur.s_idx].is_empty(),
        };
        if is_chk {
            if !cur.delivered {
                let msg = match expected_value {
                    Some(ev) => format!(
                        "execution reached completion without '{recv_name}' receiving a message from '{send_name}' with value {}",
                        ev.canonical()
                    ),
                    None => format!(
                        "execution reached completion without '{recv_name}' receiving a message originating from '{send_name}'"
                    ),
                };
                violating = Some((nid, msg));
                break;
            }
            any_delivered_completion = true;
        }

        let src_buf = system.channel_buffer(src, channel);
        let src_blocked = system.blocked(src);
        let src_insts = system.instances(src);

        for (next_idx, label) in &graph.edges[cur.s_idx] {
            let dst = &graph.states[*next_idx];
            let dst_buf = system.channel_buffer(dst, channel);
            let dst_blocked = system.blocked(dst);
            let actor_func = label.origin.function;
            let actor_tid = label.thread;
            let actor_pc = label.origin.sid;
            let stmt_op = actor_pc
                .and_then(|pc| program.function(actor_func).body.get(pc))
                .map(|s| &s.op);
            let actor_still_blocked = actor_tid
                .is_some_and(|t| dst_blocked.iter().any(|b| b.thread == t));

            let mut next_q = cur.q.clone();
            let mut next_deliv = cur.delivered;

            let check_recv_effect = |recv_t: ThreadId, recv_f: FunctionId, recv_pc: Option<usize>, val: &Value| -> bool {
                match recv_pc.and_then(|pc| system.read_recv_dst_value(dst, recv_t, recv_f, pc)) {
                    Some(Some(written)) => &written == val,
                    Some(None) => true,
                    None => true,
                }
            };

            if cap == 0 {
                if !actor_still_blocked {
                    if let Some(SemOp::ChannelSend { channel: c, .. }) = stmt_op
                        && *c == channel
                    {
                        for b in &src_blocked {
                            if b.kind == BlockKind::ChannelRecv
                                && b.resource == Some(channel)
                                && !dst_blocked.iter().any(|db| db.thread == b.thread && db.kind == b.kind && db.resource == b.resource)
                            {
                                let recv_inst = src_insts.iter().find(|i| i.thread == b.thread);
                                let recv_f = recv_inst.map(|i| i.function).unwrap_or(actor_func);
                                let recv_pc = recv_inst.and_then(|i| i.sid);
                                let val = actor_tid.and_then(|st| {
                                    system
                                        .pending_send_value(src, st, channel)
                                        .or_else(|| actor_pc.and_then(|pc| system.eval_channel_send_expr(src, st, actor_func, pc)))
                                });
                                let val_ok = match (expected_value, val.as_ref()) {
                                    (None, _) => true,
                                    (Some(ev), Some(v)) => v == ev,
                                    (Some(_), None) => false,
                                };
                                let eff_ok = val.as_ref().is_none_or(|v| check_recv_effect(b.thread, recv_f, recv_pc, v));
                                if sender.is_none_or(|sf| sf == actor_func) && recv_f == receiver && val_ok && eff_ok {
                                    next_deliv = true;
                                }
                            }
                        }
                    } else if let Some(SemOp::ChannelRecv { channel: c, .. }) = stmt_op
                        && *c == channel
                    {
                        for b in &src_blocked {
                            if b.kind == BlockKind::ChannelSend
                                && b.resource == Some(channel)
                                && !dst_blocked.iter().any(|db| db.thread == b.thread && db.kind == b.kind && db.resource == b.resource)
                            {
                                let send_f = src_insts
                                    .iter()
                                    .find(|i| i.thread == b.thread)
                                    .map(|i| i.function)
                                    .unwrap_or(actor_func);
                                let val = system.pending_send_value(src, b.thread, channel);
                                let val_ok = match (expected_value, val.as_ref()) {
                                    (None, _) => true,
                                    (Some(ev), Some(v)) => v == ev,
                                    (Some(_), None) => false,
                                };
                                let eff_ok = actor_tid
                                    .zip(val.as_ref())
                                    .is_none_or(|(rt, v)| check_recv_effect(rt, actor_func, actor_pc, v));
                                if sender.is_none_or(|sf| sf == send_f) && actor_func == receiver && val_ok && eff_ok {
                                    next_deliv = true;
                                }
                            }
                        }
                    }
                }
            } else if !actor_still_blocked {
                if let Some(SemOp::ChannelSend { channel: c, .. }) = stmt_op
                    && *c == channel
                    && dst_buf.len() == src_buf.len() + 1
                {
                    next_q.push(sender.is_none_or(|sf| sf == actor_func));
                } else if let Some(SemOp::ChannelRecv { channel: c, .. }) = stmt_op
                    && *c == channel
                    && dst_buf.len() + 1 == src_buf.len()
                {
                    let from_req = if !next_q.is_empty() {
                        next_q.remove(0)
                    } else {
                        false
                    };
                    let msg_val = src_buf.first();
                    let val_ok = match (expected_value, msg_val) {
                        (None, _) => true,
                        (Some(ev), Some(v)) => v == ev,
                        (Some(_), None) => false,
                    };
                    let eff_ok = actor_tid
                        .zip(msg_val)
                        .is_none_or(|(rt, v)| check_recv_effect(rt, actor_func, actor_pc, v));
                    if actor_func == receiver && (sender.is_none() || from_req) && val_ok && eff_ok {
                        next_deliv = true;
                    }
                }
            }

            let nk = DelivKey {
                s_idx: *next_idx,
                q: next_q,
                delivered: next_deliv,
            };
            if !visited.contains_key(&nk) {
                let new_id = keys.len();
                keys.push(nk.clone());
                parent.push(Some((nid, label.clone())));
                visited.insert(nk, new_id);
                queue.push_back(new_id);
            }
        }
    }

    if let Some((bad_nid, msg)) = violating {
        let ce = reconstruct_product_trace(&parent, bad_nid);
        let final_idx = keys[bad_nid].s_idx;
        let state = &graph.states[final_idx];
        let instances = system.instances(state);
        let blocked = system.blocked(state);
        let cir_statements = instances
            .iter()
            .map(|i| cir_ref(program, i.function, i.sid))
            .collect();
        let ce_names: Vec<String> = ce.iter().map(|l| render_step_label(program, l)).collect();
        let causal_trace = super::diagnostics::fold_causal_trace(program, &ce);
        let doom_state = system.doom_snapshot(state);
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: format!("channel_delivery '{id}' violated: {msg}"),
            complete,
            counterexample: ce,
            final_instances: instances,
            blocked,
            cir_statements,
            proven_facts: vec![format!("explored {} reachable states ({} product states)", graph.states.len(), keys.len())],
            repair_hints: vec![
                "ensure the intended receiver consumes the message directly from the required sender with the expected value".into(),
            ],
            counterexample_names: ce_names,
            doom_state,
            causal_trace,
            triage_category: Some("channel_delivery_violation".into()),
        });
        let mut r = PropertyResult::simple(id, Outcome::Fail, msg);
        r.explanation = Some(explanation.to_string());
        return r;
    }

    if !complete {
        let mut r = PropertyResult::simple(
            id,
            Outcome::Unknown,
            "channel delivery not violated on explored fragment, but search was incomplete",
        );
        r.explanation = Some(explanation.to_string());
        return r;
    }

    if !any_delivered_completion {
        let reason = format!(
            "channel_delivery '{id}' never completed delivery from '{send_name}' to '{recv_name}' (vacuous/dead obligation)"
        );
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: reason.clone(),
            complete,
            counterexample: Vec::new(),
            final_instances: Vec::new(),
            blocked: Vec::new(),
            cir_statements: Vec::new(),
            proven_facts: vec![format!("exhaustively explored {} reachable states", graph.states.len())],
            repair_hints: vec!["ensure at least one execution delivers the required message and reaches completion".into()],
            counterexample_names: Vec::new(),
            doom_state: Default::default(),
            causal_trace: Vec::new(),
            triage_category: Some("vacuous_obligation".into()),
        });
        let mut r = PropertyResult::simple(id, Outcome::Fail, reason);
        r.vacuous = true;
        r.vacuous_antecedents = vec![explanation.to_string()];
        r.explanation = Some(explanation.to_string());
        return r;
    }

    let mut r = PropertyResult::simple(
        id,
        Outcome::Pass,
        format!(
            "all {} states ({} product states) verified: '{recv_name}' received required message from '{send_name}' on every execution",
            graph.states.len(),
            keys.len()
        ),
    );
    r.explanation = Some(explanation.to_string());
    r
}

#[derive(Debug, Clone)]
struct CompletedActionEvent {
    op: String,
    function: FunctionId,
    resource: Option<ResourceId>,
}

fn step_matches_action(ev: &CompletedActionEvent, step: &ActionStep) -> bool {
    ev.op == step.op
        && step.function.is_none_or(|f| f == ev.function)
        && step.resource.is_none_or(|r| Some(r) == ev.resource)
}

fn step_in_monitored_alphabet(ev: &CompletedActionEvent, steps: &[ActionStep]) -> bool {
    steps.iter().any(|s| {
        s.op == ev.op || (s.resource.is_some() && s.resource == ev.resource)
    })
}

fn transition_completed_actions<S: TransitionSystem>(
    system: &S,
    program: &SemProgram,
    src: &S::State,
    label: &StepLabel,
    dst: &S::State,
) -> Vec<CompletedActionEvent> {
    let mut out = Vec::new();
    let func_id = label.origin.function;
    let stmt_op = label
        .origin
        .sid
        .and_then(|pc| program.function(func_id).body.get(pc))
        .map(|s| &s.op);
    let src_blocked = system.blocked(src);
    let dst_blocked = system.blocked(dst);
    let src_instances = system.instances(src);
    let dst_instances = system.instances(dst);
    let actor_still_blocked = label
        .thread
        .is_some_and(|t| dst_blocked.iter().any(|b| b.thread == t));

    let find_src_func = |tid: ThreadId| -> FunctionId {
        src_instances
            .iter()
            .find(|i| i.thread == tid)
            .map(|i| i.function)
            .unwrap_or(func_id)
    };

    if let Some(op) = stmt_op {
        match op {
            SemOp::ChannelSend { channel, .. } => {
                if !actor_still_blocked {
                    out.push(CompletedActionEvent {
                        op: "channel_send".into(),
                        function: func_id,
                        resource: Some(*channel),
                    });
                    // If a waiting consumer on the same channel became unblocked, pair in causal order.
                    for b in &src_blocked {
                        if b.kind == BlockKind::ChannelRecv
                            && b.resource == Some(*channel)
                            && !dst_blocked
                                .iter()
                                .any(|db| db.thread == b.thread && db.kind == b.kind && db.resource == b.resource)
                        {
                            out.push(CompletedActionEvent {
                                op: "channel_recv".into(),
                                function: find_src_func(b.thread),
                                resource: Some(*channel),
                            });
                        }
                    }
                }
            }
            SemOp::ChannelRecv { channel, .. } => {
                if !actor_still_blocked {
                    // If a waiting sender on the same channel was rendezvous-unblocked, emit send before recv.
                    for b in &src_blocked {
                        if b.kind == BlockKind::ChannelSend
                            && b.resource == Some(*channel)
                            && !dst_blocked
                                .iter()
                                .any(|db| db.thread == b.thread && db.kind == b.kind && db.resource == b.resource)
                        {
                            out.push(CompletedActionEvent {
                                op: "channel_send".into(),
                                function: find_src_func(b.thread),
                                resource: Some(*channel),
                            });
                        }
                    }
                    out.push(CompletedActionEvent {
                        op: "channel_recv".into(),
                        function: func_id,
                        resource: Some(*channel),
                    });
                }
            }
            SemOp::MutexLock { resource } if !actor_still_blocked => {
                out.push(CompletedActionEvent {
                    op: "mutex_lock".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::MutexUnlock { resource } => {
                out.push(CompletedActionEvent {
                    op: "mutex_unlock".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::RwLockRead { resource } if !actor_still_blocked => {
                out.push(CompletedActionEvent {
                    op: "rwlock_read".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::RwLockWrite { resource } if !actor_still_blocked => {
                out.push(CompletedActionEvent {
                    op: "rwlock_write".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::RwLockUnlock { resource } => {
                out.push(CompletedActionEvent {
                    op: "rwlock_unlock".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::CondvarWait { condvar, .. } if !actor_still_blocked => {
                out.push(CompletedActionEvent {
                    op: "condvar_wait".into(),
                    function: func_id,
                    resource: Some(*condvar),
                });
            }
            SemOp::CondvarNotify { condvar } => {
                out.push(CompletedActionEvent {
                    op: "condvar_notify".into(),
                    function: func_id,
                    resource: Some(*condvar),
                });
            }
            SemOp::CondvarNotifyAll { condvar } => {
                out.push(CompletedActionEvent {
                    op: "condvar_notify_all".into(),
                    function: func_id,
                    resource: Some(*condvar),
                });
            }
            SemOp::SemaphoreAcquire { resource, .. } if !actor_still_blocked => {
                out.push(CompletedActionEvent {
                    op: "semaphore_acquire".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::SemaphoreRelease { resource, .. } => {
                out.push(CompletedActionEvent {
                    op: "semaphore_release".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::Spawn { .. } => {
                out.push(CompletedActionEvent {
                    op: "spawn".into(),
                    function: func_id,
                    resource: None,
                });
            }
            SemOp::Join { .. } if !actor_still_blocked => {
                out.push(CompletedActionEvent {
                    op: "join".into(),
                    function: func_id,
                    resource: None,
                });
            }
            SemOp::WriteShared { resource, .. } => {
                out.push(CompletedActionEvent {
                    op: "write_shared".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::ReadShared { resource, .. } => {
                out.push(CompletedActionEvent {
                    op: "read_shared".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::AtomicStore { resource, .. } => {
                out.push(CompletedActionEvent {
                    op: "atomic_store".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::AtomicLoad { resource, .. } => {
                out.push(CompletedActionEvent {
                    op: "atomic_load".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            SemOp::AtomicCas { resource, .. } => {
                out.push(CompletedActionEvent {
                    op: "atomic_cas".into(),
                    function: func_id,
                    resource: Some(*resource),
                });
            }
            _ => {}
        }
    }

    let actor_finished = matches!(stmt_op, Some(SemOp::Return { .. }))
        || label.origin.phase == Phase::Complete
        || dst_instances.iter().any(|di| {
            Some(di.thread) == label.thread
                && di.function == func_id
                && di.status == "finished"
                && !src_instances
                    .iter()
                    .any(|si| si.thread == di.thread && si.function == func_id && si.status == "finished")
        });
    if actor_finished {
        out.push(CompletedActionEvent {
            op: "function_completed".into(),
            function: func_id,
            resource: None,
        });
    }

    out
}

fn reconstruct_product_trace(
    parent: &[Option<(usize, StepLabel)>],
    target_key: usize,
) -> Vec<StepLabel> {
    let mut ce = Vec::new();
    let mut cur = target_key;
    while let Some((prev_key, lbl)) = &parent[cur] {
        ce.push(lbl.clone());
        cur = *prev_key;
    }
    ce.reverse();
    ce
}

#[allow(clippy::too_many_arguments)]
fn check_action_sequence<S: TransitionSystem>(
    system: &S,
    program: &SemProgram,
    graph: &StateGraph<S::State>,
    id: &str,
    steps: &[ActionStep],
    mode: ActionSequenceMode,
    completion: Option<&Predicate>,
    explanation: &str,
    complete: bool,
    diagnostics: &mut Vec<DiagnosticRecord>,
) -> PropertyResult {
    if graph.states.is_empty() || steps.is_empty() {
        return PropertyResult::simple(id, Outcome::Unknown, "empty graph or sequence");
    }
    let k = steps.len();
    let num_phases = k + 1;
    let total_keys = graph.states.len() * num_phases;
    let mut visited = vec![false; total_keys];
    let mut parent: Vec<Option<(usize, StepLabel)>> = vec![None; total_keys];
    let mut queue = VecDeque::new();
    let mut actions_cache: HashMap<(usize, usize, String), Vec<CompletedActionEvent>> = HashMap::new();

    visited[0] = true;
    queue.push_back((0usize, 0usize));

    let mut violating_key: Option<(usize, String)> = None;
    let mut any_full_completion = false;

    while let Some((s_idx, phase)) = queue.pop_front() {
        let state = &graph.states[s_idx];
        let is_checkpoint = match completion {
            Some(c) => system.satisfied(state, c),
            None => graph.processed[s_idx] && !graph.had_boundary[s_idx] && graph.edges[s_idx].is_empty(),
        };
        if is_checkpoint {
            if phase < k {
                let expected = &steps[phase];
                violating_key = Some((
                    s_idx * num_phases + phase,
                    format!(
                        "execution terminated/completed at phase {phase}/{k} without completing step '{}' (function={})",
                        expected.op,
                        expected
                            .function
                            .map(|f| program.function(f).name.clone())
                            .unwrap_or_else(|| "*".into())
                    ),
                ));
                break;
            }
            any_full_completion = true;
        }

        for (next_idx, label) in &graph.edges[s_idx] {
            let ck = (s_idx, *next_idx, format!("{label:?}"));
            let events = actions_cache.entry(ck).or_insert_with(|| {
                transition_completed_actions(system, program, state, label, &graph.states[*next_idx])
            });
            let mut next_phase = phase;
            let mut strict_violation: Option<String> = None;
            for ev in events.iter() {
                if next_phase < k && step_matches_action(ev, &steps[next_phase]) {
                    next_phase += 1;
                } else if mode == ActionSequenceMode::Strict && step_in_monitored_alphabet(ev, steps) {
                    strict_violation = Some(format!(
                        "strict sequence violation at phase {next_phase}/{k}: unexpected '{}' in '{}'",
                        ev.op,
                        program.function(ev.function).name
                    ));
                    break;
                }
            }
            if let Some(msg) = strict_violation {
                let next_key = next_idx * num_phases + next_phase;
                if parent[next_key].is_none() && next_key != 0 {
                    parent[next_key] = Some((s_idx * num_phases + phase, label.clone()));
                }
                violating_key = Some((next_key, msg));
                break;
            }
            let next_key = next_idx * num_phases + next_phase;
            if !visited[next_key] {
                visited[next_key] = true;
                parent[next_key] = Some((s_idx * num_phases + phase, label.clone()));
                queue.push_back((*next_idx, next_phase));
            }
        }
        if violating_key.is_some() {
            break;
        }
    }

    if let Some((bad_key, msg)) = violating_key {
        let ce = reconstruct_product_trace(&parent, bad_key);
        let final_idx = bad_key / num_phases;
        let state = &graph.states[final_idx];
        let instances = system.instances(state);
        let blocked = system.blocked(state);
        let cir_statements = instances
            .iter()
            .map(|i| cir_ref(program, i.function, i.sid))
            .collect();
        let ce_names: Vec<String> = ce.iter().map(|l| render_step_label(program, l)).collect();
        let causal_trace = super::diagnostics::fold_causal_trace(program, &ce);
        let doom_state = system.doom_snapshot(state);
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: format!("action_sequence '{id}' violated: {msg}"),
            complete,
            counterexample: ce,
            final_instances: instances,
            blocked,
            cir_statements,
            proven_facts: vec![format!("explored {} reachable states", graph.states.len())],
            repair_hints: vec![
                "ensure the required worker/channel operations actually execute on the specified roles and resources in order".into(),
            ],
            counterexample_names: ce_names,
            doom_state,
            causal_trace,
            triage_category: Some("missing_action_sequence".into()),
        });
        let mut r = PropertyResult::simple(id, Outcome::Fail, msg);
        r.explanation = Some(explanation.to_string());
        return r;
    }

    if !complete {
        let mut r = PropertyResult::simple(
            id,
            Outcome::Unknown,
            "action sequence not violated on explored fragment, but search was incomplete",
        );
        r.explanation = Some(explanation.to_string());
        return r;
    }

    if !any_full_completion {
        let reason = format!(
            "action sequence '{id}' of {k} step(s) never completed across any execution (vacuous/livelocked)"
        );
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: reason.clone(),
            complete,
            counterexample: Vec::new(),
            final_instances: Vec::new(),
            blocked: Vec::new(),
            cir_statements: Vec::new(),
            proven_facts: vec![format!(
                "exhaustively explored {} reachable states",
                graph.states.len()
            )],
            repair_hints: vec![
                "ensure at least one complete execution traverses all required action steps".into(),
            ],
            counterexample_names: Vec::new(),
            doom_state: Default::default(),
            causal_trace: Vec::new(),
            triage_category: Some("vacuous_obligation".into()),
        });
        let mut r = PropertyResult::simple(id, Outcome::Fail, reason);
        r.vacuous = true;
        r.vacuous_antecedents = vec![explanation.to_string()];
        r.explanation = Some(explanation.to_string());
        return r;
    }

    let mut r = PropertyResult::simple(
        id,
        Outcome::Pass,
        format!(
            "all {} states verified: {k}-step action sequence completed on every execution",
            graph.states.len()
        ),
    );
    r.explanation = Some(explanation.to_string());
    r
}

struct GraphObligationView<'a, S: TransitionSystem> {
    system: &'a S,
    program: &'a SemProgram,
    graph: &'a StateGraph<S::State>,
    deadlock_set: HashSet<usize>,
    lock_resources: Vec<ResourceId>,
}

impl<'a, S: TransitionSystem> GraphObligationView<'a, S> {
    fn new(system: &'a S, program: &'a SemProgram, graph: &'a StateGraph<S::State>) -> Self {
        let deadlock_set = graph
            .states
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                (graph.processed[i]
                    && !graph.had_boundary[i]
                    && graph.edges[i].is_empty()
                    && !system.is_finished(s))
                .then_some(i)
            })
            .collect();
        let lock_resources = program
            .resources()
            .iter()
            .filter(|r| matches!(r.kind, ResKind::Mutex | ResKind::RwLock))
            .map(|r| r.id)
            .collect();
        Self {
            system,
            program,
            graph,
            deadlock_set,
            lock_resources,
        }
    }

    fn site_place(func: FunctionId, sid: Option<usize>) -> PlaceId {
        PlaceId((func.0 as usize) * 1024 + sid.unwrap_or(0))
    }

    fn thread_place(&self, state_idx: usize, tid: u32) -> PlaceId {
        self.system
            .instances(&self.graph.states[state_idx])
            .into_iter()
            .find(|i| i.thread.0 as u32 == tid)
            .map_or(PlaceId(0), |i| Self::site_place(i.function, i.sid))
    }
}

impl<S: TransitionSystem> ObligationStateView for GraphObligationView<'_, S> {
    fn is_deadlock_state(&self, state_idx: usize) -> bool {
        self.deadlock_set.contains(&state_idx)
    }

    fn all_threads_finished(&self, state_idx: usize) -> bool {
        self.system.is_finished(&self.graph.states[state_idx])
    }

    fn all_locks_restored(&self, state_idx: usize) -> bool {
        let st = &self.graph.states[state_idx];
        self.lock_resources
            .iter()
            .all(|&r| self.system.satisfied(st, &Predicate::MutexFree(r)))
    }

    fn thread_ids(&self, state_idx: usize) -> Vec<u32> {
        let ids: BTreeSet<u32> = self
            .system
            .instances(&self.graph.states[state_idx])
            .into_iter()
            .map(|i| i.thread.0 as u32)
            .collect();
        ids.into_iter().collect()
    }

    fn thread_active(&self, state_idx: usize, tid: u32) -> bool {
        self.system
            .instances(&self.graph.states[state_idx])
            .into_iter()
            .any(|i| i.thread.0 as u32 == tid && i.status != "finished")
    }

    fn condvar_wait_sites(&self, state_idx: usize) -> Vec<(u32, PlaceId)> {
        self.system
            .blocked(&self.graph.states[state_idx])
            .into_iter()
            .filter(|b| b.kind == BlockKind::Condvar)
            .map(|b| {
                let tid = b.thread.0 as u32;
                (tid, self.thread_place(state_idx, tid))
            })
            .collect()
    }

    fn at_condvar_wait(&self, state_idx: usize, tid: u32, place: PlaceId) -> bool {
        self.system
            .blocked(&self.graph.states[state_idx])
            .into_iter()
            .any(|b| {
                b.kind == BlockKind::Condvar
                    && b.thread.0 as u32 == tid
                    && self.thread_place(state_idx, tid) == place
            })
    }

    fn contend_sites(&self, state_idx: usize) -> Vec<(u32, PlaceId)> {
        self.system
            .blocked(&self.graph.states[state_idx])
            .into_iter()
            .filter(|b| {
                matches!(
                    b.kind,
                    BlockKind::Lock
                        | BlockKind::Semaphore
                        | BlockKind::ChannelSend
                        | BlockKind::ChannelRecv
                )
            })
            .map(|b| {
                let tid = b.thread.0 as u32;
                (tid, self.thread_place(state_idx, tid))
            })
            .collect()
    }

    fn at_contend(&self, state_idx: usize, tid: u32, place: PlaceId) -> bool {
        self.system
            .blocked(&self.graph.states[state_idx])
            .into_iter()
            .any(|b| {
                matches!(
                    b.kind,
                    BlockKind::Lock
                        | BlockKind::Semaphore
                        | BlockKind::ChannelSend
                        | BlockKind::ChannelRecv
                ) && b.thread.0 as u32 == tid
                    && self.thread_place(state_idx, tid) == place
            })
    }

    fn contend_resume_enabled(&self, state_idx: usize, tid: u32, place: PlaceId) -> bool {
        if !self.at_contend(state_idx, tid, place) {
            return false;
        }
        self.graph.edges[state_idx]
            .iter()
            .any(|(_, lbl)| lbl.thread == Some(ThreadId(tid as u64)))
    }

    fn double_lock_detail(&self, state_idx: usize) -> Option<(u32, String)> {
        let state = &self.graph.states[state_idx];
        let doom = self.system.doom_snapshot(state);
        let insts = self.system.instances(state);
        for inst in insts {
            if inst.status == "finished" {
                continue;
            }
            let Some(sid) = inst.sid else { continue };
            let Some(stmt) = self.program.function(inst.function).body.get(sid) else {
                continue;
            };
            let lock_res = match &stmt.op {
                SemOp::MutexLock { resource } | SemOp::RwLockWrite { resource } => *resource,
                _ => continue,
            };
            let r = self.program.resource(lock_res);
            let r_fqn = fqn::fqn(self.program.module_name(r.module), &r.name);
            let tid = inst.thread.0 as u32;
            if doom
                .threads
                .iter()
                .any(|t| t.thread == tid && t.holds.iter().any(|h| h == &r_fqn))
            {
                return Some((tid, r_fqn));
            }
        }
        None
    }

    fn data_race_detail(&self, state_idx: usize) -> Option<String> {
        let state = &self.graph.states[state_idx];
        let insts = self.system.instances(state);
        let runnable: Vec<_> = insts
            .into_iter()
            .filter(|i| matches!(i.status.as_str(), "runnable" | "running"))
            .filter_map(|i| {
                let sid = i.sid?;
                let stmt = self.program.function(i.function).body.get(sid)?;
                let (reads, writes) = concir_engine::hln::lower::stmt_rw_vars(self.program, stmt);
                (!reads.is_empty() || !writes.is_empty())
                    .then_some((i.thread.0 as u32, reads, writes))
            })
            .collect();
        for i in 0..runnable.len() {
            let (tid1, r1, w1) = &runnable[i];
            for j in (i + 1)..runnable.len() {
                let (tid2, r2, w2) = &runnable[j];
                if tid1 == tid2 {
                    continue;
                }
                for &v in w1 {
                    if w2.contains(&v) || r2.contains(&v) {
                        let res = self.program.resource(ResourceId(v as u32));
                        return Some(fqn::fqn(self.program.module_name(res.module), &res.name));
                    }
                }
                for &v in w2 {
                    if r1.contains(&v) {
                        let res = self.program.resource(ResourceId(v as u32));
                        return Some(fqn::fqn(self.program.module_name(res.module), &res.name));
                    }
                }
            }
        }
        None
    }

    fn weak_ordering_hazard_detail(&self, state_idx: usize) -> Option<String> {
        use concir_ir::ast::MemoryOrdering;
        // Collect per-atomic accesses across distinct functions/threads in the program,
        // and check if any atomic is currently accessed with Relaxed ordering in this state
        // while a non-SeqCst/Release-Acquire cross-thread handoff or shared Var exists.
        let has_shared_var = self
            .program
            .resources()
            .iter()
            .any(|r| r.kind == ResKind::Var);
        let state = &self.graph.states[state_idx];
        let insts = self.system.instances(state);
        for inst in &insts {
            if inst.status == "finished" {
                continue;
            }
            let Some(sid) = inst.sid else { continue };
            let Some(stmt) = self.program.function(inst.function).body.get(sid) else {
                continue;
            };
            let (atomic_res, is_write, ord) = match &stmt.op {
                SemOp::AtomicLoad { resource, ordering, .. } => (*resource, false, *ordering),
                SemOp::AtomicStore { resource, ordering, .. } => (*resource, true, *ordering),
                SemOp::AtomicCas { resource, ordering, .. } => (*resource, true, *ordering),
                _ => continue,
            };
            if ord != MemoryOrdering::Relaxed {
                continue;
            }
            // Check whether another function accesses this same atomic (cross-thread handoff hazard).
            let mut cross_func_reader = false;
            let mut cross_func_writer = false;
            for f in self.program.functions() {
                if f.id == inst.function {
                    continue;
                }
                for st in &f.body {
                    match &st.op {
                        SemOp::AtomicLoad { resource, .. } if *resource == atomic_res => {
                            cross_func_reader = true;
                        }
                        SemOp::AtomicStore { resource, .. } | SemOp::AtomicCas { resource, .. }
                            if *resource == atomic_res =>
                        {
                            cross_func_writer = true;
                        }
                        _ => {}
                    }
                }
            }
            let cross_thread_conflict = if is_write {
                cross_func_reader || cross_func_writer
            } else {
                cross_func_writer
            };
            if cross_thread_conflict && (has_shared_var || cross_func_writer) {
                let res = self.program.resource(atomic_res);
                let r_fqn = fqn::fqn(self.program.module_name(res.module), &res.name);
                return Some(format!(
                    "atomic '{r_fqn}' accessed with Relaxed ordering across threads; use Release/Acquire or SeqCst"
                ));
            }
        }
        None
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_health_property<S: TransitionSystem>(
    system: &S,
    program: &SemProgram,
    graph: &StateGraph<S::State>,
    id: &str,
    checks: &[BugKind],
    explanation: &str,
    complete: bool,
    diagnostics: &mut Vec<DiagnosticRecord>,
) -> PropertyResult {
    let (edges, edge_labels) = flatten_graph_edges(graph);
    let view = GraphObligationView::new(system, program, graph);
    let report = check_obligations_graph(graph.states.len(), 0, &edges, !complete, checks, &view);

    if let Some(v) = report.violations.first() {
        let is_safety_violation = matches!(
            v.kind,
            BugKind::Deadlock | BugKind::ResourceLeak | BugKind::DoubleLock | BugKind::DataRace | BugKind::WeakOrderingHazard
        );
        if !complete && !is_safety_violation {
            let can_reach_frontier = super::diagnostics::frontier_reachable_set(graph);
            let touches_boundary = v.trace.as_ref().is_none_or(|tr| {
                let any_frontier = tr
                    .prefix_states
                    .iter()
                    .chain(tr.cycle_states.iter())
                    .any(|&s| !graph.processed[s] || graph.had_boundary[s]);
                let open_prefix = tr.cycle_states.is_empty()
                    && tr
                        .prefix_states
                        .iter()
                        .any(|&s| can_reach_frontier.contains(&s));
                any_frontier || open_prefix
            });
            if touches_boundary {
                return PropertyResult {
                    id: id.into(),
                    outcome: Outcome::Unknown,
                    detail: format!(
                        "health check '{}' inconclusive because exploration was incomplete",
                        v.kind.label()
                    ),
                    vacuous: false,
                    vacuous_antecedents: Vec::new(),
                    explanation: Some(explanation.to_string()),
                    kind: None,
                    scope: None,
                    complete: None,
                    evidence_ref: None,
                };
            }
        }

        let (ce, final_idx) = if let Some(tr) = &v.trace {
            let mut steps = Vec::new();
            for &tag in tr.prefix_edges.iter().chain(tr.cycle_edges.iter()) {
                if let Some(lbl) = edge_labels.get(tag) {
                    steps.push(lbl.clone());
                }
            }
            let idx = tr
                .cycle_states
                .last()
                .or_else(|| tr.prefix_states.last())
                .copied()
                .unwrap_or(0);
            (steps, idx)
        } else {
            (Vec::new(), 0)
        };
        let state = &graph.states[final_idx];
        let instances = system.instances(state);
        let blocked = system.blocked(state);
        let cir_statements = instances
            .iter()
            .map(|i| cir_ref(program, i.function, i.sid))
            .collect();
        let ce_names: Vec<String> = ce.iter().map(|l| render_step_label(program, l)).collect();
        let causal_trace = super::diagnostics::fold_causal_trace(program, &ce);
        let doom_state = system.doom_snapshot(state);
        let triage = super::diagnostics::classify_triage(id, Some(v.kind), &doom_state, false, false);
        diagnostics.push(DiagnosticRecord {
            property: id.into(),
            outcome: Outcome::Fail,
            message: format!("health check '{}' failed: {}", v.kind.label(), v.message),
            complete,
            counterexample: ce,
            final_instances: instances,
            blocked,
            cir_statements,
            proven_facts: vec![
                format!("obligation formula: {}", v.formula),
                format!("explored {} reachable states", graph.states.len()),
            ],
            repair_hints: doom_hints(&doom_state),
            counterexample_names: ce_names,
            doom_state,
            causal_trace,
            triage_category: Some(triage),
        });
        return PropertyResult {
            id: id.into(),
            outcome: Outcome::Fail,
            detail: v.message.clone(),
            vacuous: false,
            vacuous_antecedents: Vec::new(),
            explanation: Some(explanation.to_string()),
            kind: None,
            scope: None,
            complete: None,
            evidence_ref: None,
        };
    }

    if !complete {
        return PropertyResult {
            id: id.into(),
            outcome: Outcome::Unknown,
            detail: "health obligations held on explored fragment, but search was incomplete".into(),
            vacuous: false,
            vacuous_antecedents: Vec::new(),
            explanation: Some(explanation.to_string()),
            kind: None,
            scope: None,
            complete: None,
            evidence_ref: None,
        };
    }

    PropertyResult {
        id: id.into(),
        outcome: Outcome::Pass,
        detail: format!(
            "all {} concurrency health obligation(s) passed across {} states",
            report.checks_run.len(),
            graph.states.len()
        ),
        vacuous: false,
        vacuous_antecedents: Vec::new(),
        explanation: Some(explanation.to_string()),
        kind: None,
        scope: None,
        complete: None,
        evidence_ref: None,
    }
}

pub(super) fn flatten_graph_edges<S>(graph: &StateGraph<S>) -> (Vec<(usize, usize, usize)>, Vec<StepLabel>) {
    let mut edges = Vec::new();
    let mut labels = Vec::new();
    for (src, outs) in graph.edges.iter().enumerate() {
        for (dst, label) in outs {
            let tag = labels.len();
            labels.push(label.clone());
            edges.push((src, *dst, tag));
        }
    }
    (edges, labels)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_temporal_result<S: TransitionSystem>(
    system: &S,
    program: &SemProgram,
    graph: &StateGraph<S::State>,
    id: &str,
    logic: &str,
    non_vacuous: bool,
    explanation: &str,
    res: unipn::analysis::temporal::TemporalCheckResult,
    edge_labels: &[StepLabel],
    complete: bool,
    diagnostics: &mut Vec<DiagnosticRecord>,
) -> PropertyResult {
    if res.satisfied {
        if !complete {
            return PropertyResult {
                id: id.into(),
                outcome: Outcome::Unknown,
                detail: format!("{logic} property held on the explored fragment, but the search was incomplete"),
                vacuous: res.vacuous,
                vacuous_antecedents: res.vacuous_antecedents,
                explanation: Some(explanation.to_string()),
                kind: None,
                scope: None,
                complete: None,
                evidence_ref: None,
            };
        }
        if non_vacuous && res.vacuous {
            let antecedents = if res.vacuous_antecedents.is_empty() {
                "implication antecedent".to_string()
            } else {
                res.vacuous_antecedents.join("; ")
            };
            diagnostics.push(DiagnosticRecord {
                property: id.into(),
                outcome: Outcome::Fail,
                message: format!(
                    "{logic} property '{id}' passed vacuously because implication antecedent(s) [{antecedents}] are never reachable in any execution"
                ),
                complete,
                counterexample: Vec::new(),
                final_instances: Vec::new(),
                blocked: Vec::new(),
                cir_statements: Vec::new(),
                proven_facts: vec![
                    format!("exhaustively explored {} reachable states", graph.states.len()),
                    format!("unreachable antecedent(s): {antecedents}"),
                ],
                repair_hints: vec![
                    "ensure the modeled program can reach the trigger/antecedent condition, or check whether a dead branch/wrong initial state prevents it".into(),
                ],
                counterexample_names: Vec::new(),
                doom_state: Default::default(),
                causal_trace: Vec::new(),
                triage_category: Some("vacuous_implication".into()),
            });
            return PropertyResult {
                id: id.into(),
                outcome: Outcome::Fail,
                detail: format!(
                    "vacuous pass rejected (non_vacuous=true): implication antecedent(s) [{antecedents}] are never reachable in any execution"
                ),
                vacuous: true,
                vacuous_antecedents: res.vacuous_antecedents,
                explanation: Some(explanation.to_string()),
                kind: None,
                scope: None,
                complete: None,
                evidence_ref: None,
            };
        }
        return PropertyResult {
            id: id.into(),
            outcome: Outcome::Pass,
            detail: format!("{logic} formula satisfied across all {} reachable states", graph.states.len()),
            vacuous: res.vacuous,
            vacuous_antecedents: res.vacuous_antecedents,
            explanation: Some(explanation.to_string()),
            kind: None,
            scope: None,
            complete: None,
            evidence_ref: None,
        };
    }

    // Formula not satisfied: on a truncated graph, refuse to claim FAIL when the
    // witness touches a frontier state or relies on an open prefix reaching the frontier.
    if !complete {
        let can_reach_frontier = super::diagnostics::frontier_reachable_set(graph);
        let touches_boundary = res.trace.as_ref().is_none_or(|tr| {
            let any_frontier = tr
                .prefix_states
                .iter()
                .chain(tr.cycle_states.iter())
                .any(|&s| !graph.processed[s] || graph.had_boundary[s]);
            let open_prefix = tr.cycle_states.is_empty()
                && tr
                    .prefix_states
                    .iter()
                    .any(|&s| can_reach_frontier.contains(&s));
            any_frontier || open_prefix || (logic == "CTL" && tr.prefix_states.iter().any(|s| can_reach_frontier.contains(s)))
        });
        if touches_boundary {
            return PropertyResult {
                id: id.into(),
                outcome: Outcome::Unknown,
                detail: format!("{logic} check inconclusive because state-space exploration was incomplete"),
                vacuous: false,
                vacuous_antecedents: Vec::new(),
                explanation: Some(explanation.to_string()),
                kind: None,
                scope: None,
                complete: None,
                evidence_ref: None,
            };
        }
    }

    let (ce, final_idx, cycle_len) = if let Some(tr) = &res.trace {
        let mut steps = Vec::new();
        for &tag in &tr.prefix_edges {
            if let Some(lbl) = edge_labels.get(tag) {
                steps.push(lbl.clone());
            }
        }
        for &tag in &tr.cycle_edges {
            if let Some(lbl) = edge_labels.get(tag) {
                steps.push(lbl.clone());
            }
        }
        let idx = tr
            .cycle_states
            .last()
            .or_else(|| tr.prefix_states.last())
            .copied()
            .unwrap_or(0);
        (steps, idx, tr.cycle_states.len())
    } else {
        (Vec::new(), 0, 0)
    };

    let state = &graph.states[final_idx];
    let instances = system.instances(state);
    let blocked = system.blocked(state);
    let cir_statements = instances
        .iter()
        .map(|i| cir_ref(program, i.function, i.sid))
        .collect();
    let ce_names: Vec<String> = ce.iter().map(|l| render_step_label(program, l)).collect();
    let causal_trace = super::diagnostics::fold_causal_trace(program, &ce);
    let doom_state = system.doom_snapshot(state);
    let triage = super::diagnostics::classify_triage(id, None, &doom_state, false, false);
    let mut hints = doom_hints(&doom_state);
    if cycle_len > 0 {
        hints.push(format!(
            "{logic} counterexample contains a repeating cycle of {cycle_len} state(s); check fairness/progress conditions"
        ));
    }
    let mut proven_facts = vec![
        format!("explored {} reachable states", graph.states.len()),
        format!("{logic} counterexample has {} transition(s)", ce.len()),
    ];
    if cycle_len > 0 {
        proven_facts.push(format!("counterexample lasso cycle length: {cycle_len}"));
    }
    diagnostics.push(DiagnosticRecord {
        property: id.into(),
        outcome: Outcome::Fail,
        message: format!("{logic} property '{id}' violated: {explanation}"),
        complete,
        counterexample: ce,
        final_instances: instances,
        blocked,
        cir_statements,
        proven_facts,
        repair_hints: hints,
        counterexample_names: ce_names,
        doom_state,
        causal_trace,
        triage_category: Some(triage),
    });

    PropertyResult {
        id: id.into(),
        outcome: Outcome::Fail,
        detail: format!("{logic} property violated"),
        vacuous: false,
        vacuous_antecedents: Vec::new(),
        explanation: Some(explanation.to_string()),
        kind: None,
        scope: None,
        complete: None,
        evidence_ref: None,
    }
}

