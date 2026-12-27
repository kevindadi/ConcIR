//! Bounded state-space explorer for [`PnModule`] (`unipn-ir/1`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use concir_core::expr::{eval_expr, Value, ValueEnv};
use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::SoundnessBoundary;
use serde::{Deserialize, Serialize};

use crate::model::{ArcDir, PlaceRole, PnModule, PnTransition, PnVarDecl};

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
    pub deadlock_states: Vec<usize>,
    pub terminal_states: Vec<usize>,
    pub truncated: bool,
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
            if let Type::Enum { variants } = &v.ty
                && variants.iter().any(|x| x == name)
            {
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
        let end_marked = self.net.places.iter().any(|p| {
            p.role == PlaceRole::ControlEnd
                && p.scope.as_deref() == Some(name)
                && self.state.tokens[p.id] > 0
        });
        let still_active = self.net.places.iter().any(|p| {
            matches!(
                p.role,
                PlaceRole::Control | PlaceRole::Wait | PlaceRole::Reacquire
            ) && p.scope.as_deref() == Some(name)
                && self.state.tokens[p.id] > 0
        });
        Some(end_marked && !still_active)
    }

    fn is_held(&self, name: &str) -> Option<bool> {
        self.net
            .places
            .iter()
            .find(|p| matches!(p.role, PlaceRole::Mutex | PlaceRole::RwLock) && p.name == name)
            .map(|p| self.state.tokens[p.id] < p.init_tokens)
    }

    fn is_emitted(&self, name: &str) -> Option<bool> {
        Some(self.state.emitted.contains(name))
    }

    fn channel_len(&self, name: &str) -> Option<i128> {
        self.net
            .places
            .iter()
            .find(|p| p.role == PlaceRole::Channel && p.name == name)
            .map(|p| self.state.tokens[p.id] as i128)
    }
}

/// Build the initial [`PnState`] for a [`PnModule`].
pub fn initial_state(net: &PnModule) -> PnState {
    let tokens: Vec<usize> = net.places.iter().map(|p| p.init_tokens).collect();
    let mut vars = BTreeMap::new();
    let dummy_state = PnState {
        tokens: tokens.clone(),
        vars: BTreeMap::new(),
        emitted: BTreeSet::new(),
    };
    for v in &net.vars {
        let env = PnValueEnv {
            net,
            state: &dummy_state,
        };
        let val = eval_expr(&v.init, &env).unwrap_or(default_value_for(&v.ty));
        vars.insert(v.name.clone(), val);
    }
    PnState {
        tokens,
        vars,
        emitted: BTreeSet::new(),
    }
}

