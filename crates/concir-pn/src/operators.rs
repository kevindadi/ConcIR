//! Layered model-checking operators backed by `unipn`:
//! - Structural P- and T-semiflow invariants and conflict pairs
//!   ([`analyze_structural_invariants`]).
//! - Dense-time DBM state-class reachability ([`analyze_timed_state_classes`]).
//! - Uniform [`PnBackend`] execution with [`IdMap`]-to-[`Location`] witness
//!   resolution ([`run_pn_backend`], [`resolve_backend_witness`]).

use std::collections::{BTreeMap, BTreeSet};

use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::verdict::{
    ApproximationKind, DegradationReport, PropertyPolarity, SoundnessBoundary, Verdict,
};
use serde::{Deserialize, Serialize};
use unipn::analysis::invariants::{
    p_semiflows, t_semiflows, FarkasLimits, InvariantStatus,
};
use unipn::analysis::tpn::{state_class_graph, TpnSemantics};
use unipn::analysis::{conflict_sets, find_deadlocks, AnalysisConfig, SearchStrategy};
use unipn::{
    BackendResult, BackendVerdict, CapacityPolicy, IdMap, Marking, PlaceId, PnBackend, ProfileFlag,
    QuerySpec, TransitionId,
};

use crate::model::{PlaceRole, PnModule};
use crate::universal::{
    merge_unipn_degradations, to_universal_model, UniversalProvenance,
};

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
/// conflict pairs for `net` using Farkas elimination with explicit row limit `max_rows`.
pub fn analyze_structural_invariants(net: &PnModule, max_rows: usize) -> StructuralInvariantReport {
    let (model, prov) = to_universal_model(net);
    let mut boundary = net.envelope.soundness_boundary.clone();
    let mut degradations = DegradationReport::empty();
    merge_unipn_degradations(&mut degradations, &model.degradations, Location::Unknown);

    if model.profiles.contains(ProfileFlag::Parametric) {
        boundary.push_reason(
            "uninstantiated_parameters",
            "model contains uninstantiated symbolic parameters",
            Location::Unknown,
        );
        degradations.push(
            "analyze_structural_invariants",
            ApproximationKind::Incomplete,
            "symbolic parameters prevent exact initial marking evaluation",
            Location::Unknown,
        );
    }

    if model.profiles.contains(ProfileFlag::Data)
        || model.profiles.contains(ProfileFlag::Color)
        || model.profiles.contains(ProfileFlag::Time)
        || model.profiles.contains(ProfileFlag::ArcTime)
        || model.profiles.contains(ProfileFlag::Stochastic)
        || model.profiles.contains(ProfileFlag::Priority)
    {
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

    match p_semiflows(&model.net, limits) {
        Ok(flows) => {
            for flow in flows {
                let initial_sum = flow.weighted_sum(&model.initial);
                let (status, holds_structurally) = match model.p_invariant_status(&flow) {
                    InvariantStatus::Holds => ("holds".to_string(), true),
                    InvariantStatus::CapacityUnproven(places) => {
                        let all_reject = places.iter().all(|&pid| {
                            model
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

    match t_semiflows(&model.net, limits) {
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

    let conflict_pairs = conflict_sets(&model.net)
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

/// Explore the dense-time Merlin-Farber state-class graph (DBM) for `net` and check
/// deadlock freedom under explicit soundness guards.
pub fn analyze_timed_state_classes(net: &PnModule, max_states: usize) -> TimedAnalysisReport {
    let (model, prov) = to_universal_model(net);
    let (timed_model, tpn_deg) = model.to_timed_skeleton();
    let mut boundary = net.envelope.soundness_boundary.clone();
    let mut degradations = DegradationReport::empty();
    merge_unipn_degradations(&mut degradations, &tpn_deg, Location::Unknown);

    let Some(initial_marking) = timed_model.initial_count_marking() else {
        boundary.push_reason(
            "uninstantiated_parameters",
            "timed model contains symbolic initial marking",
            Location::Unknown,
        );
        degradations.push(
            "analyze_timed_state_classes",
            ApproximationKind::Incomplete,
            "symbolic initial marking cannot enter dense-time DBM state-class graph",
            Location::Unknown,
        );
        let verdict = Verdict::unknown(
            boundary.clone(),
            "symbolic initial marking prevented dense-time analysis",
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
    };

    let config = AnalysisConfig {
        strategy: SearchStrategy::Bfs,
        max_states,
    };
    let scg = match state_class_graph(
        &timed_model.net,
        initial_marking,
        TpnSemantics::default(),
        &config,
    ) {
        Ok(graph) => graph,
        Err(err) => {
            boundary.push_reason(
                "dbm_clock_overflow",
                format!("state-class DBM overflow: {err:?}"),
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

    if scg.truncated {
        boundary.push_reason(
            "state_space_truncated",
            format!("timed state-class graph truncated at max_states={max_states}"),
            Location::Unknown,
        );
    }

    let distinct: BTreeSet<Marking> = scg.states.iter().map(|sc| sc.marking.clone()).collect();
    let deadlocks = find_deadlocks(&scg, |sc| {
        net.places.iter().enumerate().any(|(idx, p)| {
            matches!(
                p.role,
                crate::model::PlaceRole::Control
                    | crate::model::PlaceRole::Wait
                    | crate::model::PlaceRole::Reacquire
            ) && model
                .net
                .places
                .get(idx)
                .is_some_and(|up| sc.marking.tokens(up.id) > 0)
        })
    });
    let approx = degradations.overall_approx();
    let exact_or_ext = matches!(approx, ApproximationKind::Exact | ApproximationKind::Extension);

    let (verdict, witness) = if exact_or_ext {
        if let Some(&first_dead) = deadlocks.first() {
            let trace = resolve_transition_trace(scg.trace_to(first_dead), &prov);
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

/// Verify `query` against `net` using any `unipn` [`PnBackend`] and resolve
/// any returned counterexample back to ConcIR provenance.
pub fn run_pn_backend<B: PnBackend>(
    net: &PnModule,
    backend: &B,
    query: &QuerySpec,
) -> ResolvedBackendReport {
    let (model, prov) = to_universal_model(net);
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
            let v = if !net.envelope.soundness_boundary.complete {
                Verdict::unknown(
                    net.envelope.soundness_boundary.clone(),
                    "model soundness boundary is incomplete",
                )
            } else if !sound_approx {
                let mut bnd = net.envelope.soundness_boundary.clone();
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
            Verdict::unknown(net.envelope.soundness_boundary.clone(), result.summary.clone()),
        ),
        BackendVerdict::Unsupported => (
            "unsupported",
            Verdict::unknown(net.envelope.soundness_boundary.clone(), result.summary.clone()),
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
