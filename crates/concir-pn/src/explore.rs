//! Bounded state-space explorer for [`PnModule`] (`unipn-ir/1`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use concir_core::expr::{eval_expr, Value, ValueEnv};
use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::SoundnessBoundary;
use serde::{Deserialize, Serialize};
use unipn::analysis::{BidirStateGraph, StateGraph};
use unipn::TransitionId;

use crate::model::{ArcDir, PlaceRole, PnModule, PnTransition, PnVarDecl, Profile};

/// Search bounds controlling state-space exploration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplorationBounds {
    pub max_states: usize,
    pub max_depth: usize,
}

impl Default for ExplorationBounds {
    fn default() -> Self {
        Self {
            max_states: 20_000,
            max_depth: 128,
        }
    }
}

/// Reachable marking + modeled variable store + emitted milestone set.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PnState {
    pub tokens: Vec<usize>,
    pub vars: BTreeMap<String, Value>,
    pub emitted: BTreeSet<String>,
}

/// One fired transition edge in [`ExploredGraph`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnEdge {
    pub from: usize,
    pub to: usize,
    pub transition: usize,
}

/// One step in a milestone witness animation trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WitnessStep {
    pub transition_id: usize,
    pub transition_name: String,
    pub label: ActionLabel,
    #[serde(default)]
    pub loc: Location,
}

/// Witness path demonstrating how a milestone is reached from the initial state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WitnessAnimation {
    pub milestone: String,
    pub steps: Vec<WitnessStep>,
}

/// Reachability graph produced by [`explore_pn`].
#[derive(Debug, Clone)]
pub struct ExploredGraph {
    pub states: Vec<PnState>,
    pub edges: Vec<PnEdge>,
    pub out_edges: Vec<Vec<usize>>,
    pub in_edges: Vec<Vec<usize>>,
    pub parent: Vec<Option<(usize, usize)>>,
    pub blocked_states: Vec<usize>,
    pub deadlock_states: Vec<usize>,
    pub terminal_states: Vec<usize>,
    pub truncated: bool,
    /// Sorted, deduplicated indices of unexpanded or partially expanded frontier states.
    pub truncated_states: Vec<usize>,
    pub boundary: SoundnessBoundary,
    pub reachable_milestones: BTreeSet<String>,
    pub witness_animations: Vec<WitnessAnimation>,
}

impl ExploredGraph {
    /// Kripke-style edge list `(from, to, edge_idx)` for `unipn::analysis::temporal`.
    pub fn kripke_edges(&self) -> Vec<(usize, usize, usize)> {
        self.edges
            .iter()
            .enumerate()
            .map(|(idx, e)| (e.from, e.to, idx))
            .collect()
    }

    /// Reconstruct the shortest BFS firing trace from initial state `#0` to `state_idx`.
    pub fn trace_to(&self, net: &PnModule, state_idx: usize) -> Vec<WitnessStep> {
        let mut steps = Vec::new();
        let mut cur = state_idx;
        while let Some((prev, tr_idx)) = self.parent.get(cur).copied().flatten() {
            if let Some(tr) = net.transitions.get(tr_idx) {
                steps.push(make_witness_step(tr));
            }
            cur = prev;
        }
        steps.reverse();
        steps
    }
}

impl StateGraph for ExploredGraph {
    type State = PnState;
    type Action = TransitionId;

    fn state_count(&self) -> usize {
        self.states.len()
    }

    fn edge_count(&self) -> usize {
        self.edges.len()
    }

    fn initial_state(&self) -> usize {
        0
    }

    fn state(&self, index: usize) -> Option<&Self::State> {
        self.states.get(index)
    }

    fn for_each_out_edge(&self, state: usize, mut f: impl FnMut(usize, Self::Action)) {
        if let Some(edge_indices) = self.out_edges.get(state) {
            for &eidx in edge_indices {
                if let Some(edge) = self.edges.get(eidx) {
                    f(edge.to, TransitionId(edge.transition));
                }
            }
        }
    }

    fn blocked_states(&self) -> &[usize] {
        &self.blocked_states
    }

    fn truncated_states(&self) -> &[usize] {
        &self.truncated_states
    }

    fn is_truncated(&self) -> bool {
        self.truncated
    }

    fn trace_to(&self, target: usize) -> Vec<Self::Action> {
        let mut trace = Vec::new();
        let mut cur = target;
        while let Some((prev, tr_idx)) = self.parent.get(cur).copied().flatten() {
            trace.push(TransitionId(tr_idx));
            cur = prev;
        }
        trace.reverse();
        trace
    }

