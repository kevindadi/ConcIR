//! Unified finite-state BFS explorer shared across model checking and refinement.

use std::collections::{HashMap, VecDeque};

use concir_sem::outcome::{
    AnalysisBounds, BackendError, BoundaryEvent, BoundaryKind, Invalid, StepLabel, Unsupported,
};
use concir_sem::system::{Step, TransitionSystem};

use crate::por::{select_por_steps, PorVisibility};

/// Explored state-transition graph indexed by normalized canonical state key.
#[derive(Debug, Clone)]
pub struct StateGraph<S> {
    pub states: Vec<S>,
    pub index: HashMap<String, usize>,
    pub edges: Vec<Vec<(usize, StepLabel)>>,
    pub pred: Vec<Option<(usize, StepLabel)>>,
    pub had_boundary: Vec<bool>,
    pub depth: Vec<usize>,
    pub processed: Vec<bool>,
}

impl<S> StateGraph<S> {
    /// Return indices of explored states whose outgoing transition set is incomplete
    /// (unprocessed states left on BFS queue or states hitting a boundary event).
    pub fn frontier_states(&self) -> Vec<usize> {
        (0..self.states.len())
            .filter(|&i| !self.processed[i] || self.had_boundary[i])
            .collect()
    }
}

/// Options controlling bounded graph exploration.
#[derive(Debug, Clone, Default)]
pub struct ExploreOptions {
    /// Stop immediately when `boundary_events.len() > bounds.max_boundary_events`
    /// (matches lightweight `explore()` behavior).
    pub stop_on_boundary_limit: bool,
    /// Enable Ample-Set Partial-Order Reduction on strictly thread-local invisible steps.
    pub enable_por: bool,
    /// Visibility summary for contract predicates & milestones when POR is enabled.
    pub por_visibility: PorVisibility,
}

/// Full result of exploring a [`TransitionSystem`] under `bounds`.
#[derive(Debug, Clone)]
pub struct ExploreOutcome<S> {
    pub graph: StateGraph<S>,
    pub transitions_explored: usize,
    pub por_pruned_transitions: usize,
    pub frontier_states: Vec<usize>,
    pub boundary_events: Vec<BoundaryEvent>,
    pub unsupported: Vec<Unsupported>,
    pub invalid: Vec<Invalid>,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
    pub init_error: Option<BackendError>,
}

/// Deterministically explore a [`TransitionSystem`] using canonical `state_key`
/// deduplication up to `bounds`.
pub fn explore_system<S: TransitionSystem>(
    system: &S,
    bounds: &AnalysisBounds,
    opts: &ExploreOptions,
) -> ExploreOutcome<S::State> {
    let mut graph = StateGraph {
        states: Vec::new(),
        index: HashMap::new(),
        edges: Vec::new(),
        pred: Vec::new(),
        had_boundary: Vec::new(),
        depth: Vec::new(),
        processed: Vec::new(),
    };
    let mut unsupported = Vec::new();
    let mut invalid = Vec::new();
    let mut boundary_events = Vec::new();
    let mut truncated = false;
    let mut transitions_explored = 0usize;
    let mut por_pruned_transitions = 0usize;

    let init = match system.initial() {
        Ok(s) => s,
        Err(err) => {
            match &err {
                BackendError::Unsupported(u) => unsupported.push(u.clone()),
                BackendError::Invalid(i) => invalid.push(i.clone()),
            }
            return ExploreOutcome {
                graph,
                transitions_explored,
                por_pruned_transitions,
                frontier_states: Vec::new(),
                boundary_events,
                unsupported,
                invalid,
                truncated,
                truncation_reason: None,
                init_error: Some(err),
            };
        }
    };

    let mut queue = VecDeque::new();
    graph.index.insert(system.state_key(&init), 0);
    graph.states.push(init);
    graph.edges.push(Vec::new());
    graph.pred.push(None);
    graph.had_boundary.push(false);
    graph.depth.push(0);
    graph.processed.push(false);
    queue.push_back(0usize);

    while let Some(idx) = queue.pop_front() {
        if graph.states.len() >= bounds.max_states {
            truncated = true;
            boundary_events.push(BoundaryEvent::new(
                BoundaryKind::StateLimit,
                format!("state limit {} reached", bounds.max_states),
            ));
            break;
        }
        let depth = graph.depth[idx];
        if depth >= bounds.max_depth {
            graph.processed[idx] = true;
            truncated = true;
            graph.had_boundary[idx] = true;
            boundary_events.push(BoundaryEvent::new(
                BoundaryKind::DepthLimit,
                format!("depth limit {} reached", bounds.max_depth),
            ));
            if opts.stop_on_boundary_limit && boundary_events.len() > bounds.max_boundary_events {
                break;
            }
            continue;
        }

        let state = graph.states[idx].clone();
        match system.successors(&state) {
            Ok(enabled) => {
                graph.processed[idx] = true;
                if !enabled.boundary.is_empty() {
                    graph.had_boundary[idx] = true;
                    for b in &enabled.boundary {
                        boundary_events.push(b.clone());
                    }
                }
                let selected_indices: Vec<usize> = if opts.enable_por {
                    let sel = select_por_steps(system, &enabled.steps, &opts.por_visibility, &graph.index);
                    por_pruned_transitions += enabled.steps.len().saturating_sub(sel.len());
                    sel
                } else {
                    (0..enabled.steps.len()).collect()
                };
                for step_idx in selected_indices {
                    let Step { label, state: succ } = enabled.steps[step_idx].clone();
                    transitions_explored += 1;
                    let key = system.state_key(&succ);
                    if let Some(&target) = graph.index.get(&key) {
                        graph.edges[idx].push((target, label));
                    } else if graph.states.len() >= bounds.max_states {
                        truncated = true;
                        graph.had_boundary[idx] = true;
                        boundary_events.push(BoundaryEvent::new(
                            BoundaryKind::StateLimit,
                            format!("state limit {} reached", bounds.max_states),
                        ));
                    } else {
                        let target = graph.states.len();
                        graph.index.insert(key, target);
                        graph.states.push(succ);
                        graph.edges[idx].push((target, label.clone()));
                        graph.edges.push(Vec::new());
                        graph.pred.push(Some((idx, label)));
                        graph.had_boundary.push(false);
                        graph.depth.push(depth + 1);
                        graph.processed.push(false);
                        queue.push_back(target);
                    }
                }
                if opts.stop_on_boundary_limit
                    && boundary_events.len() > bounds.max_boundary_events
                {
                    truncated = true;
                    break;
                }
            }
            Err(BackendError::Unsupported(u)) => {
                unsupported.push(u);
                break;
            }
            Err(BackendError::Invalid(i)) => {
                invalid.push(i);
                break;
            }
        }
    }

    let frontier_states = graph.frontier_states();
    if !frontier_states.is_empty() && !truncated {
        // Any remaining unprocessed / boundary state implies incomplete exploration.
        truncated = true;
    }
    let truncation_reason = if truncated || !boundary_events.is_empty() {
        boundary_events
            .first()
            .map(|b| b.detail.clone())
            .or_else(|| Some("unexpanded frontier states remain".to_string()))
    } else {
        None
    };

    ExploreOutcome {
        graph,
        transitions_explored,
        por_pruned_transitions,
        frontier_states,
        boundary_events,
        unsupported,
        invalid,
        truncated,
        truncation_reason,
        init_error: None,
    }
}
