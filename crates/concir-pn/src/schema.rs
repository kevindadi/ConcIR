//! Domain-owned Petri-net schema ([`ConcirNetSchema`]) built on UniPN's
//! schema-generic `NetSchema` trait, keeping `third_party/UniPN` strictly
//! domain-agnostic.
//!
//! Provides:
//! - [`ConcirNet`] construction from `unipn-ir/1` ([`PnModule`]) and lossless
//!   lifting into `unipn::UniversalModel` via [`LiftToUniversal`].
//! - [`ConcirTransitionSystem`] implementing `TransitionSystem` and
//!   `ObservableTransitionSystem` with structured [`ConcirStepEvent`] faults.
//! - Multi-formalism Ample-Set Partial-Order Reduction ([`explore_pn_with_por`])
//!   composing `StructuralArcIndependence`, `DataVarIndependence`, and
//!   [`ConcirBuiltinIndependence`].
//! - Schema-generic structural reduction ([`reduce_concir_net`]) backed by
//!   `NetReductionPipeline<ConcirNetSchema>` and `DuplicateSilentNetTransitionRule`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use concir_core::expr::{eval_expr, BinaryOp, BuiltinFn, CoreExpr, Literal, UnaryOp, Value, ValueEnv};
use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::{ApproximationKind, DegradationReport};
use concir_dialects::spec::{FairnessSpec, TemporalFormula, VerifyBlock, VerifyRuleKind};
use serde::{Deserialize, Serialize};
use unipn::analysis::{
    AnalysisConfig, DataVarIndependence, DuplicateSilentNetTransitionRule,
    IndependenceAmpleSelector, IndependenceRelation, NetReductionPipeline,
    ObservableTransitionSystem, PorExplorer, PorPreservation, PreservedSet, ReductionOutput,
    SearchStrategy, StateExplorer, StepObserver, StructuralArcIndependence, TransitionSystem,
    UnionIndependence,
};
use unipn::{
    ArcDir as UnipnArcDir, BoolExpr, BoundedCapacity, CapacityPolicy, CmpOp, ColorSort,
    DataStoreSpec, DataVal, DegradationReport as UnipnDegradationReport, Expr, GuardPredicate,
    Interval, LiftToUniversal, Marking, Net, NetBuilder, NodeLabel, Op, Place, PlaceId,
    ProfileFlag, StateUpdater, TimingSpec, TokenInit, Transition, TransitionId, UniversalModel,
    UniversalPlaceExt, UniversalTransitionExt, UpperBound, Val, VarUpdate, VariableAccess,
};

use crate::explore::{
    default_value_for, make_witness_step, state_has_active_control, type_contains_variant,
    value_within_type, ExplorationBounds, ExploredGraph, PnEdge, PnState, WitnessAnimation,
};
use crate::model::{ArcDir, PlaceRole, PnEnvelope, PnModule, PnUpdate, PnVarDecl, Profile};
use crate::universal::{
    concir_approx_to_unipn, format_action_label, merge_unipn_degradations, place_role_key,
    value_to_data_val, UniversalProvenance,
};

/// Place label metadata stored directly in [`ConcirNetSchema`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConcirPlaceMeta {
    pub role: PlaceRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default)]
    pub loc: Location,
}

impl Default for ConcirPlaceMeta {
    fn default() -> Self {
        Self {
            role: PlaceRole::Control,
            scope: None,
            loc: Location::Unknown,
        }
    }
}

impl NodeLabel for ConcirPlaceMeta {
    fn is_silent(&self) -> bool {
        false
    }

    fn display_label(&self) -> Cow<'_, str> {
        Cow::Borrowed(place_role_key(self.role))
    }
}

/// Transition label metadata stored directly in [`ConcirNetSchema`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConcirTransitionMeta {
    pub action: ActionLabel,
    #[serde(default)]
    pub loc: Location,
}

impl Default for ConcirTransitionMeta {
    fn default() -> Self {
        Self {
            action: ActionLabel::Tau,
            loc: Location::Unknown,
        }
    }
}

impl NodeLabel for ConcirTransitionMeta {
    fn is_silent(&self) -> bool {
        matches!(self.action, ActionLabel::Tau)
    }

    fn display_label(&self) -> Cow<'_, str> {
        Cow::Owned(format_action_label(&self.action))
    }
}

fn push_unique(key: String, out: &mut Vec<String>) {
    if !out.contains(&key) {
        out.push(key);
    }
}

fn push_var_with_root(var: &str, out: &mut Vec<String>) {
    push_unique(var.to_string(), out);
    if let Some((root, _)) = var.split_once('.') {
        push_unique(root.to_string(), out);
    }
}

fn flatten_field_chain(expr: &CoreExpr) -> Option<String> {
    match expr {
        CoreExpr::Ident(name) => Some(name.clone()),
        CoreExpr::Field { base, field } => {
            let prefix = flatten_field_chain(base)?;
            Some(format!("{prefix}.{field}"))
        }
        _ => None,
    }
}

fn collect_expr_var_keys(expr: &CoreExpr, out: &mut Vec<String>) {
    match expr {
        CoreExpr::Lit(_) => {}
        CoreExpr::Ident(name) => push_var_with_root(name, out),
        CoreExpr::Path(segs) => {
            if !segs.is_empty() {
                push_unique(segs.join("::"), out);
                push_var_with_root(&segs[0], out);
                if segs.len() == 2 {
                    push_unique(format!("{}.{}", segs[0], segs[1]), out);
                    push_var_with_root(&segs[1], out);
                }
            }
        }
        CoreExpr::Field { base, .. } => {
            if let Some(full) = flatten_field_chain(expr) {
                push_var_with_root(&full, out);
            } else {
                collect_expr_var_keys(base, out);
            }
        }
        CoreExpr::StructLit { fields } => {
            for (_, v) in fields {
                collect_expr_var_keys(v, out);
            }
        }
        CoreExpr::Unary { operand, .. } => collect_expr_var_keys(operand, out),
        CoreExpr::Binary { lhs, rhs, .. } => {
            collect_expr_var_keys(lhs, out);
            collect_expr_var_keys(rhs, out);
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_expr_var_keys(cond, out);
            collect_expr_var_keys(then_br, out);
            collect_expr_var_keys(else_br, out);
        }
        CoreExpr::Builtin { func, args } => match func {
            BuiltinFn::Pre | BuiltinFn::Len => {
                for arg in args {
                    collect_expr_var_keys(arg, out);
                }
            }
            // State-observation builtins are tracked by `ConcirBuiltinIndependence`.
            BuiltinFn::Done | BuiltinFn::Held | BuiltinFn::Emitted => {}
        },
    }
}

/// Transition guard payload with variable read footprint for schema-generic POR.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcirGuard {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expr: Option<CoreExpr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
}

impl VariableAccess<String> for ConcirGuard {
    fn read_vars(&self) -> Vec<String> {
        let mut out = Vec::new();
        for var in &self.reads {
            push_var_with_root(var, &mut out);
        }
        if let Some(expr) = &self.expr {
            collect_expr_var_keys(expr, &mut out);
        }
        out
    }

    fn write_vars(&self) -> Vec<String> {
        Vec::new()
    }
}

/// Evaluation context passed to [`ConcirGuard`]'s [`GuardPredicate`] impl.
pub struct ConcirGuardCtx<'a> {
    pub concir: &'a ConcirNet,
    pub state: &'a PnState,
}

impl<'a> GuardPredicate<ConcirGuardCtx<'a>> for ConcirGuard {
    type Output = Result<bool, String>;

    fn evaluate(&self, ctx: &ConcirGuardCtx<'a>) -> Self::Output {
        let Some(guard) = &self.expr else {
            return Ok(true);
        };
        let env = ConcirValueEnv {
            concir: ctx.concir,
            state: ctx.state,
        };
        match eval_expr(guard, &env) {
            Ok(Value::Bool(b)) => Ok(b),
            Ok(other) => Err(format!("guard evaluated to non-Bool value {other:?}")),
            Err(e) => Err(format!("guard evaluation failed: {e}")),
        }
    }
}

/// Structured error returned by [`ConcirUpdate`]'s [`StateUpdater`] impl.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConcirUpdateError {
    EvalFault(String),
    DomainOverflow(String),
}