    fn transition_edges(&self) -> Vec<(usize, usize, usize)> {
        self.edges
            .iter()
            .map(|e| (e.from, e.to, e.transition))
            .collect()
    }
}

impl BidirStateGraph for ExploredGraph {
    fn for_each_in_edge(&self, state: usize, mut f: impl FnMut(usize, Self::Action)) {
        if let Some(edge_indices) = self.in_edges.get(state) {
            for &eidx in edge_indices {
                if let Some(edge) = self.edges.get(eidx) {
                    f(edge.from, TransitionId(edge.transition));
                }
            }
        }
    }
}

pub(crate) fn state_has_active_control(net: &PnModule, state: &PnState) -> bool {
    net.places.iter().enumerate().any(|(pi, p)| {
        matches!(
            p.role,
            PlaceRole::Control | PlaceRole::Wait | PlaceRole::Reacquire
        ) && state.tokens.get(pi).copied().unwrap_or(0) > 0
    })
}

/// Evaluation environment exposing `PnState` vars (with `root.field` struct synthesis),
/// `held(lock)`, `len(ch)`, `done(task)`, and `emitted(ms)`.
pub struct PnValueEnv<'a> {
    pub net: &'a PnModule,
    pub state: &'a PnState,
}

impl ValueEnv for PnValueEnv<'_> {
    fn get_var(&self, name: &str) -> Option<Value> {
        if let Some(v) = self.state.vars.get(name) {
            return Some(v.clone());
        }
        let prefix = format!("{name}.");
        let mut fields = BTreeMap::new();
        for (k, v) in &self.state.vars {
            if let Some(field) = k.strip_prefix(&prefix)
                && !field.contains('.')
            {
                fields.insert(field.to_string(), v.clone());
            }
        }
        if !fields.is_empty() {
            Some(Value::Struct(fields))
        } else {
            None
        }
    }

    fn get_path(&self, path: &[String]) -> Option<Value> {
        let joined = path.join("::");
        self.get_var(&joined).or_else(|| {
            if path.len() == 2 {
                self.get_var(&format!("{}.{}", path[0], path[1]))
                    .or_else(|| self.get_var(&path[1]))
            } else {
                None
            }
        })
    }

    fn get_enum_variant(&self, name: &str) -> Option<String> {
        for v in &self.net.vars {
            if type_contains_variant(&v.ty, name) {
                return Some(name.to_string());
            }
        }
        None
    }

    fn is_done(&self, name: &str) -> Option<bool> {
        let has_end = self
            .net
            .places
            .iter()
            .any(|p| p.role == PlaceRole::ControlEnd && p.scope.as_deref() == Some(name));
        if !has_end {
            return None;
        }
        let end_marked = self.net.places.iter().enumerate().any(|(idx, p)| {
            p.role == PlaceRole::ControlEnd
                && p.scope.as_deref() == Some(name)
                && self.state.tokens.get(idx).copied().unwrap_or(0) > 0
        });
        let still_active = self.net.places.iter().enumerate().any(|(idx, p)| {
            matches!(
                p.role,
                PlaceRole::Control | PlaceRole::Wait | PlaceRole::Reacquire
            ) && p.scope.as_deref() == Some(name)
                && self.state.tokens.get(idx).copied().unwrap_or(0) > 0
        });
        Some(end_marked && !still_active)
    }

    fn is_held(&self, name: &str) -> Option<bool> {
        self.net
            .places
            .iter()
            .enumerate()
            .find(|(_, p)| matches!(p.role, PlaceRole::Mutex | PlaceRole::RwLock) && p.name == name)
            .map(|(idx, p)| self.state.tokens.get(idx).copied().unwrap_or(0) < p.init_tokens)
    }

    fn is_emitted(&self, name: &str) -> Option<bool> {
        Some(self.state.emitted.contains(name))
    }

    fn channel_len(&self, name: &str) -> Option<i128> {
        self.net
            .places
            .iter()
            .enumerate()
            .find(|(_, p)| p.role == PlaceRole::Channel && p.name == name)
            .map(|(idx, _)| self.state.tokens.get(idx).copied().unwrap_or(0) as i128)
    }
}

pub(crate) fn type_contains_variant(ty: &Type, name: &str) -> bool {
    match ty {
        Type::Enum { variants } => variants.iter().any(|x| x == name),
        Type::Struct { fields } => fields.values().any(|t| type_contains_variant(t, name)),
        Type::Array { elem, .. } => type_contains_variant(elem, name),
        _ => false,
    }
}

