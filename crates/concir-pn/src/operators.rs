//! Layered model-checking operators backed by `unipn`:
//! - Structural P- and T-semiflow invariants and conflict pairs
//!   ([`analyze_structural_invariants`]).
//! - Dense-time DBM state-class reachability ([`analyze_timed_state_classes`]).
//! - Uniform [`PnBackend`] execution with [`IdMap`]-to-[`Location`] witness
//!   resolution ([`run_pn_backend`], [`resolve_backend_witness`]).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::verdict::{
    ApproximationKind, DegradationReport, PropertyPolarity, SoundnessBoundary, Verdict,
};
use serde::{Deserialize, Serialize};
use unipn::analysis::invariants::{
    p_invariant_status, p_semiflows, t_semiflows, FarkasLimits, InvariantStatus,
};
use unipn::analysis::tpn::{
    NewlyEnabled, StateClassSpace, TimedHigherOrderError, TimedHigherOrderSpace, TpnSemantics,
};
use unipn::analysis::{
    conflict_sets, explore_ts, find_deadlocks_in, ActionTransition, AnalysisConfig,
    ObservableTransitionSystem, SearchStrategy, StateGraph, StepDiagnostic, StepObserver,
    TransitionSystem,
};
use unipn::{
    BackendResult, BackendVerdict, BuiltinHigherOrderBackend, CapacityPolicy, DataVal,
    DomainOverflowPolicy, HigherOrderConfig, HigherOrderError, IdMap, Marking, PlaceId, PnBackend,
    ProfileFlag, QuerySpec, TransitionId, UniversalModel,
};

use crate::model::{PlaceRole, PnModule, Profile};
use crate::schema::ConcirNet;
use crate::universal::{merge_unipn_degradations, UniversalProvenance};

/// One minimal-support P-semiflow over place names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PSemiflowReport {
    pub terms: Vec<(String, u64)>,
    pub initial_sum: Option<u128>,
    pub status: String,
    pub holds_structurally: bool,
}

/// One minimal-support T-semiflow over transition names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TSemiflowReport {
    pub terms: Vec<(String, u64)>,
}

/// Result of structural incidence-matrix analysis via `unipn::analysis::invariants`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuralInvariantReport {
    pub complete: bool,
    pub boundary: SoundnessBoundary,
    pub degradations: DegradationReport,
    pub p_semiflows: Vec<PSemiflowReport>,
    pub t_semiflows: Vec<TSemiflowReport>,
    pub place_upper_bounds: BTreeMap<String, u128>,
    pub conflict_pairs: Vec<(String, String)>,
}

/// One witness step mapped back to ConcIR transition metadata and source [`Location`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedWitnessStep {
    pub external_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_id: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<ActionLabel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay: Option<String>,
    #[serde(default)]
    pub loc: Location,
}

/// Result of dense-time state-class graph analysis via `unipn::analysis::tpn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedAnalysisReport {
    pub verdict: Verdict,
    pub complete: bool,
    pub state_classes: usize,
    pub distinct_markings: usize,
    pub deadlock_classes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness: Vec<ResolvedWitnessStep>,
    pub boundary: SoundnessBoundary,
    pub degradations: DegradationReport,
}

/// Result of invoking a [`PnBackend`] with witness steps resolved to ConcIR provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedBackendReport {
    pub backend: String,
    pub verdict: Verdict,
    pub raw_verdict: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness: Vec<ResolvedWitnessStep>,
    pub degradations: DegradationReport,
}