/// Evaluation context passed to [`ConcirUpdate`]'s [`StateUpdater`] impl.
pub struct ConcirUpdateCtx<'a> {
    pub concir: &'a ConcirNet,
    pub var_defs: &'a BTreeMap<&'a str, &'a PnVarDecl>,
    pub current: &'a PnState,
    pub next_vars: &'a mut BTreeMap<String, Value>,
}

impl<'a> StateUpdater<ConcirUpdateCtx<'a>> for ConcirUpdate {
    type Error = ConcirUpdateError;

    fn apply(&self, ctx: &mut ConcirUpdateCtx<'a>) -> Result<(), Self::Error> {
        let env = ConcirValueEnv {
            concir: ctx.concir,
            state: ctx.current,
        };
        for upd in &self.updates {
            let val = eval_expr(&upd.expr, &env).map_err(|e| {
                ConcirUpdateError::EvalFault(format!(
                    "update '{}' evaluation failed: {e}",
                    upd.target
                ))
            })?;
            if let Some(vdef) = ctx.var_defs.get(upd.target.as_str())
                && !value_within_type(&val, &vdef.ty)
            {
                return Err(ConcirUpdateError::DomainOverflow(format!(
                    "update '{}' produced out-of-domain value {val:?} for type {}",
                    upd.target, vdef.ty
                )));
            }
            ctx.next_vars.insert(upd.target.clone(), val);
        }
        Ok(())
    }
}

/// Simultaneous transition update payload with variable read/write footprints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcirUpdate {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<PnUpdate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
}

impl VariableAccess<String> for ConcirUpdate {
    fn read_vars(&self) -> Vec<String> {
        let mut out = Vec::new();
        for var in &self.reads {
            push_var_with_root(var, &mut out);
        }
        for upd in &self.updates {
            collect_expr_var_keys(&upd.expr, &mut out);
        }
        out
    }

    fn write_vars(&self) -> Vec<String> {
        let mut out = Vec::new();
        for var in &self.writes {
            push_var_with_root(var, &mut out);
        }
        for upd in &self.updates {
            push_var_with_root(&upd.target, &mut out);
        }
        out
    }
}

unipn::define_net_schema! {
    /// ConcIR's domain-owned Petri-net schema built directly on UniPN's
    /// schema-generic `NetSchema` trait without leaking any ConcIR concepts
    /// into `unipn`.
    pub struct ConcirNetSchema {
        Token = usize,
        PlaceLabel = ConcirPlaceMeta,
        Capacity = BoundedCapacity,
        TransitionLabel = ConcirTransitionMeta,
        Timing = Option<Interval<u64>>,
        Guard = ConcirGuard,
        Update = ConcirUpdate,
    }
}

unipn::define_net_schema! {
    /// Pure dense-time projection schema for running UniPN's
    /// `state_class_graph` directly over ConcIR nets without converting
    /// through `UniversalModel`.
    pub struct ConcirTimedSchema {
        Token = usize,
        PlaceLabel = ConcirPlaceMeta,
        Capacity = BoundedCapacity,
        TransitionLabel = ConcirTransitionMeta,
        Timing = Option<Interval<u64>>,
    }
}

/// Lift a [`CoreExpr`] value expression into UniPN's [`Expr`] AST.
///
/// Returns `None` for any construct without an exact UniPN equivalent (checked
/// or saturating arithmetic, conditionals, struct literals, builtins, or `i64`
/// overflow).
pub fn lift_core_expr(expr: &CoreExpr, vars: &[PnVarDecl]) -> Option<Expr> {
    match expr {
        CoreExpr::Lit(Literal::Bool(b)) => Some(Expr::Lit(Val::bool(*b))),
        CoreExpr::Lit(Literal::Int(n)) => i64::try_from(*n).ok().map(Expr::const_int),
        CoreExpr::Lit(Literal::Str(s)) => Some(Expr::Lit(Val::string(s.clone()))),
        CoreExpr::Ident(name) => {
            if !vars.iter().any(|v| v.name == *name)
                && vars.iter().any(|v| type_contains_variant(&v.ty, name))
            {
                Some(Expr::Lit(Val::enum_val(name.clone())))
            } else {
                Some(Expr::var(name.clone()))
            }
        }
        CoreExpr::Field { .. } => {
            let full = flatten_field_chain(expr)?;
            vars.iter().any(|v| v.name == full).then(|| Expr::var(full))
        }
        CoreExpr::Path(segs) => {
            if segs.len() == 2 {
                let joined = segs.join("::");
                if vars.iter().any(|v| v.name == joined) {
                    return Some(Expr::var(joined));
                }
                let dotted = format!("{}.{}", segs[0], segs[1]);
                if vars.iter().any(|v| v.name == dotted) {
                    return Some(Expr::var(dotted));
                }
                if vars.iter().any(|v| v.name == segs[1]) {
                    return Some(Expr::var(segs[1].clone()));
                }
                if vars.iter().any(|v| type_contains_variant(&v.ty, &segs[1])) {
                    return Some(Expr::Lit(Val::enum_val(segs[1].clone())));
                }
                None
            } else if !segs.is_empty() {
                let joined = segs.join("::");
                vars.iter()
                    .any(|v| v.name == joined)
                    .then(|| Expr::var(joined))
            } else {
                None
            }
        }
        CoreExpr::Unary {
            op: UnaryOp::Neg,
            operand,
        } => {
            if let CoreExpr::Lit(Literal::Int(n)) = operand.as_ref() {
                n.checked_neg()
                    .and_then(|v| i64::try_from(v).ok())
                    .map(Expr::const_int)
            } else {
                Some(Expr::BinOp {
                    op: Op::Sub,
                    lhs: Box::new(Expr::const_int(0)),
                    rhs: Box::new(lift_core_expr(operand, vars)?),
                })
            }
        }
        CoreExpr::Binary { op, lhs, rhs } => {
            let uop = match op {
                BinaryOp::Add => Op::Add,
                BinaryOp::Sub => Op::Sub,
                BinaryOp::Mul => Op::Mul,
                BinaryOp::Div => Op::Div,
                BinaryOp::Mod => Op::Mod,
                _ => return None,
            };
            Some(Expr::BinOp {
                op: uop,
                lhs: Box::new(lift_core_expr(lhs, vars)?),
                rhs: Box::new(lift_core_expr(rhs, vars)?),
            })
        }
        CoreExpr::Unary {
            op: UnaryOp::Not, ..
        }
        | CoreExpr::StructLit { .. }
        | CoreExpr::If { .. }
        | CoreExpr::Builtin { .. } => None,
    }
}

/// Lift a boolean [`CoreExpr`] guard into UniPN's three-valued [`BoolExpr`] AST.
///
/// Returns `None` for any unsupported construct so callers never silently drop
/// guard semantics.
pub fn lift_core_bool_expr(expr: &CoreExpr, vars: &[PnVarDecl]) -> Option<BoolExpr> {
    match expr {
        CoreExpr::Lit(Literal::Bool(true)) => Some(BoolExpr::True),
        CoreExpr::Lit(Literal::Bool(false)) => Some(BoolExpr::Not(Box::new(BoolExpr::True))),
        CoreExpr::Ident(name) => Some(BoolExpr::Cmp {
            op: CmpOp::Eq,
            lhs: Box::new(Expr::var(name.clone())),
            rhs: Box::new(Expr::Lit(Val::bool(true))),
        }),
        CoreExpr::Field { .. } => {
            let full = flatten_field_chain(expr)?;
            vars.iter().any(|v| v.name == full).then(|| BoolExpr::Cmp {
                op: CmpOp::Eq,
                lhs: Box::new(Expr::var(full)),
                rhs: Box::new(Expr::Lit(Val::bool(true))),
            })
        }
        CoreExpr::Unary {
            op: UnaryOp::Not,
            operand,
        } => Some(BoolExpr::Not(Box::new(lift_core_bool_expr(operand, vars)?))),
        CoreExpr::Binary {
            op: BinaryOp::And,
            lhs,
            rhs,
        } => Some(BoolExpr::And(
            Box::new(lift_core_bool_expr(lhs, vars)?),
            Box::new(lift_core_bool_expr(rhs, vars)?),
        )),
        CoreExpr::Binary {
            op: BinaryOp::Or,
            lhs,
            rhs,
        } => Some(BoolExpr::Or(
            Box::new(lift_core_bool_expr(lhs, vars)?),
            Box::new(lift_core_bool_expr(rhs, vars)?),
        )),
        CoreExpr::Binary { op, lhs, rhs } => {
            let cmp = match op {
                BinaryOp::Eq => CmpOp::Eq,
                BinaryOp::Ne => CmpOp::Ne,
                BinaryOp::Lt => CmpOp::Lt,
                BinaryOp::Le => CmpOp::Le,
                BinaryOp::Gt => CmpOp::Gt,
                BinaryOp::Ge => CmpOp::Ge,
                _ => return None,
            };
            Some(BoolExpr::Cmp {
                op: cmp,
                lhs: Box::new(lift_core_expr(lhs, vars)?),
                rhs: Box::new(lift_core_expr(rhs, vars)?),
            })
        }
        _ => None,
    }
}