fn default_value_for(ty: &Type) -> Value {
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
    let init = initial_state(net);

    let mut tr_arcs: Vec<Vec<(usize, ArcDir, usize)>> = vec![Vec::new(); net.transitions.len()];
    for arc in &net.arcs {
        if arc.transition < tr_arcs.len() {
            tr_arcs[arc.transition].push((arc.place, arc.dir, arc.weight));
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
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut deadlock_states = Vec::new();
    let mut terminal_states = Vec::new();
    let mut reachable_milestones = BTreeSet::new();
    let mut witness_state_for_ms: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut truncated = false;

    state_index.insert(init.clone(), 0);
    states.push(init);
    parent.push(None);
    depths.push(0);
    out_edges.push(Vec::new());
    queue.push_back(0);

    while let Some(sidx) = queue.pop_front() {
        let depth = depths[sidx];
        if depth >= bounds.max_depth {
            truncated = true;
            boundary.push_reason(
                "state_space_truncated",
                format!("reached max_depth={} at state {sidx}", bounds.max_depth),
                Location::Unknown,
            );
            continue;
        }
        let mut enabled_any = false;
        let cur_state = states[sidx].clone();

        for tr in &net.transitions {
            let Some(next) = try_fire(net, tr, &tr_arcs[tr.id], &var_defs, &cur_state) else {
                continue;
            };
            enabled_any = true;
            let next_idx = if let Some(&existing) = state_index.get(&next) {
                existing
            } else {
                if states.len() >= bounds.max_states {
                    truncated = true;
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
                parent.push(Some((sidx, tr.id)));
                depths.push(depth + 1);
                out_edges.push(Vec::new());
                queue.push_back(id);
                id
            };
            if let ActionLabel::Milestone(ref ms) = tr.label {
                reachable_milestones.insert(ms.clone());
                witness_state_for_ms.entry(ms.clone()).or_insert((sidx, tr.id));
            }
            let eidx = edges.len();
            edges.push(PnEdge {
                from: sidx,
                to: next_idx,
                transition: tr.id,
            });
            out_edges[sidx].push(eidx);
        }

        if !enabled_any {
            let has_active_control = net.places.iter().any(|p| {
                matches!(
                    p.role,
                    PlaceRole::Control | PlaceRole::Wait | PlaceRole::Reacquire
                ) && cur_state.tokens[p.id] > 0
            });
            if has_active_control {
                deadlock_states.push(sidx);
            } else {
                terminal_states.push(sidx);
            }
        }
    }

    let witness_animations = witness_state_for_ms
        .into_iter()
        .map(|(ms, (from_s, last_tr))| {
            let mut steps = vec![make_witness_step(&net.transitions[last_tr])];
            let mut cur = from_s;
            while let Some((prev, tr_id)) = parent[cur] {
                steps.push(make_witness_step(&net.transitions[tr_id]));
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
        deadlock_states,
        terminal_states,
        truncated,
        boundary,
        reachable_milestones,
        witness_animations,
    }
}

fn make_witness_step(tr: &PnTransition) -> WitnessStep {
    WitnessStep {
        transition_id: tr.id,
        transition_name: tr.name.clone(),
        label: tr.label.clone(),
        loc: tr.loc.clone(),
    }
}

fn try_fire(
    net: &PnModule,
    tr: &PnTransition,
    arcs: &[(usize, ArcDir, usize)],
    var_defs: &BTreeMap<&str, &PnVarDecl>,
    state: &PnState,
) -> Option<PnState> {
    let mut bcast_ins = Vec::new();
    let mut bcast_outs = Vec::new();

    for &(place, dir, weight) in arcs {
        let tok = state.tokens[place];
        match dir {
            ArcDir::In | ArcDir::Read => {
                if tok < weight {
                    return None;
                }
            }
            ArcDir::Inhibit => {
                if tok != 0 {
                    return None;
                }
            }
            ArcDir::Out => {
                if let Some(cap) = net.places[place].capacity
                    && tok.saturating_add(weight) > cap
                {
                    return None;
                }
            }
            ArcDir::BroadcastIn => bcast_ins.push(place),
            ArcDir::BroadcastOut => bcast_outs.push(place),
        }
    }

    let env = PnValueEnv { net, state };
    if let Some(guard) = &tr.guard {
        match eval_expr(guard, &env) {
            Ok(Value::Bool(true)) => {}
            _ => return None,
        }
    }

    let mut next_vars = state.vars.clone();
    for upd in &tr.updates {
        let val = eval_expr(&upd.expr, &env).ok()?;
        if let Some(vdef) = var_defs.get(upd.target.as_str())
            && !value_within_type(&val, &vdef.ty)
        {
            return None;
        }
        next_vars.insert(upd.target.clone(), val);
    }

    let mut next_tokens = state.tokens.clone();
    for &(place, dir, weight) in arcs {
        match dir {
            ArcDir::In => next_tokens[place] -= weight,
            ArcDir::Out => next_tokens[place] += weight,
            ArcDir::Read | ArcDir::Inhibit | ArcDir::BroadcastIn | ArcDir::BroadcastOut => {}
        }
    }
    for (wp, rp) in bcast_ins.into_iter().zip(bcast_outs) {
        let moved = next_tokens[wp];
        next_tokens[wp] = 0;
        next_tokens[rp] += moved;
    }

    let mut next_emitted = state.emitted.clone();
    if let ActionLabel::Milestone(ref ms) = tr.label {
        next_emitted.insert(ms.clone());
    }

    Some(PnState {
        tokens: next_tokens,
        vars: next_vars,
        emitted: next_emitted,
    })
}

fn value_within_type(val: &Value, ty: &Type) -> bool {
    match (val, ty) {
        (Value::Bool(_), Type::Bool) => true,
        (Value::Int(_), Type::Int) => true,
        (Value::Int(n), Type::BoundedInt { lo, hi }) => {
            *n >= i128::from(*lo) && *n <= i128::from(*hi)
        }
        (Value::Enum(v), Type::Enum { variants }) => variants.contains(v),
        (Value::Opaque, Type::Opaque { .. }) => true,
        (Value::Unit, Type::Unit) => true,
        _ => true,
    }
}