/// Compute minimal-support P-/T-semiflows, proven place upper bounds, and structural
/// conflict pairs directly on `Net<ConcirNetSchema>` using Farkas elimination
/// with explicit row limit `max_rows`.
pub fn analyze_structural_invariants(net: &PnModule, max_rows: usize) -> StructuralInvariantReport {
    let (concir, prov) = ConcirNet::from_pn_module(net);
    let mut boundary = concir.envelope.soundness_boundary.clone();
    let mut degradations = concir.envelope.degradations.clone();
    merge_unipn_degradations(&mut degradations, &concir.build_degradations, Location::Unknown);

    let has_higher_order_or_time = concir.profiles.contains(&Profile::Data)
        || concir.profiles.contains(&Profile::Color)
        || concir.profiles.contains(&Profile::Time)
        || !concir.vars.is_empty()
        || concir
            .net
            .transitions
            .iter()
            .any(|t| t.guard.expr.is_some() || !t.update.updates.is_empty() || t.timing.is_some());
    if has_higher_order_or_time {
        degradations.push(
            "analyze_structural_invariants",
            ApproximationKind::OverApprox,
            "incidence matrix erases data, color, timing, stochastic, and priority constraints while preserving P-invariant soundness",
            Location::Unknown,
        );
    }

    let limits = FarkasLimits { max_rows };
    let mut p_reports = Vec::new();
    let mut t_reports = Vec::new();
    let mut place_upper_bounds: BTreeMap<String, u128> = BTreeMap::new();

    match p_semiflows(&concir.net, limits) {
        Ok(flows) => {
            for flow in flows {
                let initial_sum = flow.weighted_sum(&concir.initial);
                let (status, holds_structurally) =
                    match p_invariant_status(&concir.net, &flow, &concir.initial) {
                        InvariantStatus::Holds => ("holds".to_string(), true),
                        InvariantStatus::CapacityUnproven(places) => {
                            let all_reject = places.iter().all(|&pid| {
                                concir
                                    .net
                                    .place(pid)
                                    .is_some_and(|p| p.capacity.policy == CapacityPolicy::Reject)
                            });
                            if all_reject {
                                ("holds_under_reject_capacity".to_string(), true)
                            } else {
                                ("capacity_unproven".to_string(), false)
                            }
                        }
                        InvariantStatus::ResetInSupport(_) => ("reset_in_support".to_string(), false),
                        InvariantStatus::NonUniformArcInSupport(_) => {
                            ("non_uniform_arc_in_support".to_string(), false)
                        }
                    };

                let terms: Vec<(String, u64)> = flow
                    .iter()
                    .map(|&(pid, coeff)| {
                        let name = prov
                            .place_name(pid)
                            .map(ToString::to_string)
                            .unwrap_or_else(|| format!("p{}", pid.index()));
                        if holds_structurally
                            && let Some(sum) = initial_sum
                            && coeff > 0
                        {
                            let bound = sum / u128::from(coeff);
                            place_upper_bounds
                                .entry(name.clone())
                                .and_modify(|cur| *cur = (*cur).min(bound))
                                .or_insert(bound);
                        }
                        (name, coeff)
                    })
                    .collect();

                p_reports.push(PSemiflowReport {
                    terms,
                    initial_sum,
                    status,
                    holds_structurally,
                });
            }
        }
        Err(err) => {
            boundary.push_reason(
                "semiflow_limit_exceeded",
                format!("P-semiflow computation failed: {err}"),
                Location::Unknown,
            );
        }
    }

    match t_semiflows(&concir.net, limits) {
        Ok(flows) => {
            for flow in flows {
                let terms = flow
                    .iter()
                    .map(|&(tid, coeff)| {
                        let name = prov
                            .transition_name(tid)
                            .map(ToString::to_string)
                            .unwrap_or_else(|| format!("t{}", tid.index()));
                        (name, coeff)
                    })
                    .collect();
                t_reports.push(TSemiflowReport { terms });
            }
        }
        Err(err) => {
            boundary.push_reason(
                "semiflow_limit_exceeded",
                format!("T-semiflow computation failed: {err}"),
                Location::Unknown,
            );
        }
    }

    let conflict_pairs = conflict_sets(&concir.net)
        .into_iter()
        .map(|(a, b)| {
            let na = prov
                .transition_name(a)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("t{}", a.index()));
            let nb = prov
                .transition_name(b)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("t{}", b.index()));
            (na, nb)
        })
        .collect();

    StructuralInvariantReport {
        complete: boundary.complete,
        boundary,
        degradations,
        p_semiflows: p_reports,
        t_semiflows: t_reports,
        place_upper_bounds,
        conflict_pairs,
    }
}