/// Lift a simultaneous slice of [`PnUpdate`]s into UniPN's [`VarUpdate`] map
/// (all-or-nothing: returns `None` if `updates` is empty or any RHS fails to lift).
pub fn lift_core_updates(updates: &[PnUpdate], vars: &[PnVarDecl]) -> Option<VarUpdate> {
    if updates.is_empty() {
        return None;
    }
    let mut map = VarUpdate::new();
    for upd in updates {
        if map.contains_key(&upd.target) {
            return None;
        }
        map.insert(upd.target.clone(), lift_core_expr(&upd.expr, vars)?);
    }
    Some(map)
}

/// Strongly-typed in-memory Petri net over [`ConcirNetSchema`].
#[derive(Debug, Clone)]
pub struct ConcirNet {
    pub name: String,
    pub net: Net<ConcirNetSchema>,
    pub initial: Marking<usize>,
    pub profiles: BTreeSet<Profile>,
    pub vars: Vec<PnVarDecl>,
    pub declared_milestones: Vec<String>,
    pub envelope: PnEnvelope,
    pub build_degradations: UnipnDegradationReport,
}

impl ConcirNet {
    /// Build a [`ConcirNet`] and its [`UniversalProvenance`] table from a
    /// `unipn-ir/1` [`PnModule`].
    pub fn from_pn_module(module: &PnModule) -> (Self, UniversalProvenance) {
        let mut builder: NetBuilder<ConcirNetSchema> = NetBuilder::new();
        let mut prov = UniversalProvenance::default();
        let mut build_degradations = UnipnDegradationReport::new();
        let mut envelope = module.envelope.clone();

        let mut place_ids: BTreeMap<usize, PlaceId> = BTreeMap::new();
        for p in &module.places {
            let pid = builder.add_place_with(
                &p.name,
                ConcirPlaceMeta {
                    role: p.role,
                    scope: p.scope.clone(),
                    loc: p.loc.clone(),
                },
                BoundedCapacity::new(p.capacity, CapacityPolicy::Reject),
                (),
                p.init_tokens,
            );
            place_ids.insert(p.id, pid);
            prov.place_locs.push(p.loc.clone());
            prov.place_names.push(p.name.clone());
        }

        let mut tr_ids: BTreeMap<usize, TransitionId> = BTreeMap::new();
        for t in &module.transitions {
            let mut timing = None;
            if let Some((lo, hi)) = t.time_window {
                match Interval::new(lo, false, UpperBound::Finite { value: hi, open: false }) {
                    Ok(iv) => timing = Some(iv),
                    Err(_) => {
                        let msg = format!(
                            "transition '{}' has invalid time_window [{lo}, {hi}]",
                            t.name
                        );
                        build_degradations.record(
                            "to_universal_model",
                            Some(ProfileFlag::Time),
                            unipn::ApproximationKind::Incomplete,
                            msg.clone(),
                        );
                        envelope
                            .soundness_boundary
                            .push_reason("invalid_time_window", msg, t.loc.clone());
                    }
                }
            }
            let tid = builder.add_transition_with(
                &t.name,
                ConcirTransitionMeta {
                    action: t.label.clone(),
                    loc: t.loc.clone(),
                },
                (),
                timing,
                ConcirGuard {
                    expr: t.guard.clone(),
                    reads: t.effects.reads.clone(),
                },
                ConcirUpdate {
                    updates: t.updates.clone(),
                    reads: Vec::new(),
                    writes: t.effects.writes.clone(),
                },
                (),
            );
            tr_ids.insert(t.id, tid);
            prov.transition_locs.push(t.loc.clone());
            prov.transition_names.push(t.name.clone());
            prov.transition_labels.push(t.label.clone());
        }

        let mut bcast_in: BTreeMap<usize, Vec<PlaceId>> = BTreeMap::new();
        let mut bcast_out: BTreeMap<usize, Vec<PlaceId>> = BTreeMap::new();

        for arc in &module.arcs {
            let Some(&pid) = place_ids.get(&arc.place) else {
                let msg = format!("arc references unknown place id {}", arc.place);
                build_degradations.record(
                    "to_universal_model",
                    None,
                    unipn::ApproximationKind::Incomplete,
                    msg.clone(),
                );
                envelope
                    .soundness_boundary
                    .push_reason("dangling_arc", msg, Location::Unknown);
                continue;
            };
            let Some(&tid) = tr_ids.get(&arc.transition) else {
                let msg = format!("arc references unknown transition id {}", arc.transition);
                build_degradations.record(
                    "to_universal_model",
                    None,
                    unipn::ApproximationKind::Incomplete,
                    msg.clone(),
                );
                envelope
                    .soundness_boundary
                    .push_reason("dangling_arc", msg, Location::Unknown);
                continue;
            };
            match arc.dir {
                ArcDir::BroadcastIn => bcast_in.entry(arc.transition).or_default().push(pid),
                ArcDir::BroadcastOut => bcast_out.entry(arc.transition).or_default().push(pid),
                ArcDir::In | ArcDir::Out | ArcDir::Read | ArcDir::Inhibit => {
                    if arc.weight == 0 {
                        let msg = format!(
                            "skipped weight-0 arc on place {} -> transition {}",
                            arc.place, arc.transition
                        );
                        build_degradations.record(
                            "to_universal_model",
                            None,
                            unipn::ApproximationKind::Incomplete,
                            msg.clone(),
                        );
                        envelope
                            .soundness_boundary
                            .push_reason("zero_weight_arc", msg, Location::Unknown);
                        continue;
                    }
                    match arc.dir {
                        ArcDir::In => builder.add_input(pid, tid, arc.weight),
                        ArcDir::Out => builder.add_output(tid, pid, arc.weight),
                        ArcDir::Read => builder.add_read(pid, tid, arc.weight),
                        ArcDir::Inhibit => builder.add_inhibitor(pid, tid, arc.weight),
                        ArcDir::BroadcastIn | ArcDir::BroadcastOut => unreachable!(),
                    }
                }
            }
        }

        let mut bcast_keys: BTreeSet<usize> = BTreeSet::new();
        bcast_keys.extend(bcast_in.keys().copied());
        bcast_keys.extend(bcast_out.keys().copied());
        for tr_key in bcast_keys {
            let Some(&tid) = tr_ids.get(&tr_key) else {
                continue;
            };
            let ins = bcast_in.remove(&tr_key).unwrap_or_default();
            let outs = bcast_out.remove(&tr_key).unwrap_or_default();
            if ins.len() != outs.len() {
                let msg = format!(
                    "unpaired broadcast endpoints on transition id {tr_key} (in={}, out={})",
                    ins.len(),
                    outs.len()
                );
                build_degradations.record(
                    "to_universal_model",
                    Some(ProfileFlag::ExtendedArcs),
                    unipn::ApproximationKind::Incomplete,
                    msg.clone(),
                );
                envelope
                    .soundness_boundary
                    .push_reason("eval_error", msg, Location::Unknown);
            }
            for (wait_pid, reacq_pid) in ins.into_iter().zip(outs) {
                builder.add_broadcast(wait_pid, tid, reacq_pid);
            }
        }

        let (net, state) = builder.build();
        let concir_net = Self {
            name: module.name.clone(),
            net,
            initial: state.marking,
            profiles: module.profiles.clone(),
            vars: module.vars.clone(),
            declared_milestones: module.declared_milestones.clone(),
            envelope,
            build_degradations,
        };
        (concir_net, prov)
    }

