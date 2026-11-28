//! Stage 0–2 Dual-Net Extension / Stuttering Refinement Checker
//! (`concir-backend verify-design`, schema `concir-design-refinement/1`).
//!
//! Verifies $N_{\text{req}} \sqsubseteq_{\text{ext}} N_{\text{code}}$:
//! 1. **Extension Projection Stuttering Simulation (`weak_simulation`):**
//!    Projects $N_{\text{code}}$ onto requirement milestone actions
//!    $\Sigma_{\text{req}}$ (all synchronization ops, internal branches, and
//!    untagged `seq_hole`s project to silent $\tau$) and checks
//!    $\pi_{\Sigma_{\text{req}}}(N_{\text{code}}) \preceq_{\text{stutter}} N_{\text{req}}$
//!    via [`unipn::analysis::refinement::check_stuttering_refinement`].
//! 2. **No New Deadlocks & Lock-Divergence Freedom:**
//!    No reachable deadlock in $N_{\text{code}}$ and no lock-holding $\tau$-cycle
//!    unless present in $N_{\text{req}}$.
//! 3. **Milestone Capability Preservation (`milestone_preservation`):**
//!    Every milestone declared in $N_{\text{req}}$ must remain reachable on at
//!    least one execution of $N_{\text{code}}$ (preventing trivial pruning).
//! 4. **Logic-Driven Health & Contract Obligations (`health_obligations`,
//!    `contract_satisfied`):**
//!    Verifies `BugKind::default_suite()` + any contract properties/preserved goals.