fn check_unlifted_data_semantics(
    concir: &ConcirNet,
    model: &UniversalModel,
    pass: &str,
    boundary: &mut SoundnessBoundary,
    degradations: &mut DegradationReport,
) -> bool {
    let mut unlifted = false;
    for t in &concir.net.transitions {
        let ti = t.id.index();
        if t.guard.expr.is_some()
            && model.net.transitions.get(ti).is_some_and(|mt| mt.guard.is_none())
        {
            unlifted = true;
            let msg = format!(
                "transition '{}' guard cannot be lifted exactly into UniPN BoolExpr",
                t.name
            );
            boundary.push_reason("unlifted_guard_expr", msg.clone(), t.label.loc.clone());
            degradations.push(pass, ApproximationKind::Incomplete, msg, t.label.loc.clone());
        }
        if !t.update.updates.is_empty()
            && model
                .net
                .transitions
                .get(ti)
                .is_some_and(|mt| mt.update.is_none())
        {
            unlifted = true;
            let msg = format!(
                "transition '{}' updates cannot be lifted exactly into UniPN VarUpdate",
                t.name
            );
            boundary.push_reason("unlifted_update_expr", msg.clone(), t.label.loc.clone());
            degradations.push(pass, ApproximationKind::Incomplete, msg, t.label.loc.clone());
        }
    }
    unlifted
}

struct TimedOverflowObserver<'a>(&'a Cell<bool>);

impl StepObserver<StepDiagnostic> for TimedOverflowObserver<'_> {
    fn on_event(&mut self, event: StepDiagnostic) {
        if matches!(event, StepDiagnostic::TimedOverflow { .. }) {
            self.0.set(true);
        }
    }
}

struct ObservedTimedSpace<'a, TS> {
    inner: &'a TS,
    overflow: Cell<bool>,
}

impl<'a, TS> ObservedTimedSpace<'a, TS> {
    fn new(inner: &'a TS) -> Self {
        Self {
            inner,
            overflow: Cell::new(false),
        }
    }

    fn overflowed(&self) -> bool {
        self.overflow.get()
    }
}

impl<TS: ObservableTransitionSystem<Event = StepDiagnostic>> TransitionSystem
    for ObservedTimedSpace<'_, TS>
{
    type State = TS::State;
    type Action = TS::Action;

    fn enabled_actions(&self, state: &Self::State) -> Vec<Self::Action> {
        self.inner.enabled_actions(state)
    }

    fn fire_action(&self, state: &Self::State, action: &Self::Action) -> Option<Self::State> {
        let mut observer = TimedOverflowObserver(&self.overflow);
        self.inner.fire_observed(state, action, &mut observer)
    }
}

fn data_val_has_unknown(val: &DataVal) -> bool {
    match val {
        DataVal::Unknown => true,
        DataVal::Struct(fields) => fields.values().any(data_val_has_unknown),
        DataVal::Array(items) => items.iter().any(data_val_has_unknown),
        _ => false,
    }
}

fn finalize_timed_report<G, FMark>(
    concir: &ConcirNet,
    prov: &UniversalProvenance,
    scg: &G,
    max_states: usize,
    mut boundary: SoundnessBoundary,
    degradations: DegradationReport,
    marking_of: FMark,
) -> TimedAnalysisReport
where
    G: StateGraph,
    G::Action: ActionTransition,
    FMark: Fn(&G::State) -> Marking<usize>,
{
    if scg.is_truncated() {
        boundary.push_reason(
            "state_space_truncated",
            format!("timed state-class graph truncated at max_states={max_states}"),
            Location::Unknown,
        );
    }

    let mut distinct: BTreeSet<Marking<usize>> = BTreeSet::new();
    for s in 0..scg.state_count() {
        if let Some(sc) = scg.state(s) {
            distinct.insert(marking_of(sc));
        }
    }

    let deadlocks = find_deadlocks_in(scg, |sc| {
        let m = marking_of(sc);
        concir.net.places.iter().any(|p| {
            matches!(
                p.label.role,
                PlaceRole::Control | PlaceRole::Wait | PlaceRole::Reacquire
            ) && m.tokens(p.id) > 0
        })
    });
    let approx = degradations.overall_approx();
    let exact_or_ext = matches!(approx, ApproximationKind::Exact | ApproximationKind::Extension);

    let (verdict, witness) = if exact_or_ext {
        if let Some(&first_dead) = deadlocks.first() {
            let trace_ids: Vec<TransitionId> = scg
                .trace_to(first_dead)
                .into_iter()
                .map(|a| a.transition_id())
                .collect();
            let trace = resolve_transition_trace(trace_ids, prov);
            let loc = trace
                .last()
                .map(|s| s.loc.clone())
                .unwrap_or(Location::Unknown);
            (
                Verdict::fail(
                    format!(
                        "timed state-class graph found {} deadlock class(es)",
                        deadlocks.len()
                    ),
                    loc,
                ),
                trace,
            )
        } else {
            (
                Verdict::sound_pass(&boundary, approx, PropertyPolarity::Safety),
                Vec::new(),
            )
        }
    } else {
        (
            Verdict::unknown(
                boundary.clone(),
                "timed deadlock check is inconclusive under non-exact abstraction",
            ),
            Vec::new(),
        )
    };

    TimedAnalysisReport {
        verdict,
        complete: boundary.complete,
        state_classes: scg.state_count(),
        distinct_markings: distinct.len(),
        deadlock_classes: deadlocks.len(),
        witness,
        boundary,
        degradations,
    }
}