    /// Evaluate initial variable declarations to build the starting [`PnState`].
    pub fn initial_pn_state(&self) -> PnState {
        let mut state = PnState {
            tokens: self.initial.0.clone(),
            vars: BTreeMap::new(),
            emitted: BTreeSet::new(),
        };
        for v in &self.vars {
            let env = ConcirValueEnv {
                concir: self,
                state: &state,
            };
            let val = eval_expr(&v.init, &env).unwrap_or_else(|_| default_value_for(&v.ty));
            state.vars.insert(v.name.clone(), val);
        }
        state
    }

    /// Project this [`ConcirNet`] directly onto [`ConcirTimedSchema`] (no
    /// `UniversalModel` conversion) with explicit `OverApprox` degradations
    /// whenever data, guards, updates, or colors are erased.
    pub fn to_timed_schema(&self) -> (Net<ConcirTimedSchema>, DegradationReport) {
        let places = self
            .net
            .places
            .iter()
            .map(|p| Place::from_parts(p.id, p.name.clone(), p.label.clone(), p.capacity, ()))
            .collect();
        let transitions = self
            .net
            .transitions
            .iter()
            .map(|t| {
                Transition::from_parts(t.id, t.name.clone(), t.label.clone(), (), t.timing, (), (), ())
            })
            .collect();
        let arcs = self
            .net
            .arcs()
            .iter()
            .map(|a| unipn::Arc::from_parts(a.place, a.transition, a.direction, a.weight, (), (), ()))
            .collect();
        let mut degradations = self.envelope.degradations.clone();
        merge_unipn_degradations(&mut degradations, &self.build_degradations, Location::Unknown);
        if self.profiles.contains(&Profile::Data)
            || !self.vars.is_empty()
            || self
                .net
                .transitions
                .iter()
                .any(|t| t.guard.expr.is_some() || !t.update.updates.is_empty())
        {
            degradations.push(
                "to_timed_schema",
                ApproximationKind::OverApprox,
                "data variables, guards, or updates erased when projecting to pure timed schema",
                Location::Unknown,
            );
        }
        if self.profiles.contains(&Profile::Color) {
            degradations.push(
                "to_timed_schema",
                ApproximationKind::OverApprox,
                "color sorts erased when projecting to pure timed schema",
                Location::Unknown,
            );
        }
        (Net::from_parts(places, transitions, arcs), degradations)
    }

    /// Lift this [`ConcirNet`] into a [`UniversalModel`] using UniPN's
    /// [`LiftToUniversal`] contract.
    pub fn to_universal_model(&self) -> UniversalModel {
        let mut model = UniversalModel::lift_with(&self.net, &self.initial, &ConcirLifter(self));
        for prof in &self.profiles {
            match prof {
                Profile::Pt => model.profiles.insert(ProfileFlag::Pt),
                Profile::Color => model.profiles.insert(ProfileFlag::Color),
                Profile::Data => model.profiles.insert(ProfileFlag::Data),
                Profile::Time => model.profiles.insert(ProfileFlag::Time),
            }
        }
        for entry in &self.envelope.degradations.entries {
            model.degradations.record(
                entry.pass.clone(),
                None,
                concir_approx_to_unipn(entry.approx),
                entry.detail.clone(),
            );
        }
        model.degradations.extend(self.build_degradations.clone());
        model
    }
}

struct ConcirLifter<'a>(&'a ConcirNet);

impl LiftToUniversal<ConcirNetSchema> for ConcirLifter<'_> {
    type PlaceLabel = String;
    type TransitionLabel = String;
    type PlaceExt = ();
    type TransitionExt = ();
    type ArcExt = ();

    fn place_label(&self, place: &Place<ConcirNetSchema>) -> String {
        place.name.clone()
    }

    fn transition_label(&self, transition: &Transition<ConcirNetSchema>) -> String {
        format_action_label(&transition.label.action)
    }

    fn place_capacity(&self, place: &Place<ConcirNetSchema>) -> BoundedCapacity {
        place.capacity
    }

    fn place_ext(&self, place: &Place<ConcirNetSchema>) -> UniversalPlaceExt<()> {
        let mut ext = UniversalPlaceExt::default();
        if self.0.profiles.contains(&Profile::Color)
            && let Some(scope) = &place.label.scope
        {
            ext.color_sort = Some(ColorSort::Named(scope.clone()));
        }
        ext.metadata.insert(
            "concir.role".to_string(),
            place_role_key(place.label.role).to_string(),
        );
        if let Some(scope) = &place.label.scope {
            ext.metadata
                .insert("concir.scope".to_string(), scope.clone());
        }
        ext
    }

    fn initial_token(&self, _place: &Place<ConcirNetSchema>, slot: &usize) -> TokenInit {
        TokenInit::Count(*slot)
    }

    fn transition_timing(&self, transition: &Transition<ConcirNetSchema>) -> Option<TimingSpec> {
        transition.timing.map(TimingSpec::interval)
    }

    fn transition_guard(&self, transition: &Transition<ConcirNetSchema>) -> Option<BoolExpr> {
        transition
            .guard
            .expr
            .as_ref()
            .and_then(|e| lift_core_bool_expr(e, &self.0.vars))
    }

    fn transition_update(&self, transition: &Transition<ConcirNetSchema>) -> Option<VarUpdate> {
        lift_core_updates(&transition.update.updates, &self.0.vars)
    }

    fn transition_ext(
        &self,
        transition: &Transition<ConcirNetSchema>,
    ) -> UniversalTransitionExt<()> {
        let mut reads_vars = Vec::new();
        for r in transition
            .guard
            .reads
            .iter()
            .chain(transition.update.reads.iter())
        {
            if !reads_vars.contains(r) {
                reads_vars.push(r.clone());
            }
        }
        let mut ext = UniversalTransitionExt {
            guard_expr: transition.guard.expr.as_ref().map(ToString::to_string),
            reads_vars,
            writes_vars: transition.update.writes.clone(),
            metadata: BTreeMap::new(),
            custom: (),
        };
        if let Ok(label_json) = serde_json::to_string(&transition.label.action) {
            ext.metadata
                .insert("concir.action_label".to_string(), label_json);
        }
        if !transition.update.updates.is_empty()
            && let Ok(updates_json) = serde_json::to_string(&transition.update.updates)
        {
            ext.metadata
                .insert("concir.updates".to_string(), updates_json);
        }
        ext
    }

    fn data_store(&self) -> DataStoreSpec {
        let init = self.0.initial_pn_state();
        let mut store = DataStoreSpec::new();
        for v in &self.0.vars {
            let val = init
                .vars
                .get(&v.name)
                .map(value_to_data_val)
                .unwrap_or(DataVal::Unknown);
            store.init_vars.insert(v.name.clone(), val);
            if let Type::BoundedInt { lo, hi } = v.ty
                && lo <= hi
            {
                store.domains.insert(v.name.clone(), (lo, hi));
            }
        }
        store
    }
}

/// Evaluation environment exposing `PnState` variables, `held`, `len`, `done`,
/// and `emitted` over a [`ConcirNet`].
struct ConcirValueEnv<'a> {
    concir: &'a ConcirNet,
    state: &'a PnState,
}