use std::collections::{BTreeSet, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use unipn::analysis::obligations::BugKind;
use unipn::analysis::refinement::check_stuttering_refinement;

use concir_ir::ast::Program;
use crate::contract::{ContractSpec, PropertySpec};
use crate::model_check::{verify_program, EngineKind};
use crate::req_check::{explore_req, hln_to_value, ReqProgram};
use concir_sem::ids::ThreadId;
use concir_sem::outcome::{AnalysisBounds, Outcome, Phase};
use concir_sem::program::{self, ResKind, SemOp, SemProgram};
use concir_sem::system::TransitionSystem;
use concir_sem::value::Value;
use concir_engine::hln::{hln_to_val, HlnState};
use concir_ir::{fqn, validate};

pub const DESIGN_REFINEMENT_SCHEMA: &str = "concir-design-refinement/1";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DesignRefinementChecks {
    pub req_valid: bool,
    pub design_valid: bool,
    pub weak_simulation: bool,
    pub state_gluing: bool,
    pub deadlock_free: bool,
    pub lock_divergence_free: bool,
    pub milestone_preservation: bool,
    pub health_obligations: bool,
    pub contract_satisfied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignViolation {
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_milestones: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_milestone: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub impl_trace: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesignRefinementReport {
    pub schema: String,
    pub outcome: String,
    pub relation: String,
    pub complete: bool,
    pub checks: DesignRefinementChecks,
    pub req_states: usize,
    pub design_states: usize,
    pub declared_milestones: Vec<String>,
    pub realized_milestones: Vec<String>,
    pub missing_milestones: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<DesignViolation>,
}

fn empty_report(
    outcome: &str,
    declared_milestones: Vec<String>,
    violations: Vec<DesignViolation>,
) -> DesignRefinementReport {
    DesignRefinementReport {
        schema: DESIGN_REFINEMENT_SCHEMA.to_string(),
        outcome: outcome.to_string(),
        relation: "extension_stuttering_refinement".to_string(),
        complete: outcome != "unknown",
        checks: DesignRefinementChecks::default(),
        req_states: 0,
        design_states: 0,
        declared_milestones,
        realized_milestones: Vec::new(),
        missing_milestones: Vec::new(),
        violations,
    }
}

fn step_milestone_action(
    sem: &SemProgram,
    origin_fn: concir_sem::ids::FunctionId,
    origin_sid: Option<usize>,
    phase: Phase,
    actor: Option<ThreadId>,
    post_state: &HlnState,
) -> Option<String> {
    let pc = origin_sid?;
    let stmt = sem.function(origin_fn).body.get(pc)?;
    let milestone = stmt.milestone.as_ref()?;
    match &stmt.op {
        SemOp::CondvarWait { .. } => {
            if phase == Phase::Reacquire {
                Some(milestone.clone())
            } else {
                None
            }
        }
        _ => {
            if phase == Phase::Register {
                return None;
            }
            if let Some(tid) = actor
                && let Some((_, tok)) = post_state.find_thread(tid.0 as u32)
                && tok.wait_tag.is_some()
            {
                return None;
            }
            Some(milestone.clone())
        }
    }
}

/// Verify that a concurrent SCIR/CIR design `design` is a valid extension/stuttering
/// refinement of requirement net `req` ($N_{\text{req}} \sqsubseteq_{\text{ext}} N_{\text{code}}$).
pub fn verify_design_refinement(
    req: &ReqProgram,
    design: &Program,
    contract: Option<&ContractSpec>,
    bounds: AnalysisBounds,
) -> DesignRefinementReport {
    let declared_milestones: Vec<String> = req.milestones.iter().map(|m| m.name.clone()).collect();

    // 1. Explore abstract requirement net N_req.
    let req_graph = match explore_req(req, bounds.max_states.max(1)) {
        Ok(g) => g,
        Err(diags) => {
            let violations = diags
                .into_iter()
                .map(|d| DesignViolation {
                    kind: "invalid_req_ir".into(),
                    message: format!("{}: {}", d.code, d.message),
                    witness_milestones: Vec::new(),
                    failed_milestone: None,
                    impl_trace: Vec::new(),
                })
                .collect();
            return empty_report("invalid", declared_milestones, violations);
        }
    };

    // 2. Lower & validate SCIR/CIR design N_code.
    let mut lowered_prog = design.clone();
    if lowered_prog.has_structured_bodies() {
        if let Err(e) = lowered_prog.ensure_lowered() {
            return empty_report(
                "invalid",
                declared_milestones,
                vec![DesignViolation {
                    kind: "invalid_design".into(),
                    message: format!("SCIR lowering error: {e}"),
                    witness_milestones: Vec::new(),
                    failed_milestone: None,
                    impl_trace: Vec::new(),
                }],
            );
        }
    }
    let static_report = validate::validate(&lowered_prog);
    if !static_report.valid {
        let violations = static_report
            .diagnostics
            .into_iter()
            .filter(|d| d.severity == concir_ir::diagnostic::Severity::Error)
            .map(|d| DesignViolation {
                kind: "invalid_design".into(),
                message: format!("{}: {}", d.code, d.message),
                witness_milestones: Vec::new(),
                failed_milestone: None,
                impl_trace: Vec::new(),
            })
            .collect();
        return empty_report("invalid", declared_milestones, violations);
    }
    let sem = match program::lower(&lowered_prog) {
        Ok(s) => s,
        Err(e) => {
            return empty_report(
                "invalid",
                declared_milestones,
                vec![DesignViolation {
                    kind: "invalid_design".into(),
                    message: e.to_string(),
                    witness_milestones: Vec::new(),
                    failed_milestone: None,
                    impl_trace: Vec::new(),
                }],
            );
        }
    };
    if !sem.unsupported().is_empty() {
        let violations = sem
            .unsupported()
            .iter()
            .map(|u| DesignViolation {
                kind: "unsupported_design".into(),
                message: format!("{}: {}", u.construct, u.detail),
                witness_milestones: Vec::new(),
                failed_milestone: None,
                impl_trace: Vec::new(),
            })
            .collect();
        return empty_report("unsupported", declared_milestones, violations);
    }

    // 3. Explore N_code via UniPN HLN engine and project transitions onto Σ_req milestones.
    let mut effective_contract = contract.cloned().unwrap_or_else(|| ContractSpec {
        name: req.name.clone(),
        properties: Vec::new(),
        preserved: Vec::new(),
        assumptions: Default::default(),
        bounds: Default::default(),
        allowed_scope: Default::default(),
    });
    effective_contract.bounds.max_threads = bounds.max_threads;
    effective_contract.bounds.max_frames_per_thread = bounds.max_frames_per_thread;
    effective_contract.bounds.max_states = bounds.max_states;
    effective_contract.bounds.max_depth = bounds.max_depth;
    effective_contract.bounds.max_boundary_events = bounds.max_boundary_events;

    let has_health = effective_contract
        .properties
        .iter()
        .any(|p| matches!(p, PropertySpec::Health { .. }));
    if !has_health {
        effective_contract.properties.push(PropertySpec::Health {
            id: "__design_health".into(),
            checks: BugKind::default_suite(),
            req: Vec::new(),
        });
    }

    let monitor = match effective_contract.resolve(&sem) {
        Ok(resolved) => concir_sem::monitor::MonitorConfig::from_predicates(resolved.predicates()),
        Err(_) => concir_sem::monitor::MonitorConfig::unbounded(),
    };
    let engine = concir_engine::hln::UnipnEngine::with_monitor(&sem, bounds.clone(), monitor);

    let bfs = concir_engine::graph::explore_system(
        &engine,
        &bounds,
        &concir_engine::graph::ExploreOptions {
            stop_on_boundary_limit: false,
            enable_por: false,
            por_visibility: Default::default(),
        },
    );
    if let Some(err) = bfs.init_error {
        let msg = match err {
            concir_sem::outcome::BackendError::Unsupported(u) => format!("{}: {}", u.construct, u.detail),
            concir_sem::outcome::BackendError::Invalid(i) => format!("{}: {}", i.code, i.message),
        };
        return empty_report(
            "invalid",
            declared_milestones,
            vec![DesignViolation {
                kind: "invalid_design".into(),
                message: msg,
                witness_milestones: Vec::new(),
                failed_milestone: None,
                impl_trace: Vec::new(),
            }],
        );
    }

    let states = bfs.graph.states;
    let expanded = bfs.graph.processed;
    let out_counts: Vec<usize> = bfs.graph.edges.iter().map(|e| e.len()).collect();
    let design_truncated = bfs.truncated;
    let mut impl_edges: Vec<(usize, usize, Option<String>, usize)> = Vec::new();
    let mut edge_names: Vec<String> = Vec::new();
    let mut realized_set: BTreeSet<String> = BTreeSet::new();

    for (idx, succs) in bfs.graph.edges.iter().enumerate() {
        for (target, step_label) in succs {
            let post_state = &states[*target];
            let ms = step_milestone_action(
                &sem,
                step_label.origin.function,
                step_label.origin.sid,
                step_label.origin.phase,
                step_label.thread,
                post_state,
            );
            if let Some(m) = &ms {
                realized_set.insert(m.clone());
            }
            let f = sem.function(step_label.origin.function);
            let mod_name = sem.module_name(f.module);
            let sid_str = step_label
                .origin
                .sid
                .and_then(|i| f.body.get(i).map(|st| st.sid.clone()))
                .unwrap_or_default();
            let edge_idx = edge_names.len();
            edge_names.push(format!("{mod_name}::{}::{sid_str}", f.name));
            impl_edges.push((idx, *target, ms, edge_idx));
        }
    }
    let impl_deadlock: Vec<bool> = (0..states.len())
        .map(|i| expanded[i] && out_counts[i] == 0 && !engine.is_finished(&states[i]))
        .collect();
    let impl_holds_lock: Vec<bool> = states
        .iter()
        .map(|s| s.all_tokens().any(|(_, tok)| !tok.held_locks.is_empty()))
        .collect();

    let spec_edges: Vec<(usize, usize, Option<String>)> = req_graph
        .edges
        .iter()
        .map(|(u, v, ms, _)| (*u, *v, ms.clone()))
        .collect();
    let spec_deadlock_set: std::collections::HashSet<usize> =
        req_graph.deadlock_states.iter().copied().collect();

    let stut = check_stuttering_refinement(
        states.len(),
        0,
        &impl_edges,
        req_graph.states.len(),
        0,
        &spec_edges,
        |s| impl_deadlock.get(s).copied().unwrap_or(false),
        |s| spec_deadlock_set.contains(&s),
        |s| impl_holds_lock.get(s).copied().unwrap_or(false),
        false,
    );

    let mut violations = Vec::new();
    if !stut.simulated {
        let (witness_milestones, failed_milestone, impl_trace) = match &stut.simulation_witness {
            Some(w) => (
                w.observable_trace.clone(),
                w.failed_action.clone(),
                w.impl_edge_tags
                    .iter()
                    .filter_map(|&t| edge_names.get(t).cloned())
                    .collect(),
            ),
            None => (Vec::new(), None, Vec::new()),
        };
        let msg = match &failed_milestone {
            Some(m) => format!(
                "design N_code can execute milestone '{m}' at a point not permitted by N_req"
            ),
            None => "design N_code fails stuttering simulation against requirement net N_req".into(),
        };
        violations.push(DesignViolation {
            kind: "unexpected_milestone_order".into(),
            message: msg,
            witness_milestones,
            failed_milestone,
            impl_trace,
        });
    }
    if !stut.deadlocked_impl_states.is_empty() {
        violations.push(DesignViolation {
            kind: "deadlock_introduced".into(),
            message: format!(
                "design N_code introduces {} reachable deadlock state(s): {:?}",
                stut.deadlocked_impl_states.len(),
                stut.deadlocked_impl_states
            ),
            witness_milestones: Vec::new(),
            failed_milestone: None,
            impl_trace: Vec::new(),
        });
    }
    if !stut.lock_divergences.is_empty() {
        let div_trace = stut.lock_divergences[0]
            .cycle_edge_tags
            .iter()
            .filter_map(|&t| edge_names.get(t).cloned())
            .collect();
        violations.push(DesignViolation {
            kind: "lock_divergence".into(),
            message: "design N_code exhibits a silent (tau) loop while holding a lock".into(),
            witness_milestones: Vec::new(),
            failed_milestone: None,
            impl_trace: div_trace,
        });
    }

    let mut missing_milestones: Vec<String> = declared_milestones
        .iter()
        .filter(|m| !realized_set.contains(*m))
        .cloned()
        .collect();
    missing_milestones.sort();

    // 3b. Enforce state-gluing invariants across reachable matched milestone pairs.
    let mut state_gluing = true;
    if !req.gluing.is_empty() && stut.simulated {
        if let Some(viol) = check_gluing_rules(
            req,
            &req_graph,
            &sem,
            &states,
            &impl_edges,
            &edge_names,
        ) {
            state_gluing = false;
            violations.push(viol);
        }
    }

    let complete_exploration = !req_graph.truncated && !design_truncated;
    let milestone_preservation = if complete_exploration {
        missing_milestones.is_empty()
    } else {
        // Under truncated exploration, report false only if complete, or flag unknown below.
        missing_milestones.is_empty()
    };
    if !missing_milestones.is_empty() && complete_exploration {
        for m in &missing_milestones {
            violations.push(DesignViolation {
                kind: "missing_milestone_capability".into(),
                message: format!(
                    "declared N_req milestone '{m}' is never reachable in design N_code"
                ),
                witness_milestones: Vec::new(),
                failed_milestone: Some(m.clone()),
                impl_trace: Vec::new(),
            });
        }
    }

    // 4. Verify concurrency health obligations + contract properties/preserved on N_code.
    let ver_report = verify_program(&lowered_prog, &effective_contract, EngineKind::Petri);
    let mut health_ok = true;
    let mut contract_ok = true;
    for prop in &ver_report.properties {
        let is_health_prop = prop.id == "__design_health"
            || effective_contract
                .properties
                .iter()
                .any(|p| matches!(p, PropertySpec::Health { id, .. } if id == &prop.id));
        if prop.outcome != Outcome::Pass {
            if is_health_prop {
                health_ok = false;
            } else {
                contract_ok = false;
            }
            if prop.outcome == Outcome::Fail {
                violations.push(DesignViolation {
                    kind: if is_health_prop {
                        "health_obligation_failed".into()
                    } else {
                        "contract_property_failed".into()
                    },
                    message: format!("property '{}': {}", prop.id, prop.detail),
                    witness_milestones: Vec::new(),
                    failed_milestone: None,
                    impl_trace: Vec::new(),
                });
            }
        }
    }
    if ver_report.outcome == Outcome::Fail
        && violations
            .iter()
            .all(|v| v.kind != "health_obligation_failed" && v.kind != "contract_property_failed")
    {
        contract_ok = false;
        for d in &ver_report.diagnostics {
            violations.push(DesignViolation {
                kind: "contract_property_failed".into(),
                message: format!("{}: {}", d.property, d.message),
                witness_milestones: Vec::new(),
                failed_milestone: None,
                impl_trace: d.counterexample_names.clone(),
            });
        }
    }

    let full_complete = complete_exploration && ver_report.complete;
    let any_fail = !stut.simulated
        || !state_gluing
        || !stut.deadlocked_impl_states.is_empty()
        || !stut.lock_divergences.is_empty()
        || (complete_exploration && !missing_milestones.is_empty())
        || ver_report.outcome == Outcome::Fail
        || !violations.is_empty();

    let outcome = if ver_report.outcome == Outcome::Invalid {
        "invalid"
    } else if ver_report.outcome == Outcome::Unsupported {
        "unsupported"
    } else if any_fail {
        "fail"
    } else if !full_complete || ver_report.outcome == Outcome::Unknown {
        "unknown"
    } else {
        "pass"
    };

    DesignRefinementReport {
        schema: DESIGN_REFINEMENT_SCHEMA.to_string(),
        outcome: outcome.to_string(),
        relation: "extension_stuttering_refinement".to_string(),
        complete: full_complete,
        checks: DesignRefinementChecks {
            req_valid: true,
            design_valid: true,
            weak_simulation: stut.simulated,
            state_gluing,
            deadlock_free: stut.deadlocked_impl_states.is_empty(),
            lock_divergence_free: stut.lock_divergences.is_empty(),
            milestone_preservation,
            health_obligations: health_ok && ver_report.outcome != Outcome::Unknown,
            contract_satisfied: contract_ok && ver_report.outcome != Outcome::Unknown,
        },
        req_states: req_graph.states.len(),
        design_states: states.len(),
        declared_milestones,
        realized_milestones: realized_set.into_iter().collect(),
        missing_milestones,
        violations,
    }
}

fn find_sem_resource(sem: &SemProgram, name: &str) -> Option<concir_sem::ids::ResourceId> {
    let trimmed = name.trim();
    if let Some((m, r)) = fqn::split_fqn(trimmed) {
        for res in sem.resources() {
            if sem.module_name(res.module) == m && res.name == r {
                return Some(res.id);
            }
        }
    }
    sem.resources()
        .iter()
        .find(|r| r.name == trimmed)
        .map(|r| r.id)
}

fn eval_gluing_atom(sem: &SemProgram, state: &HlnState, atom: &str) -> Result<Value, String> {
    let t = atom.trim();
    if t.starts_with('(') && t.ends_with(')') && t.len() >= 2 {
        return eval_gluing_expr(sem, state, &t[1..t.len() - 1]);
    }
    if t == "true" {
        return Ok(Value::Bool(true));
    }
    if t == "false" {
        return Ok(Value::Bool(false));
    }
    if let Ok(i) = t.parse::<i64>() {
        return Ok(Value::Int(i));
    }
    if let Some(inner) = t.strip_prefix("channel_len(").and_then(|s| s.strip_suffix(')')) {
        let rid = find_sem_resource(sem, inner)
            .ok_or_else(|| format!("unknown channel '{inner}' in gluing code_expr"))?;
        let len = state
            .channels
            .get(&(rid.0 as usize))
            .map(|q| q.len() as i64)
            .unwrap_or(0);
        return Ok(Value::Int(len));
    }
    let rid = find_sem_resource(sem, t)
        .ok_or_else(|| format!("unknown resource '{t}' in gluing code_expr"))?;
    let res = sem.resource(rid);
    match res.kind {
        ResKind::Var | ResKind::Atomic => state
            .vars
            .get(&(rid.0 as usize))
            .map(hln_to_val)
            .ok_or_else(|| format!("missing runtime value for resource '{t}'")),
        ResKind::Semaphore => Ok(Value::Int(
            state.semaphores.get(&(rid.0 as usize)).copied().unwrap_or(0),
        )),
        ResKind::Channel => Ok(Value::Int(
            state
                .channels
                .get(&(rid.0 as usize))
                .map(|q| q.len() as i64)
                .unwrap_or(0),
        )),
        _ => Err(format!("resource '{t}' cannot be evaluated in gluing code_expr")),
    }
}

fn eval_gluing_expr(sem: &SemProgram, state: &HlnState, expr: &str) -> Result<Value, String> {
    let s = expr.trim();
    // Split on top-level '+' or '-' from right to left.
    let mut depth = 0i32;
    for (idx, ch) in s.char_indices().rev() {
        match ch {
            ')' => depth += 1,
            '(' => depth -= 1,
            '+' | '-' if depth == 0 && idx > 0 => {
                let lhs = eval_gluing_expr(sem, state, &s[..idx])?;
                let rhs = eval_gluing_atom(sem, state, &s[idx + 1..])?;
                return match (lhs, rhs) {
                    (Value::Int(a), Value::Int(b)) => {
                        Ok(Value::Int(if ch == '+' { a + b } else { a - b }))
                    }
                    _ => Err(format!("arithmetic gluing operator '{ch}' requires integers")),
                };
            }
            _ => {}
        }
    }
    eval_gluing_atom(sem, state, s)
}

fn check_gluing_rules(
    req: &ReqProgram,
    req_graph: &crate::req_check::ReqGraph,
    sem: &SemProgram,
    code_states: &[HlnState],
    impl_edges: &[(usize, usize, Option<String>, usize)],
    edge_names: &[String],
) -> Option<DesignViolation> {
    let mut impl_adj: Vec<Vec<(usize, Option<String>, usize)>> = vec![Vec::new(); code_states.len()];
    for &(u, v, ref ms, tag) in impl_edges {
        impl_adj[u].push((v, ms.clone(), tag));
    }
    let mut req_adj: Vec<Vec<(usize, Option<String>)>> = vec![Vec::new(); req_graph.states.len()];
    for (u, v, ms, _) in &req_graph.edges {
        req_adj[*u].push((*v, ms.clone()));
    }

    let check_pair = |req_idx: usize,
                      code_idx: usize,
                      milestone: Option<String>,
                      trace_tags: &[usize]|
     -> Option<DesignViolation> {
        let r_state = &req_graph.states[req_idx];
        let c_state = &code_states[code_idx];
        for rule in &req.gluing {
            let Some(&vid) = req_graph.lowered.var_ids.get(&rule.req_var) else {
                return Some(DesignViolation {
                    kind: "gluing_mismatch".into(),
                    message: format!("gluing rule references unknown req_var '{}'", rule.req_var),
                    witness_milestones: Vec::new(),
                    failed_milestone: milestone,
                    impl_trace: trace_tags
                        .iter()
                        .filter_map(|&t| edge_names.get(t).cloned())
                        .collect(),
                });
            };
            let req_val = r_state
                .vars
                .get(&vid)
                .map(hln_to_value)
                .unwrap_or(Value::Int(0));
            let code_val = match eval_gluing_expr(sem, c_state, &rule.code_expr) {
                Ok(v) => v,
                Err(e) => {
                    return Some(DesignViolation {
                        kind: "gluing_mismatch".into(),
                        message: format!(
                            "gluing rule '{} == {}' failed evaluation: {e}",
                            rule.req_var, rule.code_expr
                        ),
                        witness_milestones: Vec::new(),
                        failed_milestone: milestone,
                        impl_trace: trace_tags
                            .iter()
                            .filter_map(|&t| edge_names.get(t).cloned())
                            .collect(),
                    });
                }
            };
            if req_val != code_val {
                let when = milestone
                    .as_deref()
                    .map(|m| format!("after milestone '{m}'"))
                    .unwrap_or_else(|| "at initial state".to_string());
                return Some(DesignViolation {
                    kind: "gluing_mismatch".into(),
                    message: format!(
                        "state gluing invariant '{} == {}' violated {when}: N_req.{} = {}, N_code.({}) = {}",
                        rule.req_var,
                        rule.code_expr,
                        rule.req_var,
                        req_val.canonical(),
                        rule.code_expr,
                        code_val.canonical(),
                    ),
                    witness_milestones: milestone.iter().cloned().collect(),
                    failed_milestone: milestone,
                    impl_trace: trace_tags
                        .iter()
                        .filter_map(|&t| edge_names.get(t).cloned())
                        .collect(),
                });
            }
        }
        None
    };

    if let Some(v) = check_pair(0, 0, None, &[]) {
        return Some(v);
    }

    let mut visited: HashSet<(usize, usize)> = HashSet::from([(0usize, 0usize)]);
    let mut queue: VecDeque<(usize, usize, Vec<usize>)> = VecDeque::from([(0usize, 0usize, Vec::new())]);
    while let Some((c_idx, r_idx, path)) = queue.pop_front() {
        for (c_next, ms_opt, tag) in &impl_adj[c_idx] {
            match ms_opt {
                None => {
                    if visited.insert((*c_next, r_idx)) {
                        let mut next_path = path.clone();
                        next_path.push(*tag);
                        queue.push_back((*c_next, r_idx, next_path));
                    }
                }
                Some(m) => {
                    for (r_next, r_ms) in &req_adj[r_idx] {
                        if r_ms.as_deref() == Some(m.as_str()) {
                            let mut next_path = path.clone();
                            next_path.push(*tag);
                            if let Some(v) = check_pair(*r_next, *c_next, Some(m.clone()), &next_path)
                            {
                                return Some(v);
                            }
                            if visited.insert((*c_next, *r_next)) {
                                queue.push_back((*c_next, *r_next, next_path));
                            }
                        }
                    }
                }
            }
        }
    }
    None
}