/// Explore the pure dense-time Merlin-Farber state-class graph (DBM) directly
/// on [`crate::schema::ConcirTimedSchema`] (no `UniversalModel` conversion) and
/// check deadlock freedom under explicit soundness guards.
///
/// State-class graphs preserve reachability, deadlocks, and linear-time safety
/// / LTL-X properties; they must never be used to evaluate branching-time CTL.
pub fn analyze_timed_state_classes(net: &PnModule, max_states: usize) -> TimedAnalysisReport {
    let (concir, prov) = ConcirNet::from_pn_module(net);
    let (timed_net, mut degradations) = concir.to_timed_schema();
    let mut boundary = concir.envelope.soundness_boundary.clone();

    let config = AnalysisConfig {
        strategy: SearchStrategy::Bfs,
        max_states,
    };
    let space = StateClassSpace::new(&timed_net, TpnSemantics::default());
    let initial = match space.initial_class(&concir.initial) {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("state-class DBM overflow: {err:?}");
            boundary.push_reason("dbm_clock_overflow", msg.clone(), Location::Unknown);
            degradations.push(
                "analyze_timed_state_classes",
                ApproximationKind::Incomplete,
                msg,
                Location::Unknown,
            );
            let verdict = Verdict::unknown(
                boundary.clone(),
                "state-class DBM clock overflow prevented timed analysis",
            );
            return TimedAnalysisReport {
                verdict,
                complete: false,
                state_classes: 0,
                distinct_markings: 0,
                deadlock_classes: 0,
                witness: Vec::new(),
                boundary,
                degradations,
            };
        }
    };

    let observed = ObservedTimedSpace::new(&space);
    let scg = explore_ts(&observed, initial, &config);
    if observed.overflowed() {
        let msg = "state-class DBM clock overflow occurred during exploration";
        boundary.push_reason("dbm_clock_overflow", msg, Location::Unknown);
        degradations.push(
            "analyze_timed_state_classes",
            ApproximationKind::Incomplete,
            msg,
            Location::Unknown,
        );
    }

    finalize_timed_report(
        &concir,
        &prov,
        &scg,
        max_states,
        boundary,
        degradations,
        |sc| sc.marking.clone(),
    )
}