impl ValueEnv for ConcirValueEnv<'_> {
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
        for v in &self.concir.vars {
            if type_contains_variant(&v.ty, name) {
                return Some(name.to_string());
            }
        }
        None
    }

    fn is_done(&self, name: &str) -> Option<bool> {
        let has_end = self
            .concir
            .net
            .places
            .iter()
            .any(|p| p.label.role == PlaceRole::ControlEnd && p.label.scope.as_deref() == Some(name));
        if !has_end {
            return None;
        }
        let end_marked = self.concir.net.places.iter().enumerate().any(|(idx, p)| {
            p.label.role == PlaceRole::ControlEnd
                && p.label.scope.as_deref() == Some(name)
                && self.state.tokens.get(idx).copied().unwrap_or(0) > 0
        });
        let still_active = self.concir.net.places.iter().enumerate().any(|(idx, p)| {
            matches!(
                p.label.role,
                PlaceRole::Control | PlaceRole::Wait | PlaceRole::Reacquire
            ) && p.label.scope.as_deref() == Some(name)
                && self.state.tokens.get(idx).copied().unwrap_or(0) > 0
        });
        Some(end_marked && !still_active)
    }

    fn is_held(&self, name: &str) -> Option<bool> {
        self.concir
            .net
            .places
            .iter()
            .enumerate()
            .find(|(_, p)| matches!(p.label.role, PlaceRole::Mutex | PlaceRole::RwLock) && p.name == name)
            .map(|(idx, _)| {
                self.state.tokens.get(idx).copied().unwrap_or(0) < self.concir.initial.tokens(PlaceId(idx))
            })
    }

    fn is_emitted(&self, name: &str) -> Option<bool> {
        Some(self.state.emitted.contains(name))
    }

    fn channel_len(&self, name: &str) -> Option<i128> {
        self.concir
            .net
            .places
            .iter()
            .enumerate()
            .find(|(_, p)| p.label.role == PlaceRole::Channel && p.name == name)
            .map(|(idx, _)| self.state.tokens.get(idx).copied().unwrap_or(0) as i128)
    }
}

/// Fault event emitted by [`ConcirTransitionSystem`] via `StepObserver`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConcirStepEvent {
    EvalFault {
        transition: TransitionId,
        loc: Location,
        message: String,
    },
    DomainOverflow {
        transition: TransitionId,
        loc: Location,
        message: String,
    },
}

/// Schema-generic execution system executing a [`ConcirNet`] over [`PnState`].
pub struct ConcirTransitionSystem<'a> {
    concir: &'a ConcirNet,
    var_defs: BTreeMap<&'a str, &'a PnVarDecl>,
    faults: RefCell<Vec<ConcirStepEvent>>,
}

impl<'a> ConcirTransitionSystem<'a> {
    /// Wrap `concir` for execution via UniPN explorers (`BuiltinExplorer`, `PorExplorer`).
    pub fn new(concir: &'a ConcirNet) -> Self {
        let var_defs = concir
            .vars
            .iter()
            .map(|v| (v.name.as_str(), v))
            .collect();
        Self {
            concir,
            var_defs,
            faults: RefCell::new(Vec::new()),
        }
    }

    /// Drain all evaluation and domain-overflow faults recorded during exploration.
    pub fn take_faults(&self) -> Vec<ConcirStepEvent> {
        std::mem::take(&mut *self.faults.borrow_mut())
    }

    fn guard_allows_observed<O: StepObserver<ConcirStepEvent>>(
        &self,
        state: &PnState,
        tid: TransitionId,
        observer: &mut O,
    ) -> bool {
        let Some(tr) = self.concir.net.transition(tid) else {
            return false;
        };
        let ctx = ConcirGuardCtx {
            concir: self.concir,
            state,
        };
        match tr.guard.evaluate(&ctx) {
            Ok(allowed) => allowed,
            Err(err) => {
                observer.on_event(ConcirStepEvent::EvalFault {
                    transition: tid,
                    loc: tr.label.loc.clone(),
                    message: format!("transition '{}': {err}", tr.name),
                });
                false
            }
        }
    }

    fn eval_fire_observed<O: StepObserver<ConcirStepEvent>>(
        &self,
        state: &PnState,
        tid: TransitionId,
        check_guard: bool,
        observer: &mut O,
    ) -> Option<PnState> {
        let tr = self.concir.net.transition(tid)?;
        let marking = Marking::new(state.tokens.clone());
        if !self.concir.net.structurally_enabled(&marking, tid)
            || !self.concir.net.capacity_allows(&marking, tid)
        {
            return None;
        }
        if check_guard && !self.guard_allows_observed(state, tid, observer) {
            return None;
        }

        let mut next_vars = state.vars.clone();
        let mut upd_ctx = ConcirUpdateCtx {
            concir: self.concir,
            var_defs: &self.var_defs,
            current: state,
            next_vars: &mut next_vars,
        };
        if let Err(err) = tr.update.apply(&mut upd_ctx) {
            match err {
                ConcirUpdateError::EvalFault(msg) => {
                    observer.on_event(ConcirStepEvent::EvalFault {
                        transition: tid,
                        loc: tr.label.loc.clone(),
                        message: format!("transition '{}': {msg}", tr.name),
                    });
                }
                ConcirUpdateError::DomainOverflow(msg) => {
                    observer.on_event(ConcirStepEvent::DomainOverflow {
                        transition: tid,
                        loc: tr.label.loc.clone(),
                        message: format!("transition '{}': {msg}", tr.name),
                    });
                }
            }
            return None;
        }

        let next_marking = self
            .concir
            .net
            .fire_discrete_observed(&marking, tid, &mut ())?;
        let mut next_emitted = state.emitted.clone();
        if let ActionLabel::Milestone(ref ms) = tr.label.action {
            next_emitted.insert(ms.clone());
        }
        Some(PnState {
            tokens: next_marking.0,
            vars: next_vars,
            emitted: next_emitted,
        })
    }
}

struct FaultRecorder<'a>(&'a RefCell<Vec<ConcirStepEvent>>);

impl StepObserver<ConcirStepEvent> for FaultRecorder<'_> {
    fn on_event(&mut self, event: ConcirStepEvent) {
        self.0.borrow_mut().push(event);
    }
}

impl TransitionSystem for ConcirTransitionSystem<'_> {
    type State = PnState;
    type Action = TransitionId;

    fn enabled_actions(&self, state: &Self::State) -> Vec<Self::Action> {
        let marking = Marking::new(state.tokens.clone());
        let mut recorder = FaultRecorder(&self.faults);
        let mut enabled = Vec::new();
        for t in &self.concir.net.transitions {
            if self.concir.net.structurally_enabled(&marking, t.id)
                && self.concir.net.capacity_allows(&marking, t.id)
                && self.guard_allows_observed(state, t.id, &mut recorder)
            {
                enabled.push(t.id);
            }
        }
        enabled
    }

    fn fire_action(&self, state: &Self::State, action: &Self::Action) -> Option<Self::State> {
        let mut recorder = FaultRecorder(&self.faults);
        self.eval_fire_observed(state, *action, true, &mut recorder)
    }

    fn successor_action(&self, state: &Self::State, action: &Self::Action) -> Option<Self::State> {
        let mut recorder = FaultRecorder(&self.faults);
        // Guard was already evaluated in `enabled_actions`; avoid double-reporting guard faults.
        self.eval_fire_observed(state, *action, false, &mut recorder)
    }
}

impl ObservableTransitionSystem for ConcirTransitionSystem<'_> {
    type Event = ConcirStepEvent;

    fn fire_observed<O: StepObserver<Self::Event>>(
        &self,
        state: &Self::State,
        action: &Self::Action,
        observer: &mut O,
    ) -> Option<Self::State> {
        self.eval_fire_observed(state, *action, true, observer)
    }
}

/// Conservative POR dependency relation capturing ConcIR state-observation
/// builtins (`emitted`, `held`, `len`, `done`) inside guards and updates.
#[derive(Debug, Clone)]
pub struct ConcirBuiltinIndependence {
    read_milestones: Vec<BTreeSet<String>>,
    write_milestones: Vec<BTreeSet<String>>,
    read_resources: Vec<BTreeSet<String>>,
    write_resources: Vec<BTreeSet<String>>,
    read_channels: Vec<BTreeSet<String>>,
    write_channels: Vec<BTreeSet<String>>,
    read_scopes: Vec<BTreeSet<String>>,
    write_scopes: Vec<BTreeSet<String>>,
    opaque_builtin: Vec<bool>,
}

fn builtin_arg_name(args: &[CoreExpr]) -> Option<String> {
    if args.len() != 1 {
        return None;
    }
    match &args[0] {
        CoreExpr::Ident(s) | CoreExpr::Lit(Literal::Str(s)) => Some(s.clone()),
        CoreExpr::Path(segs) if !segs.is_empty() => Some(segs.join("::")),
        _ => None,
    }
}