/// Build the initial [`PnState`] for a [`PnModule`].
pub fn initial_state(net: &PnModule) -> PnState {
    let tokens: Vec<usize> = net.places.iter().map(|p| p.init_tokens).collect();
    let mut state = PnState {
        tokens,
        vars: BTreeMap::new(),
        emitted: BTreeSet::new(),
    };
    for v in &net.vars {
        let env = PnValueEnv { net, state: &state };
        let val = eval_expr(&v.init, &env).unwrap_or_else(|_| default_value_for(&v.ty));
        state.vars.insert(v.name.clone(), val);
    }
    state
}

pub(crate) fn default_value_for(ty: &Type) -> Value {
    match ty {
        Type::Unit => Value::Unit,
        Type::Bool => Value::Bool(false),
        Type::Int => Value::Int(0),
        Type::BoundedInt { lo, .. } => Value::Int(i128::from(*lo)),
        Type::Enum { variants } => variants
            .first()
            .cloned()
            .map(Value::Enum)
            .unwrap_or(Value::Opaque),
        Type::Struct { fields } => Value::Struct(
            fields
                .iter()
                .map(|(k, t)| (k.clone(), default_value_for(t)))
                .collect(),
        ),
        Type::Array { elem, len } => Value::Array(vec![default_value_for(elem); *len]),
        Type::Opaque { .. } | Type::Named(_) => Value::Opaque,
    }
}

/// Perform bounded BFS state-space exploration over a [`PnModule`].
pub fn explore_pn(net: &PnModule, bounds: ExplorationBounds) -> ExploredGraph {
    let mut boundary = net.envelope.soundness_boundary.clone();
    if net.profiles.contains(&Profile::Time)
        || net.transitions.iter().any(|t| t.time_window.is_some())
    {
        boundary.push_reason(
            "unmodeled_time_window",
            "explore_pn ignores Profile::Time firing intervals; use analyze_timed_state_classes for dense-time verification",
            Location::Unknown,
        );
    }
    let init = initial_state(net);

    let place_idx: BTreeMap<usize, usize> = net
        .places
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id, i))
        .collect();
    let tr_idx: BTreeMap<usize, usize> = net
        .transitions
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id, i))
        .collect();

    let mut tr_arcs: Vec<Vec<(usize, ArcDir, usize)>> = vec![Vec::new(); net.transitions.len()];
    for arc in &net.arcs {
        match (tr_idx.get(&arc.transition), place_idx.get(&arc.place)) {
            (Some(&ti), Some(&pi)) => tr_arcs[ti].push((pi, arc.dir, arc.weight)),
            _ => boundary.push_reason(
                "dangling_arc",
                format!(
                    "arc references unknown place id {} or transition id {}",
                    arc.place, arc.transition
                ),
                Location::Unknown,
            ),
        }
    }
    let var_defs: BTreeMap<&str, &PnVarDecl> =
        net.vars.iter().map(|v| (v.name.as_str(), v)).collect();

    let mut state_index: BTreeMap<PnState, usize> = BTreeMap::new();
    let mut states: Vec<PnState> = Vec::new();
    let mut parent: Vec<Option<(usize, usize)>> = Vec::new();
    let mut depths: Vec<usize> = Vec::new();
    let mut edges: Vec<PnEdge> = Vec::new();
    let mut out_edges: Vec<Vec<usize>> = Vec::new();
    let mut in_edges: Vec<Vec<usize>> = Vec::new();
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut blocked_states = Vec::new();
    let mut deadlock_states = Vec::new();
    let mut terminal_states = Vec::new();
    let mut truncated_states = Vec::new();
    let mut reachable_milestones = BTreeSet::new();
    let mut witness_state_for_ms: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut truncated = false;

    state_index.insert(init.clone(), 0);
    states.push(init);
    parent.push(None);
    depths.push(0);
    out_edges.push(Vec::new());
    in_edges.push(Vec::new());
    queue.push_back(0);

    while let Some(sidx) = queue.pop_front() {
        let depth = depths[sidx];
        if depth >= bounds.max_depth {
            truncated = true;
            truncated_states.push(sidx);
            boundary.push_reason(
                "state_space_truncated",
                format!("reached max_depth={} at state {sidx}", bounds.max_depth),
                Location::Unknown,
            );
            continue;
        }
        let mut enabled_any = false;
        let cur_state = states[sidx].clone();

        for (ti, tr) in net.transitions.iter().enumerate() {
            let next = match try_fire(net, tr, &tr_arcs[ti], &var_defs, &cur_state) {
                FireResult::Fired(s) => s,
                FireResult::Disabled => continue,
                FireResult::EvalFault(msg) => {
                    boundary.push_reason("eval_error", msg, tr.loc.clone());
                    continue;
                }
                FireResult::DomainOverflow(msg) => {
                    boundary.push_reason("domain_overflow", msg, tr.loc.clone());
                    continue;
                }
            };
            enabled_any = true;
            let next_idx = if let Some(&existing) = state_index.get(&next) {
                existing
            } else {
                if states.len() >= bounds.max_states {
                    truncated = true;
                    truncated_states.push(sidx);
                    boundary.push_reason(
                        "state_space_truncated",
                        format!("reached max_states={}", bounds.max_states),
                        Location::Unknown,
                    );
                    continue;
                }
                let id = states.len();
                state_index.insert(next.clone(), id);
                states.push(next);
                parent.push(Some((sidx, ti)));
                depths.push(depth + 1);
                out_edges.push(Vec::new());
                in_edges.push(Vec::new());
                queue.push_back(id);
                id
            };
            if let ActionLabel::Milestone(ref ms) = tr.label {
                reachable_milestones.insert(ms.clone());
                witness_state_for_ms.entry(ms.clone()).or_insert((sidx, ti));
            }
            let eidx = edges.len();
            edges.push(PnEdge {
                from: sidx,
                to: next_idx,
                transition: ti,
            });
            out_edges[sidx].push(eidx);
            in_edges[next_idx].push(eidx);
        }

        if !enabled_any {
            blocked_states.push(sidx);
            if state_has_active_control(net, &cur_state) {
                deadlock_states.push(sidx);
            } else {
                terminal_states.push(sidx);
            }
        }
    }

    truncated_states.sort_unstable();
    truncated_states.dedup();

    let witness_animations = witness_state_for_ms
        .into_iter()
        .map(|(ms, (from_s, last_ti))| {
            let mut steps = vec![make_witness_step(&net.transitions[last_ti])];
            let mut cur = from_s;
            while let Some((prev, tr_i)) = parent[cur] {
                steps.push(make_witness_step(&net.transitions[tr_i]));
                cur = prev;
            }
            steps.reverse();
            WitnessAnimation {
                milestone: ms,
                steps,
            }
        })
        .collect();

    ExploredGraph {
        states,
        edges,
        out_edges,
        in_edges,
        parent,
        blocked_states,
        deadlock_states,
        terminal_states,
        truncated,
        truncated_states,
        boundary,
        reachable_milestones,
        witness_animations,
    }
}