/// Explore the joint dense-time DBM + higher-order (DPN / data-guard) state-class
/// graph via UniPN's [`TimedHigherOrderSpace`].
///
/// Any transition carrying a `CoreExpr` guard or update that cannot be lifted
/// exactly returns `Verdict::Unknown` with `ApproximationKind::Incomplete` rather
/// than silently relaxing data semantics. As with all state-class graphs, this
/// preserves reachability, deadlocks, and linear-time safety / LTL-X only —
/// never branching-time CTL.
pub fn analyze_timed_higher_order(net: &PnModule, max_states: usize) -> TimedAnalysisReport {
    let (concir, prov) = ConcirNet::from_pn_module(net);
    let model = concir.to_universal_model();
    let mut boundary = concir.envelope.soundness_boundary.clone();
    let mut degradations = DegradationReport::empty();
    merge_unipn_degradations(&mut degradations, &model.degradations, Location::Unknown);

    if check_unlifted_data_semantics(
        &concir,
        &model,
        "analyze_timed_higher_order",
        &mut boundary,
        &mut degradations,
    ) {
        let verdict = Verdict::unknown(
            boundary.clone(),
            "unsupported CoreExpr guard or update prevented exact timed higher-order analysis",
        );
        return TimedAnalysisReport {
            verdict,
            complete: false,
            state_classes: 0,
            distinct_markings: 0,
            deadlock_classes: 0,
            witness: Vec::new(),
            boundary,
            degradations,
        };
    }

    let ho_config = HigherOrderConfig {
        domain_policy: DomainOverflowPolicy::Unknown,
        ..HigherOrderConfig::default()
    };
    let space = match TimedHigherOrderSpace::new(
        &model,
        ho_config,
        NewlyEnabled::Atomic,
    ) {
        Ok(s) => s,
        Err(err) => {
            let code = match &err {
                HigherOrderError::UninstantiatedParameters => "uninstantiated_parameters",
                HigherOrderError::OpaqueExpression { .. } => "opaque_expression",
                HigherOrderError::InvalidModel(_) => "invalid_model",
            };
            let msg = err.to_string();
            boundary.push_reason(code, msg.clone(), Location::Unknown);
            degradations.push(
                "analyze_timed_higher_order",
                ApproximationKind::Incomplete,
                msg.clone(),
                Location::Unknown,
            );
            return TimedAnalysisReport {
                verdict: Verdict::unknown(boundary.clone(), msg),
                complete: false,
                state_classes: 0,
                distinct_markings: 0,
                deadlock_classes: 0,
                witness: Vec::new(),
                boundary,
                degradations,
            };
        }
    };

    let initial = match space.initial_class() {
        Ok(c) => c,
        Err(err) => {
            let code = match &err {
                TimedHigherOrderError::Overflow(_) => "dbm_clock_overflow",
                TimedHigherOrderError::HigherOrder(HigherOrderError::UninstantiatedParameters) => {
                    "uninstantiated_parameters"
                }
                TimedHigherOrderError::HigherOrder(HigherOrderError::OpaqueExpression { .. }) => {
                    "opaque_expression"
                }
                TimedHigherOrderError::HigherOrder(HigherOrderError::InvalidModel(_)) => {
                    "invalid_model"
                }
            };
            let msg = err.to_string();
            boundary.push_reason(code, msg.clone(), Location::Unknown);
            degradations.push(
                "analyze_timed_higher_order",
                ApproximationKind::Incomplete,
                msg.clone(),
                Location::Unknown,
            );
            return TimedAnalysisReport {
                verdict: Verdict::unknown(boundary.clone(), msg),
                complete: false,
                state_classes: 0,
                distinct_markings: 0,
                deadlock_classes: 0,
                witness: Vec::new(),
                boundary,
                degradations,
            };
        }
    };

    let config = AnalysisConfig {
        strategy: SearchStrategy::Bfs,
        max_states,
    };
    let observed = ObservedTimedSpace::new(&space);
    let scg = explore_ts(&observed, initial, &config);
    if observed.overflowed() {
        let msg = "state-class DBM clock overflow occurred during exploration";
        boundary.push_reason("dbm_clock_overflow", msg, Location::Unknown);
        degradations.push(
            "analyze_timed_higher_order",
            ApproximationKind::Incomplete,
            msg,
            Location::Unknown,
        );
    }
    let diag = space.diagnostics();
    if diag.binding_cap_hit {
        boundary.push_reason(
            "binding_cap_hit",
            "higher-order binding enumeration exceeded max_bindings_per_transition",
            Location::Unknown,
        );
        degradations.push(
            "analyze_timed_higher_order",
            ApproximationKind::UnderApprox,
            "higher-order binding enumeration exceeded max_bindings_per_transition",
            Location::Unknown,
        );
    }
    if diag.unknown_guard_admitted {
        boundary.push_reason(
            "unknown_guard_admitted",
            "a transition fired while its guard evaluated to Unknown",
            Location::Unknown,
        );
        degradations.push(
            "analyze_timed_higher_order",
            ApproximationKind::OverApprox,
            "a transition fired while its guard evaluated to Unknown",
            Location::Unknown,
        );
    }
    if diag.domain_widened_to_unknown {
        boundary.push_reason(
            "domain_widened_to_unknown",
            "an out-of-domain update widened a variable to Unknown",
            Location::Unknown,
        );
        degradations.push(
            "analyze_timed_higher_order",
            ApproximationKind::OverApprox,
            "an out-of-domain update widened a variable to Unknown",
            Location::Unknown,
        );
    }
    if !diag.domain_widened_to_unknown
        && scg
            .states
            .iter()
            .any(|sc| sc.state.vars.values().any(data_val_has_unknown))
    {
        boundary.push_reason(
            "unknown_data_value",
            "a reachable state contains an Unknown data variable value",
            Location::Unknown,
        );
        degradations.push(
            "analyze_timed_higher_order",
            ApproximationKind::Incomplete,
            "a reachable state contains an Unknown data variable value",
            Location::Unknown,
        );
    }

    finalize_timed_report(
        &concir,
        &prov,
        &scg,
        max_states,
        boundary,
        degradations,
        |sc| sc.state.count_marking(),
    )
}