fn collect_builtin_reads(
    expr: &CoreExpr,
    milestones: &mut BTreeSet<String>,
    resources: &mut BTreeSet<String>,
    channels: &mut BTreeSet<String>,
    scopes: &mut BTreeSet<String>,
    opaque: &mut bool,
) {
    match expr {
        CoreExpr::Builtin { func, args } => {
            match func {
                BuiltinFn::Emitted => match builtin_arg_name(args) {
                    Some(name) => {
                        milestones.insert(name);
                    }
                    None => *opaque = true,
                },
                BuiltinFn::Held => match builtin_arg_name(args) {
                    Some(name) => {
                        resources.insert(name);
                    }
                    None => *opaque = true,
                },
                BuiltinFn::Len => match builtin_arg_name(args) {
                    Some(name) => {
                        channels.insert(name);
                    }
                    None => *opaque = true,
                },
                BuiltinFn::Done => match builtin_arg_name(args) {
                    Some(name) => {
                        scopes.insert(name);
                    }
                    None => *opaque = true,
                },
                BuiltinFn::Pre => {}
            }
            for arg in args {
                collect_builtin_reads(arg, milestones, resources, channels, scopes, opaque);
            }
        }
        CoreExpr::Field { base, .. } => {
            collect_builtin_reads(base, milestones, resources, channels, scopes, opaque);
        }
        CoreExpr::StructLit { fields } => {
            for (_, v) in fields {
                collect_builtin_reads(v, milestones, resources, channels, scopes, opaque);
            }
        }
        CoreExpr::Unary { operand, .. } => {
            collect_builtin_reads(operand, milestones, resources, channels, scopes, opaque);
        }
        CoreExpr::Binary { lhs, rhs, .. } => {
            collect_builtin_reads(lhs, milestones, resources, channels, scopes, opaque);
            collect_builtin_reads(rhs, milestones, resources, channels, scopes, opaque);
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_builtin_reads(cond, milestones, resources, channels, scopes, opaque);
            collect_builtin_reads(then_br, milestones, resources, channels, scopes, opaque);
            collect_builtin_reads(else_br, milestones, resources, channels, scopes, opaque);
        }
        CoreExpr::Lit(_) | CoreExpr::Ident(_) | CoreExpr::Path(_) => {}
    }
}

impl ConcirBuiltinIndependence {
    /// Analyze `concir` to compute builtin read/write dependencies per transition.
    pub fn from_concir_net(concir: &ConcirNet) -> Self {
        let n = concir.net.num_transitions();
        let mut read_milestones = vec![BTreeSet::new(); n];
        let mut write_milestones = vec![BTreeSet::new(); n];
        let mut read_resources = vec![BTreeSet::new(); n];
        let mut write_resources = vec![BTreeSet::new(); n];
        let mut read_channels = vec![BTreeSet::new(); n];
        let mut write_channels = vec![BTreeSet::new(); n];
        let mut read_scopes = vec![BTreeSet::new(); n];
        let mut write_scopes = vec![BTreeSet::new(); n];
        let mut opaque_builtin = vec![false; n];

        for t in &concir.net.transitions {
            let ti = t.id.index();
            if let Some(expr) = &t.guard.expr {
                collect_builtin_reads(
                    expr,
                    &mut read_milestones[ti],
                    &mut read_resources[ti],
                    &mut read_channels[ti],
                    &mut read_scopes[ti],
                    &mut opaque_builtin[ti],
                );
            }
            for upd in &t.update.updates {
                collect_builtin_reads(
                    &upd.expr,
                    &mut read_milestones[ti],
                    &mut read_resources[ti],
                    &mut read_channels[ti],
                    &mut read_scopes[ti],
                    &mut opaque_builtin[ti],
                );
            }
            if let ActionLabel::Milestone(ref ms) = t.label.action {
                write_milestones[ti].insert(ms.clone());
            }
            for arc in concir.net.arcs_for(t.id) {
                let mut mutated_places = Vec::new();
                match arc.direction {
                    UnipnArcDir::Input | UnipnArcDir::Output | UnipnArcDir::Reset => {
                        mutated_places.push(arc.place);
                    }
                    UnipnArcDir::Broadcast { to } => {
                        mutated_places.push(arc.place);
                        mutated_places.push(to);
                    }
                    UnipnArcDir::Read | UnipnArcDir::Inhibitor => {}
                }
                for pid in mutated_places {
                    if let Some(place) = concir.net.place(pid) {
                        match place.label.role {
                            PlaceRole::Mutex | PlaceRole::RwLock => {
                                write_resources[ti].insert(place.name.clone());
                            }
                            PlaceRole::Channel => {
                                write_channels[ti].insert(place.name.clone());
                            }
                            _ => {}
                        }
                        if let Some(scope) = &place.label.scope {
                            write_scopes[ti].insert(scope.clone());
                        }
                    }
                }
            }
        }

        Self {
            read_milestones,
            write_milestones,
            read_resources,
            write_resources,
            read_channels,
            write_channels,
            read_scopes,
            write_scopes,
            opaque_builtin,
        }
    }
}

fn sets_conflict(
    r1: &BTreeSet<String>,
    w1: &BTreeSet<String>,
    r2: &BTreeSet<String>,
    w2: &BTreeSet<String>,
) -> bool {
    !w1.is_disjoint(w2) || !w1.is_disjoint(r2) || !w2.is_disjoint(r1)
}

impl IndependenceRelation<PnState, TransitionId> for ConcirBuiltinIndependence {
    fn are_dependent(&self, _state: &PnState, a1: &TransitionId, a2: &TransitionId) -> bool {
        let i = a1.index();
        let j = a2.index();
        if i >= self.opaque_builtin.len() || j >= self.opaque_builtin.len() {
            return true;
        }
        if self.opaque_builtin[i] || self.opaque_builtin[j] {
            return true;
        }
        sets_conflict(
            &self.read_milestones[i],
            &self.write_milestones[i],
            &self.read_milestones[j],
            &self.write_milestones[j],
        ) || sets_conflict(
            &self.read_resources[i],
            &self.write_resources[i],
            &self.read_resources[j],
            &self.write_resources[j],
        ) || sets_conflict(
            &self.read_channels[i],
            &self.write_channels[i],
            &self.read_channels[j],
            &self.write_channels[j],
        ) || sets_conflict(
            &self.read_scopes[i],
            &self.write_scopes[i],
            &self.read_scopes[j],
            &self.write_scopes[j],
        )
    }

    fn is_visible(&self, _state: &PnState, _action: &TransitionId) -> bool {
        false
    }
}

/// Collect transition indices whose updates write any variable in `watched_vars`
/// (with struct-root normalization).
pub fn concir_visible_for_vars(
    concir: &ConcirNet,
    watched_vars: &BTreeSet<String>,
) -> BTreeSet<usize> {
    let mut normalized = BTreeSet::new();
    for var in watched_vars {
        normalized.insert(var.clone());
        if let Some((root, _)) = var.split_once('.') {
            normalized.insert(root.to_string());
        }
    }
    let mut out = BTreeSet::new();
    for t in &concir.net.transitions {
        if t.update
            .write_vars()
            .iter()
            .any(|w| normalized.contains(w))
        {
            out.insert(t.id.index());
        }
    }
    out
}

/// Compute the POR-visible transition set for `concir`: every observable
/// transition, every index in `extra_visible`, and every transition writing a
/// variable referenced in `concir.envelope.gluing`.
pub fn concir_visible_transitions(
    concir: &ConcirNet,
    extra_visible: &BTreeSet<usize>,
) -> HashSet<TransitionId> {
    let mut visible = HashSet::new();
    let mut gluing_vars = BTreeSet::new();
    for rule in &concir.envelope.gluing {
        let mut keys = Vec::new();
        collect_expr_var_keys(&rule.abstract_expr, &mut keys);
        collect_expr_var_keys(&rule.concrete_expr, &mut keys);
        gluing_vars.extend(keys);
    }
    for &idx in &concir_visible_for_vars(concir, &gluing_vars) {
        visible.insert(TransitionId(idx));
    }
    for &idx in extra_visible {
        visible.insert(TransitionId(idx));
    }
    for t in &concir.net.transitions {
        if !t.label.is_silent() {
            visible.insert(t.id);
        }
    }
    visible
}