pub(crate) fn make_witness_step(tr: &PnTransition) -> WitnessStep {
    WitnessStep {
        transition_id: tr.id,
        transition_name: tr.name.clone(),
        label: tr.label.clone(),
        loc: tr.loc.clone(),
    }
}

enum FireResult {
    Disabled,
    Fired(PnState),
    EvalFault(String),
    DomainOverflow(String),
}

fn try_fire(
    net: &PnModule,
    tr: &PnTransition,
    arcs: &[(usize, ArcDir, usize)],
    var_defs: &BTreeMap<&str, &PnVarDecl>,
    state: &PnState,
) -> FireResult {
    let mut in_demand: BTreeMap<usize, usize> = BTreeMap::new();
    let mut out_add: BTreeMap<usize, usize> = BTreeMap::new();
    let mut bcast_ins = Vec::new();
    let mut bcast_outs = Vec::new();

    for &(place, dir, weight) in arcs {
        let tok = state.tokens[place];
        match dir {
            ArcDir::In => {
                let entry = in_demand.entry(place).or_insert(0);
                match entry.checked_add(weight) {
                    Some(sum) => *entry = sum,
                    None => return FireResult::DomainOverflow(format!("input arc weight overflow on transition '{}'", tr.name)),
                }
            }
            ArcDir::Read => {
                if tok < weight {
                    return FireResult::Disabled;
                }
            }
            ArcDir::Inhibit => {
                if tok >= weight {
                    return FireResult::Disabled;
                }
            }
            ArcDir::Out => {
                let entry = out_add.entry(place).or_insert(0);
                match entry.checked_add(weight) {
                    Some(sum) => *entry = sum,
                    None => return FireResult::DomainOverflow(format!("output arc weight overflow on transition '{}'", tr.name)),
                }
            }
            ArcDir::BroadcastIn => bcast_ins.push(place),
            ArcDir::BroadcastOut => bcast_outs.push(place),
        }
    }

    for (&place, &demand) in &in_demand {
        if state.tokens[place] < demand {
            return FireResult::Disabled;
        }
    }

    if bcast_ins.len() != bcast_outs.len() {
        return FireResult::EvalFault(format!(
            "unpaired broadcast arcs on transition '{}' ({} in vs {} out)",
            tr.name,
            bcast_ins.len(),
            bcast_outs.len()
        ));
    }

    let env = PnValueEnv { net, state };
    if let Some(guard) = &tr.guard {
        match eval_expr(guard, &env) {
            Ok(Value::Bool(true)) => {}
            Ok(Value::Bool(false)) => return FireResult::Disabled,
            Ok(other) => {
                return FireResult::EvalFault(format!(
                    "guard on transition '{}' evaluated to non-Bool value {other:?}",
                    tr.name
                ));
            }
            Err(e) => {
                return FireResult::EvalFault(format!(
                    "guard evaluation failed on transition '{}': {e}",
                    tr.name
                ));
            }
        }
    }

    let mut next_vars = state.vars.clone();
    for upd in &tr.updates {
        let val = match eval_expr(&upd.expr, &env) {
            Ok(v) => v,
            Err(e) => {
                return FireResult::EvalFault(format!(
                    "update '{}' evaluation failed on transition '{}': {e}",
                    upd.target, tr.name
                ));
            }
        };
        if let Some(vdef) = var_defs.get(upd.target.as_str())
            && !value_within_type(&val, &vdef.ty)
        {
            return FireResult::DomainOverflow(format!(
                "update '{}' on transition '{}' produced out-of-domain value {val:?} for type {}",
                upd.target, tr.name, vdef.ty
            ));
        }
        next_vars.insert(upd.target.clone(), val);
    }

    // Phase 1: consume all input arcs, then capture and clear broadcast sources.
    let mut next_tokens = state.tokens.clone();
    for (&place, &demand) in &in_demand {
        next_tokens[place] -= demand;
    }
    let mut bcast_captured = Vec::with_capacity(bcast_ins.len());
    for (wp, rp) in bcast_ins.into_iter().zip(bcast_outs) {
        let moved = next_tokens[wp];
        next_tokens[wp] = 0;
        bcast_captured.push((rp, moved));
    }

    // Phase 2: apply all output arcs and broadcast deliveries with checked capacity bounds.
    for (&place, &add) in &out_add {
        let Some(sum) = next_tokens[place].checked_add(add) else {
            return FireResult::DomainOverflow(format!(
                "token overflow on place '{}' in transition '{}'",
                net.places[place].name, tr.name
            ));
        };
        if let Some(cap) = net.places[place].capacity
            && sum > cap
        {
            return FireResult::Disabled;
        }
        next_tokens[place] = sum;
    }
    for (rp, moved) in bcast_captured {
        if moved == 0 {
            continue;
        }
        let Some(sum) = next_tokens[rp].checked_add(moved) else {
            return FireResult::DomainOverflow(format!(
                "broadcast token overflow on place '{}' in transition '{}'",
                net.places[rp].name, tr.name
            ));
        };
        if let Some(cap) = net.places[rp].capacity
            && sum > cap
        {
            return FireResult::Disabled;
        }
        next_tokens[rp] = sum;
    }

    let mut next_emitted = state.emitted.clone();
    if let ActionLabel::Milestone(ref ms) = tr.label {
        next_emitted.insert(ms.clone());
    }

    FireResult::Fired(PnState {
        tokens: next_tokens,
        vars: next_vars,
        emitted: next_emitted,
    })
}

pub(crate) fn value_within_type(val: &Value, ty: &Type) -> bool {
    match (val, ty) {
        (Value::Bool(_), Type::Bool) => true,
        (Value::Int(_), Type::Int) => true,
        (Value::Int(n), Type::BoundedInt { lo, hi }) => {
            *n >= i128::from(*lo) && *n <= i128::from(*hi)
        }
        (Value::Enum(v), Type::Enum { variants }) => variants.contains(v),
        (Value::Struct(fields), Type::Struct { fields: tf }) => {
            fields.len() == tf.len()
                && tf
                    .iter()
                    .all(|(k, t)| fields.get(k).is_some_and(|v| value_within_type(v, t)))
        }
        (Value::Array(items), Type::Array { elem, len }) => {
            items.len() == *len && items.iter().all(|v| value_within_type(v, elem))
        }
        (Value::Opaque, Type::Opaque { .. }) => true,
        (Value::Unit, Type::Unit) => true,
        (_, Type::Named(_)) => true,
        _ => false,
    }
}