/// Resolve a [`BackendResult`] witness back to ConcIR transition names,
/// [`ActionLabel`]s, and source [`Location`]s using `id_map` and `prov`.
pub fn resolve_backend_witness(
    result: &BackendResult,
    id_map: Option<&IdMap>,
    prov: &UniversalProvenance,
) -> Vec<ResolvedWitnessStep> {
    result
        .witness
        .iter()
        .map(|step| {
            let tid = step
                .transition
                .or_else(|| id_map.and_then(|m| m.transition_id(&step.external_id)));
            let (transition_id, transition_name, label, loc) = match tid {
                Some(id) => (
                    Some(id.index()),
                    prov.transition_name(id).map(ToString::to_string),
                    prov.transition_label(id).cloned(),
                    prov.transition_loc(id),
                ),
                None => (None, None, None, Location::Unknown),
            };
            ResolvedWitnessStep {
                external_id: step.external_id.clone(),
                transition_id,
                transition_name,
                label,
                delay: step.delay.clone(),
                loc,
            }
        })
        .collect()
}

/// Return the `unipn` [`PlaceId`]s where tokens may legally remain at a
/// blocked state under ConcIR concurrency semantics (`ControlEnd`,
/// synchronization resources, and `Data` places), excluding active thread
/// locations (`Control`, `Wait`, `Reacquire`).
pub fn concir_allowed_terminal_places(net: &PnModule) -> BTreeSet<PlaceId> {
    net.places
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            !matches!(
                p.role,
                PlaceRole::Control | PlaceRole::Wait | PlaceRole::Reacquire
            )
        })
        .map(|(idx, _)| PlaceId(idx))
        .collect()
}

/// Build a backend-neutral [`QuerySpec::DeadlockFreedomOutside`] query that
/// enforces ConcIR's active-thread deadlock semantics without embedding any
/// domain place roles inside `unipn`.
pub fn concir_deadlock_query(net: &PnModule) -> QuerySpec {
    QuerySpec::DeadlockFreedomOutside {
        allowed_places: concir_allowed_terminal_places(net),
    }
}

/// Construct ConcIR's default sound [`BuiltinHigherOrderBackend`] with
/// `DomainOverflowPolicy::Unknown` so out-of-domain variable updates never
/// silently disappear as disabled transitions.
pub fn concir_higher_order_backend(max_states: usize) -> BuiltinHigherOrderBackend {
    BuiltinHigherOrderBackend::new(
        AnalysisConfig {
            strategy: SearchStrategy::Bfs,
            max_states,
        },
        HigherOrderConfig {
            domain_policy: DomainOverflowPolicy::Unknown,
            ..HigherOrderConfig::default()
        },
    )
}