fn formula_uses_next(f: &TemporalFormula) -> bool {
    match f {
        TemporalFormula::X(_) | TemporalFormula::AX(_) | TemporalFormula::EX(_) => true,
        TemporalFormula::Atom(_) => false,
        TemporalFormula::Not(a)
        | TemporalFormula::AG(a)
        | TemporalFormula::AF(a)
        | TemporalFormula::EG(a)
        | TemporalFormula::EF(a)
        | TemporalFormula::G(a)
        | TemporalFormula::F(a) => formula_uses_next(a),
        TemporalFormula::And(args) | TemporalFormula::Or(args) => {
            args.iter().any(formula_uses_next)
        }
        TemporalFormula::Implies { lhs, rhs }
        | TemporalFormula::AU { lhs, rhs }
        | TemporalFormula::EU { lhs, rhs }
        | TemporalFormula::U { lhs, rhs }
        | TemporalFormula::W { lhs, rhs } => formula_uses_next(lhs) || formula_uses_next(rhs),
    }
}

fn collect_formula_exprs(f: &TemporalFormula, out: &mut Vec<CoreExpr>) {
    match f {
        TemporalFormula::Atom(e) => out.push(e.clone()),
        TemporalFormula::Not(a)
        | TemporalFormula::AG(a)
        | TemporalFormula::AF(a)
        | TemporalFormula::AX(a)
        | TemporalFormula::EG(a)
        | TemporalFormula::EF(a)
        | TemporalFormula::EX(a)
        | TemporalFormula::G(a)
        | TemporalFormula::F(a)
        | TemporalFormula::X(a) => collect_formula_exprs(a, out),
        TemporalFormula::And(args) | TemporalFormula::Or(args) => {
            for a in args {
                collect_formula_exprs(a, out);
            }
        }
        TemporalFormula::Implies { lhs, rhs }
        | TemporalFormula::AU { lhs, rhs }
        | TemporalFormula::EU { lhs, rhs }
        | TemporalFormula::U { lhs, rhs }
        | TemporalFormula::W { lhs, rhs } => {
            collect_formula_exprs(lhs, out);
            collect_formula_exprs(rhs, out);
        }
    }
}

fn qualify_single_scope(expr: &CoreExpr, scope: &[String], vars: &[PnVarDecl]) -> CoreExpr {
    if scope.len() != 1 {
        return expr.clone();
    }
    let lock = &scope[0];
    let prefix = format!("{lock}.");
    let fields: BTreeSet<String> = vars
        .iter()
        .filter_map(|v| v.name.strip_prefix(&prefix).map(ToString::to_string))
        .collect();
    if fields.is_empty() {
        return expr.clone();
    }
    qualify_scope_rec(expr, lock, &fields)
}

fn qualify_scope_rec(expr: &CoreExpr, lock: &str, fields: &BTreeSet<String>) -> CoreExpr {
    match expr {
        CoreExpr::Ident(n) if fields.contains(n) => CoreExpr::Field {
            base: Box::new(CoreExpr::Ident(lock.to_string())),
            field: n.clone(),
        },
        CoreExpr::Unary { op, operand } => CoreExpr::Unary {
            op: *op,
            operand: Box::new(qualify_scope_rec(operand, lock, fields)),
        },
        CoreExpr::Binary { op, lhs, rhs } => CoreExpr::Binary {
            op: *op,
            lhs: Box::new(qualify_scope_rec(lhs, lock, fields)),
            rhs: Box::new(qualify_scope_rec(rhs, lock, fields)),
        },
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => CoreExpr::If {
            cond: Box::new(qualify_scope_rec(cond, lock, fields)),
            then_br: Box::new(qualify_scope_rec(then_br, lock, fields)),
            else_br: Box::new(qualify_scope_rec(else_br, lock, fields)),
        },
        CoreExpr::Builtin { func, args } => CoreExpr::Builtin {
            func: *func,
            args: args
                .iter()
                .map(|a| qualify_scope_rec(a, lock, fields))
                .collect(),
        },
        CoreExpr::StructLit { fields: sf } => CoreExpr::StructLit {
            fields: sf
                .iter()
                .map(|(k, v)| (k.clone(), qualify_scope_rec(v, lock, fields)))
                .collect(),
        },
        other => other.clone(),
    }
}

fn push_fairness_exprs(f: &FairnessSpec, out: &mut Vec<CoreExpr>) {
    match f {
        FairnessSpec::Weak(e) => out.push(e.clone()),
        FairnessSpec::Strong { enabled, taken } => {
            out.push(enabled.clone());
            out.push(taken.clone());
        }
    }
}

/// Compute extra POR-visible transition indices required to soundly preserve
/// all obligations inside `blocks` under Ample-Set Partial-Order Reduction.
///
/// Returns `None` when any obligation cannot be soundly preserved by stuttering
/// POR (branching-time CTL, LTL with `X` next-step operator, or opaque builtin
/// arguments), signaling callers to fall back to full exploration.
pub fn concir_por_visible_for_blocks(
    net: &PnModule,
    blocks: &[VerifyBlock],
) -> Option<BTreeSet<usize>> {
    let (concir, _) = ConcirNet::from_pn_module(net);
    let mut exprs = Vec::new();
    let mut watched_milestones = BTreeSet::new();
    let mut watched_resources = BTreeSet::new();
    let mut watched_channels = BTreeSet::new();
    let mut watched_scopes = BTreeSet::new();

    for block in blocks {
        for rule in &block.rules {
            match &rule.kind {
                VerifyRuleKind::Ctl { .. } => return None,
                VerifyRuleKind::Ltl { formula, fairness } => {
                    if formula_uses_next(formula) {
                        return None;
                    }
                    collect_formula_exprs(formula, &mut exprs);
                    for f in fairness {
                        push_fairness_exprs(f, &mut exprs);
                    }
                }
                VerifyRuleKind::Invariant { scope, expr }
                | VerifyRuleKind::Bounds { scope, expr } => {
                    exprs.push(qualify_single_scope(expr, scope, &net.vars));
                    for s in scope {
                        watched_resources.insert(s.clone());
                    }
                }
                VerifyRuleKind::Precedence { effect, cause } => {
                    exprs.push(effect.clone());
                    exprs.push(cause.clone());
                }
                VerifyRuleKind::Response {
                    cause,
                    effect,
                    fairness,
                } => {
                    exprs.push(cause.clone());
                    exprs.push(effect.clone());
                    if let Some(f) = fairness {
                        push_fairness_exprs(f, &mut exprs);
                    }
                }
                VerifyRuleKind::BeforeCompletion {
                    witness,
                    completion,
                    ..
                } => {
                    exprs.push(witness.clone());
                    exprs.push(completion.clone());
                }
                VerifyRuleKind::Reachable { goals } => {
                    exprs.extend(goals.iter().cloned());
                }
                VerifyRuleKind::Completes { targets } => {
                    for t in targets {
                        watched_scopes.insert(t.join("::"));
                    }
                }
                VerifyRuleKind::DeadlockFree
                | VerifyRuleKind::Order { .. }
                | VerifyRuleKind::Conserves { .. }
                | VerifyRuleKind::Monotonic { .. } => {}
            }
        }
    }

    let mut watched_vars = BTreeSet::new();
    let mut opaque_builtin = false;
    for expr in &exprs {
        let mut keys = Vec::new();
        collect_expr_var_keys(expr, &mut keys);
        watched_vars.extend(keys);
        collect_builtin_reads(
            expr,
            &mut watched_milestones,
            &mut watched_resources,
            &mut watched_channels,
            &mut watched_scopes,
            &mut opaque_builtin,
        );
    }
    if opaque_builtin {
        return None;
    }

    let mut extra_visible = concir_visible_for_vars(&concir, &watched_vars);
    for t in &concir.net.transitions {
        if let ActionLabel::Milestone(ref ms) = t.label.action
            && watched_milestones.contains(ms)
        {
            extra_visible.insert(t.id.index());
        }
        for arc in concir.net.arcs_for(t.id) {
            let mut mutated_places = Vec::new();
            match arc.direction {
                UnipnArcDir::Input | UnipnArcDir::Output | UnipnArcDir::Reset => {
                    mutated_places.push(arc.place);
                }
                UnipnArcDir::Broadcast { to } => {
                    mutated_places.push(arc.place);
                    mutated_places.push(to);
                }
                UnipnArcDir::Read | UnipnArcDir::Inhibitor => {}
            }
            for pid in mutated_places {
                if let Some(place) = concir.net.place(pid) {
                    if matches!(place.label.role, PlaceRole::Mutex | PlaceRole::RwLock)
                        && watched_resources.contains(&place.name)
                    {
                        extra_visible.insert(t.id.index());
                    }
                    if place.label.role == PlaceRole::Channel
                        && watched_channels.contains(&place.name)
                    {
                        extra_visible.insert(t.id.index());
                    }
                    if let Some(scope) = &place.label.scope
                        && watched_scopes.contains(scope)
                    {
                        extra_visible.insert(t.id.index());
                    }
                }
            }
        }
    }
    Some(extra_visible)
}

/// Explore a [`PnModule`] using UniPN's schema-generic [`PorExplorer`] with
/// combined 6-arc, data-variable, and builtin-observation independence.
pub fn explore_pn_with_por(
    net: &PnModule,
    bounds: ExplorationBounds,
    preservation: PorPreservation,
    extra_visible: &BTreeSet<usize>,
) -> ExploredGraph {
    let (concir, _) = ConcirNet::from_pn_module(net);
    let mut boundary = concir.envelope.soundness_boundary.clone();
    if concir.profiles.contains(&Profile::Time)
        || concir.net.transitions.iter().any(|t| t.timing.is_some())
    {
        boundary.push_reason(
            "unmodeled_time_window",
            "explore_pn_with_por ignores Profile::Time firing intervals; use analyze_timed_state_classes for dense-time verification",
            Location::Unknown,
        );
    }
    let visible = concir_visible_transitions(&concir, extra_visible);
    let indep = UnionIndependence(
        StructuralArcIndependence::from_net(&concir.net, visible.clone()),
        UnionIndependence(
            DataVarIndependence::<String>::from_net(&concir.net, visible),
            ConcirBuiltinIndependence::from_concir_net(&concir),
        ),
    );
    let explorer = PorExplorer::new(
        AnalysisConfig {
            strategy: SearchStrategy::Bfs,
            max_states: bounds.max_states,
        },
        preservation,
        IndependenceAmpleSelector::new(indep),
    );
    let sys = ConcirTransitionSystem::new(&concir);
    let rg = explorer
        .explore(&sys, concir.initial_pn_state())
        .expect("PorExplorer is infallible");

    for fault in sys.take_faults() {
        match fault {
            ConcirStepEvent::EvalFault { loc, message, .. } => {
                boundary.push_reason("eval_error", message, loc);
            }
            ConcirStepEvent::DomainOverflow { loc, message, .. } => {
                boundary.push_reason("domain_overflow", message, loc);
            }
        }
    }
    if rg.truncated {
        boundary.push_reason(
            "state_space_truncated",
            format!("POR exploration truncated at max_states={}", bounds.max_states),
            Location::Unknown,
        );
    }

    let n = rg.states.len();
    let mut edges = Vec::with_capacity(rg.edges.len());
    let mut out_edges = vec![Vec::new(); n];
    let mut in_edges = vec![Vec::new(); n];
    let mut reachable_milestones = BTreeSet::new();
    let mut witness_state_for_ms: BTreeMap<String, (usize, usize)> = BTreeMap::new();

    for (eidx, &(from, to, tid)) in rg.edges.iter().enumerate() {
        let ti = tid.index();
        edges.push(PnEdge {
            from,
            to,
            transition: ti,
        });
        out_edges[from].push(eidx);
        in_edges[to].push(eidx);
        if let Some(tr) = net.transitions.get(ti)
            && let ActionLabel::Milestone(ref ms) = tr.label
        {
            reachable_milestones.insert(ms.clone());
            witness_state_for_ms.entry(ms.clone()).or_insert((from, ti));
        }
    }

    // Reconstruct shortest BFS parent pointers directly from the explored graph edges.
    let mut parent: Vec<Option<(usize, usize)>> = vec![None; n];
    if n > 0 && rg.initial < n {
        let mut seen = vec![false; n];
        let mut q = VecDeque::new();
        seen[rg.initial] = true;
        q.push_back(rg.initial);
        while let Some(u) = q.pop_front() {
            for &eidx in &out_edges[u] {
                let e = &edges[eidx];
                if !seen[e.to] {
                    seen[e.to] = true;
                    parent[e.to] = Some((u, e.transition));
                    q.push_back(e.to);
                }
            }
        }
    }

    let mut deadlock_states = Vec::new();
    let mut terminal_states = Vec::new();
    for &sidx in &rg.blocked {
        if let Some(st) = rg.states.get(sidx) {
            if state_has_active_control(net, st) {
                deadlock_states.push(sidx);
            } else {
                terminal_states.push(sidx);
            }
        }
    }

    let mut truncated_states = rg.truncated_frontier.clone();
    truncated_states.sort_unstable();
    truncated_states.dedup();

    let witness_animations = witness_state_for_ms
        .into_iter()
        .filter_map(|(ms, (from_s, last_ti))| {
            let last_tr = net.transitions.get(last_ti)?;
            let mut steps = vec![make_witness_step(last_tr)];
            let mut cur = from_s;
            while let Some((prev, tr_i)) = parent.get(cur).copied().flatten() {
                if let Some(tr) = net.transitions.get(tr_i) {
                    steps.push(make_witness_step(tr));
                }
                cur = prev;
            }
            steps.reverse();
            Some(WitnessAnimation {
                milestone: ms,
                steps,
            })
        })
        .collect();

    ExploredGraph {
        states: rg.states,
        edges,
        out_edges,
        in_edges,
        parent,
        blocked_states: rg.blocked,
        deadlock_states,
        terminal_states,
        truncated: rg.truncated,
        truncated_states,
        boundary,
        reachable_milestones,
        witness_animations,
    }
}

/// Build a conservative [`PreservedSet`] protecting all non-`Control` places,
/// observable transitions, guarded/updating/timed transitions, and caller extras.
pub fn concir_preserved_set(
    concir: &ConcirNet,
    extra_places: &BTreeSet<PlaceId>,
    extra_transitions: &BTreeSet<TransitionId>,
) -> PreservedSet {
    let mut preserved = PreservedSet::new();
    for p in &concir.net.places {
        if p.label.role != PlaceRole::Control || extra_places.contains(&p.id) {
            preserved.preserve_place(p.id);
        }
    }
    for &pid in extra_places {
        preserved.preserve_place(pid);
    }
    let def_guard = ConcirGuard::default();
    let def_update = ConcirUpdate::default();
    for t in &concir.net.transitions {
        if !t.label.is_silent()
            || t.guard != def_guard
            || t.update != def_update
            || t.timing.is_some()
            || extra_transitions.contains(&t.id)
        {
            preserved.preserve_transition(t.id);
        }
    }
    for &tid in extra_transitions {
        preserved.preserve_transition(tid);
    }
    preserved
}

/// Reduce a [`ConcirNet`] using UniPN's schema-generic
/// [`NetReductionPipeline<ConcirNetSchema>`] and
/// [`DuplicateSilentNetTransitionRule`].
pub fn reduce_concir_net(
    concir: &ConcirNet,
    extra_places: &BTreeSet<PlaceId>,
    extra_transitions: &BTreeSet<TransitionId>,
) -> (ConcirNet, ReductionOutput<ConcirNetSchema>) {
    let preserved = concir_preserved_set(concir, extra_places, extra_transitions);
    let mut pipeline: NetReductionPipeline<ConcirNetSchema> = NetReductionPipeline::new();
    pipeline.add_rule(Box::new(DuplicateSilentNetTransitionRule));
    let out = concir.net.reduce_with(&concir.initial, &pipeline, &preserved);
    let reduced = ConcirNet {
        name: concir.name.clone(),
        net: out.net.clone(),
        initial: out.initial.clone(),
        profiles: concir.profiles.clone(),
        vars: concir.vars.clone(),
        declared_milestones: concir.declared_milestones.clone(),
        envelope: concir.envelope.clone(),
        build_degradations: concir.build_degradations.clone(),
    };
    (reduced, out)
}