/// Verify `query` against `net` using any `unipn` [`PnBackend`] and resolve
/// any returned counterexample back to ConcIR provenance.
pub fn run_pn_backend<B: PnBackend>(
    net: &PnModule,
    backend: &B,
    query: &QuerySpec,
) -> ResolvedBackendReport {
    let (concir, prov) = ConcirNet::from_pn_module(net);
    let model = concir.to_universal_model();
    let mut effective_boundary = concir.envelope.soundness_boundary.clone();

    if backend.supported_profiles().contains(ProfileFlag::Data) {
        let mut pre_deg = DegradationReport::empty();
        merge_unipn_degradations(&mut pre_deg, &model.degradations, Location::Unknown);
        if check_unlifted_data_semantics(
            &concir,
            &model,
            "run_pn_backend",
            &mut effective_boundary,
            &mut pre_deg,
        ) {
            return ResolvedBackendReport {
                backend: backend.backend_id().to_string(),
                verdict: Verdict::unknown(
                    effective_boundary,
                    "unsupported CoreExpr guard or update prevented exact backend verification",
                ),
                raw_verdict: "unknown".to_string(),
                summary: "unsupported CoreExpr guard or update prevented exact backend verification"
                    .to_string(),
                witness: Vec::new(),
                degradations: pre_deg,
            };
        }
    }

    let result = backend.verify(&model, query);
    let witness = resolve_backend_witness(&result, None, &prov);
    let mut degradations = DegradationReport::empty();
    let mut model_deg = DegradationReport::empty();
    merge_unipn_degradations(&mut model_deg, &model.degradations, Location::Unknown);
    let mut res_deg = DegradationReport::empty();
    merge_unipn_degradations(&mut res_deg, &result.degradations, Location::Unknown);
    let res_includes_model = res_deg.entries.len() >= model_deg.entries.len()
        && res_deg.entries[..model_deg.entries.len()] == model_deg.entries[..];
    if !res_includes_model {
        degradations.merge(model_deg);
    }
    degradations.merge(res_deg);
    let approx = degradations.overall_approx();

    let (raw_verdict, verdict) = match result.verdict {
        BackendVerdict::Satisfied => {
            let sound_approx = match query {
                QuerySpec::DeadlockFreedom | QuerySpec::DeadlockFreedomOutside { .. } => {
                    matches!(approx, ApproximationKind::Exact | ApproximationKind::Extension)
                }
                QuerySpec::PlaceBound { .. } => {
                    approx.is_sound_for_pass(PropertyPolarity::Safety)
                }
                QuerySpec::ReachableMarking { .. } | QuerySpec::BoundedReachability { .. } => {
                    matches!(
                        approx,
                        ApproximationKind::Exact
                            | ApproximationKind::Extension
                            | ApproximationKind::UnderApprox
                    )
                }
                QuerySpec::Ctl { .. }
                | QuerySpec::Ltl { .. }
                | QuerySpec::SteadyState { .. }
                | QuerySpec::TransientProb { .. }
                | QuerySpec::ParamSynthesis { .. }
                | QuerySpec::Raw { .. } => {
                    matches!(approx, ApproximationKind::Exact | ApproximationKind::Extension)
                }
            };
            let v = if !effective_boundary.complete {
                Verdict::unknown(
                    effective_boundary.clone(),
                    "model soundness boundary is incomplete",
                )
            } else if !sound_approx {
                let mut bnd = effective_boundary.clone();
                bnd.push_reason(
                    "unsound_approximation",
                    format!("{approx:?} cannot soundly establish {query:?}"),
                    Location::Unknown,
                );
                Verdict::unknown(
                    bnd,
                    format!("{approx:?} cannot soundly establish satisfied verdict"),
                )
            } else {
                Verdict::Pass
            };
            ("satisfied", v)
        }
        BackendVerdict::Violated => {
            let loc = witness
                .last()
                .map(|s| s.loc.clone())
                .unwrap_or(Location::Unknown);
            ("violated", Verdict::fail(result.summary.clone(), loc))
        }
        BackendVerdict::Unknown => (
            "unknown",
            Verdict::unknown(effective_boundary.clone(), result.summary.clone()),
        ),
        BackendVerdict::Unsupported => (
            "unsupported",
            Verdict::unknown(effective_boundary.clone(), result.summary.clone()),
        ),
    };

    ResolvedBackendReport {
        backend: result.backend,
        verdict,
        raw_verdict: raw_verdict.to_string(),
        summary: result.summary,
        witness,
        degradations,
    }
}

fn resolve_transition_trace(
    trace: Vec<TransitionId>,
    prov: &UniversalProvenance,
) -> Vec<ResolvedWitnessStep> {
    trace
        .into_iter()
        .map(|tid| {
            let name = prov
                .transition_name(tid)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("t{}", tid.index()));
            ResolvedWitnessStep {
                external_id: name.clone(),
                transition_id: Some(tid.index()),
                transition_name: Some(name),
                label: prov.transition_label(tid).cloned(),
                delay: None,
                loc: prov.transition_loc(tid),
            }
        })
        .collect()
}
