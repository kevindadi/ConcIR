use std::collections::BTreeSet;

use concir_core::expr::parse_expr;
use concir_core::interfaces::ActionLabel;
use concir_core::loc::{FileId, Location, Span};
use concir_core::verdict::{SoundnessBoundary, Verdict};
use concir_dialects::spec::{TemporalFormula, VerifyBlock, VerifyRule, VerifyRuleKind};
use concir_pn::{
    explore_pn, verify_pn_obligations, verify_pn_obligations_with, ArcDir, ExplorationBounds,
    PlaceRole, PnModule, Profile, RwFootprint,
};
use unipn::analysis::temporal::{
    ActionAtomEvaluator, AtomEvaluator, BuiltinCtlChecker, BuiltinLtlChecker,
    BuiltinPastLtlChecker, CtlChecker, CtlFormula, FairnessConstraint, LtlChecker, LtlFormula,
    PastLtlChecker, PastLtlFormula, TemporalCheckResult, TemporalError,
};
use unipn::analysis::{BidirStateGraph, StateGraph};
use unipn::TransitionId;

fn loc(line: u32) -> Location {
    Location::DslSpan(Span::new(FileId(10), line, 1, line, 20))
}

fn verify_block(rules: Vec<VerifyRule>) -> Vec<VerifyBlock> {
    vec![VerifyBlock {
        name: Some("spec_rules".into()),
        rules,
        loc: loc(1),
    }]
}

#[test]
fn explored_graph_implements_state_graph_and_bidir_and_sorted_truncation_frontier() {
    let mut net = PnModule::new("branching_net", [Profile::Pt]);
    let p_start = net.add_place("start", PlaceRole::Control, Some("w".into()), 1, None, loc(1));
    let p_mid = net.add_place("mid", PlaceRole::Control, Some("w".into()), 0, None, loc(2));
    let p_end = net.add_place("end", PlaceRole::ControlEnd, Some("w".into()), 0, None, loc(3));
    let p_stuck = net.add_place("stuck", PlaceRole::Wait, Some("w".into()), 0, None, loc(4));
    let t_go = net.add_transition(
        "go",
        ActionLabel::Milestone("went".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(5),
    );
    let t_finish = net.add_transition(
        "finish",
        ActionLabel::FnComplete("w".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(6),
    );
    let t_stall = net.add_transition(
        "stall",
        ActionLabel::Tau,
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(7),
    );
    net.add_arc(p_start, t_go, ArcDir::In, 1);
    net.add_arc(p_mid, t_go, ArcDir::Out, 1);
    net.add_arc(p_mid, t_finish, ArcDir::In, 1);
    net.add_arc(p_end, t_finish, ArcDir::Out, 1);
    net.add_arc(p_start, t_stall, ArcDir::In, 1);
    net.add_arc(p_stuck, t_stall, ArcDir::Out, 1);

    let g = explore_pn(&net, ExplorationBounds::default());
    assert_eq!(g.state_count(), 4);
    assert_eq!(g.edge_count(), 3);
    assert_eq!(g.initial_state(), 0);
    assert!(!g.is_truncated());
    assert!(g.truncated_states().is_empty());
    assert!(g.state(0).is_some());
    assert!(g.state(99).is_none());

    let mut fwd = BTreeSet::new();
    for s in 0..g.state_count() {
        g.for_each_out_edge(s, |dst, act| {
            fwd.insert((s, dst, act.index()));
        });
    }
    let mut rev = BTreeSet::new();
    for s in 0..g.state_count() {
        g.for_each_in_edge(s, |src, act| {
            rev.insert((src, s, act.index()));
        });
    }
    assert_eq!(fwd, rev);
    assert_eq!(
        g.transition_edges().into_iter().collect::<BTreeSet<_>>(),
        fwd
    );

    // Blocked states include both clean terminal states and deadlocks.
    assert_eq!(g.blocked_states().len(), 2);
    let end_state = (0..g.state_count())
        .find(|&s| g.state(s).unwrap().tokens[p_end] == 1)
        .unwrap();
    assert!(g.blocked_states().contains(&end_state));
    assert_eq!(
        StateGraph::trace_to(&g, end_state),
        vec![TransitionId(t_go), TransitionId(t_finish)]
    );

    // Depth truncation marks unexpanded frontier states sorted ascending.
    let g_depth = explore_pn(
        &net,
        ExplorationBounds {
            max_states: 100,
            max_depth: 1,
        },
    );
    assert!(g_depth.is_truncated());
    let depth_frontier = g_depth.truncated_states();
    assert!(!depth_frontier.is_empty());
    assert!(depth_frontier.windows(2).all(|w| w[0] < w[1]));
    for &s in depth_frontier {
        assert!(g_depth.is_truncated_frontier(s));
    }

    // State-cap truncation marks partially expanded frontier states sorted ascending.
    let g_cap = explore_pn(
        &net,
        ExplorationBounds {
            max_states: 2,
            max_depth: 100,
        },
    );
    assert!(g_cap.is_truncated());
    let cap_frontier = g_cap.truncated_states();
    assert!(!cap_frontier.is_empty());
    assert!(cap_frontier.windows(2).all(|w| w[0] < w[1]));
    assert!(g_cap.is_truncated_frontier(cap_frontier[0]));
}

#[test]
fn before_completion_passes_on_ordered_and_transient_witness_and_fails_with_trace() {
    // Ordered milestone + transient lock acquisition before completion.
    let mut good = PnModule::new("ordered_net", [Profile::Pt]);
    let p0 = good.add_place("p0", PlaceRole::Control, Some("w".into()), 1, None, loc(1));
    let p1 = good.add_place("p1", PlaceRole::Control, Some("w".into()), 0, None, loc(2));
    let p2 = good.add_place("p2", PlaceRole::Control, Some("w".into()), 0, None, loc(3));
    let p_end = good.add_place("end", PlaceRole::ControlEnd, Some("w".into()), 0, None, loc(4));
    let p_mtx = good.add_place("mtx", PlaceRole::Mutex, None, 1, Some(1), loc(5));
    let t_prep = good.add_transition(
        "prepare_lock",
        ActionLabel::Milestone("prepared".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(6),
    );
    let t_unlock = good.add_transition(
        "unlock",
        ActionLabel::Sync {
            op: "unlock".into(),
            resource: "mtx".into(),
        },
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(7),
    );
    let t_done = good.add_transition(
        "complete_w",
        ActionLabel::FnComplete("w".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(8),
    );
    good.add_arc(p0, t_prep, ArcDir::In, 1);
    good.add_arc(p_mtx, t_prep, ArcDir::In, 1);
    good.add_arc(p1, t_prep, ArcDir::Out, 1);
    good.add_arc(p1, t_unlock, ArcDir::In, 1);
    good.add_arc(p_mtx, t_unlock, ArcDir::Out, 1);
    good.add_arc(p2, t_unlock, ArcDir::Out, 1);
    good.add_arc(p2, t_done, ArcDir::In, 1);
    good.add_arc(p_end, t_done, ArcDir::Out, 1);

    let g_good = explore_pn(&good, ExplorationBounds::default());
    let blocks = verify_block(vec![
        VerifyRule {
            id: Some("ms_before_done".into()),
            kind: VerifyRuleKind::BeforeCompletion {
                witness: parse_expr("emitted(prepared)").unwrap(),
                completion: parse_expr("done(w)").unwrap(),
                per_invocation: None,
            },
            non_vacuous: true,
            loc: loc(10),
        },
        VerifyRule {
            id: Some("lock_before_done".into()),
            kind: VerifyRuleKind::BeforeCompletion {
                witness: parse_expr("held(mtx)").unwrap(),
                completion: parse_expr("done(w)").unwrap(),
                per_invocation: None,
            },
            non_vacuous: true,
            loc: loc(11),
        },
        VerifyRule {
            id: Some("per_inv_guard".into()),
            kind: VerifyRuleKind::BeforeCompletion {
                witness: parse_expr("emitted(prepared)").unwrap(),
                completion: parse_expr("done(w)").unwrap(),
                per_invocation: Some(vec!["w".into()]),
            },
            non_vacuous: true,
            loc: loc(12),
        },
    ]);
    let rep = verify_pn_obligations(&good, &g_good, &blocks);
    assert_eq!(rep.results[0].verdict, Verdict::Pass);
    assert_eq!(rep.results[1].verdict, Verdict::Pass);
    assert!(matches!(rep.results[2].verdict, Verdict::Unknown { .. }));
    if let Verdict::Unknown { boundary, .. } = &rep.results[2].verdict {
        assert!(boundary
            .reasons
            .iter()
            .any(|r| r.kind == "per_invocation_unmodeled"));
    }

    // Bypass path skips milestone `prepared` and completes `w`.
    let mut bypass = PnModule::new("bypass_net", [Profile::Pt]);
    let bp0 = bypass.add_place("p0", PlaceRole::Control, Some("w".into()), 1, None, loc(1));
    let bp1 = bypass.add_place("p1", PlaceRole::Control, Some("w".into()), 0, None, loc(2));
    let bp_end = bypass.add_place("end", PlaceRole::ControlEnd, Some("w".into()), 0, None, loc(3));
    let bt_prep = bypass.add_transition(
        "prep",
        ActionLabel::Milestone("prepared".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(4),
    );
    let bt_finish = bypass.add_transition(
        "finish_ok",
        ActionLabel::FnComplete("w".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(5),
    );
    let bt_skip = bypass.add_transition(
        "skip_prep",
        ActionLabel::FnComplete("w".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(6),
    );
    bypass.add_arc(bp0, bt_prep, ArcDir::In, 1);
    bypass.add_arc(bp1, bt_prep, ArcDir::Out, 1);
    bypass.add_arc(bp1, bt_finish, ArcDir::In, 1);
    bypass.add_arc(bp_end, bt_finish, ArcDir::Out, 1);
    bypass.add_arc(bp0, bt_skip, ArcDir::In, 1);
    bypass.add_arc(bp_end, bt_skip, ArcDir::Out, 1);

    let g_bypass = explore_pn(&bypass, ExplorationBounds::default());
    let bypass_rep = verify_pn_obligations(
        &bypass,
        &g_bypass,
        &verify_block(vec![VerifyRule {
            id: Some("must_prep".into()),
            kind: VerifyRuleKind::BeforeCompletion {
                witness: parse_expr("emitted(prepared)").unwrap(),
                completion: parse_expr("done(w)").unwrap(),
                per_invocation: None,
            },
            non_vacuous: true,
            loc: loc(13),
        }]),
    );
    assert!(matches!(bypass_rep.results[0].verdict, Verdict::Fail { .. }));
    assert_eq!(bypass_rep.results[0].witness_steps.len(), 1);
    assert_eq!(
        bypass_rep.results[0].witness_steps[0].transition_name,
        "skip_prep"
    );
    assert_eq!(bypass_rep.results[0].witness_steps[0].loc, loc(6));

    // Unreachable completion: vacuous Fail when non_vacuous=true, Pass when non_vacuous=false.
    let mut no_done = PnModule::new("no_done_net", [Profile::Pt]);
    no_done.add_place("start", PlaceRole::Control, Some("w".into()), 1, None, loc(1));
    no_done.add_place("end", PlaceRole::ControlEnd, Some("w".into()), 0, None, loc(2));
    let g_no_done = explore_pn(&no_done, ExplorationBounds::default());
    let vac_rep = verify_pn_obligations(
        &no_done,
        &g_no_done,
        &verify_block(vec![
            VerifyRule {
                id: Some("vac_strict".into()),
                kind: VerifyRuleKind::BeforeCompletion {
                    witness: parse_expr("emitted(prepared)").unwrap(),
                    completion: parse_expr("done(w)").unwrap(),
                    per_invocation: None,
                },
                non_vacuous: true,
                loc: loc(14),
            },
            VerifyRule {
                id: Some("vac_allowed".into()),
                kind: VerifyRuleKind::BeforeCompletion {
                    witness: parse_expr("emitted(prepared)").unwrap(),
                    completion: parse_expr("done(w)").unwrap(),
                    per_invocation: None,
                },
                non_vacuous: false,
                loc: loc(15),
            },
        ]),
    );
    assert!(matches!(vac_rep.results[0].verdict, Verdict::Fail { .. }));
    assert!(vac_rep.results[0].vacuous);
    assert_eq!(vac_rep.results[1].verdict, Verdict::Pass);
    assert!(!vac_rep.results[1].vacuous);
}

#[test]
fn temporal_failures_recover_witness_steps_for_precedence_response_ctl_and_ltl() {
    let mut net = PnModule::new("witness_net", [Profile::Pt]);
    let p0 = net.add_place("p0", PlaceRole::Control, Some("w".into()), 1, None, loc(1));
    let p_end = net.add_place("end", PlaceRole::ControlEnd, Some("w".into()), 0, None, loc(2));
    let t_emit = net.add_transition(
        "emit_eff",
        ActionLabel::Milestone("eff".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(3),
    );
    net.add_arc(p0, t_emit, ArcDir::In, 1);
    net.add_arc(p_end, t_emit, ArcDir::Out, 1);

    let g = explore_pn(&net, ExplorationBounds::default());
    let rep = verify_pn_obligations(
        &net,
        &g,
        &verify_block(vec![
            VerifyRule {
                id: Some("prec".into()),
                kind: VerifyRuleKind::Precedence {
                    effect: parse_expr("emitted(eff)").unwrap(),
                    cause: parse_expr("emitted(cause)").unwrap(),
                },
                non_vacuous: true,
                loc: loc(10),
            },
            VerifyRule {
                id: Some("resp".into()),
                kind: VerifyRuleKind::Response {
                    cause: parse_expr("emitted(eff)").unwrap(),
                    effect: parse_expr("emitted(ack)").unwrap(),
                    fairness: None,
                },
                non_vacuous: true,
                loc: loc(11),
            },
            VerifyRule {
                id: Some("ctl".into()),
                kind: VerifyRuleKind::Ctl {
                    formula: TemporalFormula::AG(Box::new(TemporalFormula::Not(Box::new(
                        TemporalFormula::Atom(parse_expr("emitted(eff)").unwrap()),
                    )))),
                },
                non_vacuous: true,
                loc: loc(12),
            },
            VerifyRule {
                id: Some("ltl".into()),
                kind: VerifyRuleKind::Ltl {
                    formula: TemporalFormula::G(Box::new(TemporalFormula::Not(Box::new(
                        TemporalFormula::Atom(parse_expr("emitted(eff)").unwrap()),
                    )))),
                    fairness: Vec::new(),
                },
                non_vacuous: true,
                loc: loc(13),
            },
        ]),
    );

    for r in &rep.results {
        assert!(
            matches!(r.verdict, Verdict::Fail { .. }),
            "expected Fail for {}, got {:?}",
            r.id,
            r.verdict
        );
        assert!(
            !r.witness_steps.is_empty(),
            "expected non-empty witness_steps for {}",
            r.id
        );
        assert_eq!(r.witness_steps[0].transition_name, "emit_eff");
        assert_eq!(r.witness_steps[0].loc, loc(3));
    }
}

struct FailingChecker;

impl<G: StateGraph> CtlChecker<G> for FailingChecker {
    fn check_ctl<A, E: AtomEvaluator<A>>(
        &self,
        _graph: &G,
        _formula: &CtlFormula<A>,
        _fairness: &[FairnessConstraint<A>],
        _eval: &E,
    ) -> Result<TemporalCheckResult, TemporalError> {
        Err(TemporalError::ResourceLimit {
            detail: "synthetic ctl limit".into(),
        })
    }
}

impl<G: StateGraph> LtlChecker<G> for FailingChecker {
    fn check_ltl<A, E: AtomEvaluator<A>>(
        &self,
        _graph: &G,
        _formula: &LtlFormula<A>,
        _fairness: &[FairnessConstraint<A>],
        _eval: &E,
    ) -> Result<TemporalCheckResult, TemporalError> {
        Err(TemporalError::ResourceLimit {
            detail: "synthetic ltl limit".into(),
        })
    }
}

impl<G: StateGraph> PastLtlChecker<G> for FailingChecker {
    fn check_globally_past<A, E: ActionAtomEvaluator<G::Action, A>>(
        &self,
        _graph: &G,
        _past_body: &PastLtlFormula<A>,
        _eval: &E,
    ) -> Result<TemporalCheckResult, TemporalError> {
        Err(TemporalError::ResourceLimit {
            detail: "synthetic past ltl limit".into(),
        })
    }
}

#[test]
fn verify_pn_obligations_with_supports_custom_checkers_errors_and_truncation_guard() {
    let mut net = PnModule::new("custom_checker_net", [Profile::Pt]);
    let p0 = net.add_place("p0", PlaceRole::Control, Some("w".into()), 1, None, loc(1));
    let p1 = net.add_place("end", PlaceRole::ControlEnd, Some("w".into()), 0, None, loc(2));
    let t0 = net.add_transition(
        "finish",
        ActionLabel::FnComplete("w".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(3),
    );
    net.add_arc(p0, t0, ArcDir::In, 1);
    net.add_arc(p1, t0, ArcDir::Out, 1);

    let g = explore_pn(&net, ExplorationBounds::default());
    let blocks = verify_block(vec![
        VerifyRule {
            id: Some("ctl".into()),
            kind: VerifyRuleKind::Ctl {
                formula: TemporalFormula::AG(Box::new(TemporalFormula::Atom(
                    parse_expr("true").unwrap(),
                ))),
            },
            non_vacuous: true,
            loc: loc(4),
        },
        VerifyRule {
            id: Some("ltl".into()),
            kind: VerifyRuleKind::Ltl {
                formula: TemporalFormula::G(Box::new(TemporalFormula::Atom(
                    parse_expr("true").unwrap(),
                ))),
                fairness: Vec::new(),
            },
            non_vacuous: true,
            loc: loc(5),
        },
        VerifyRule {
            id: Some("past".into()),
            kind: VerifyRuleKind::BeforeCompletion {
                witness: parse_expr("true").unwrap(),
                completion: parse_expr("done(w)").unwrap(),
                per_invocation: None,
            },
            non_vacuous: true,
            loc: loc(6),
        },
    ]);

    let err_rep = verify_pn_obligations_with(
        &net,
        &g,
        &SoundnessBoundary::complete(),
        &[],
        &blocks,
        &FailingChecker,
        &FailingChecker,
        &FailingChecker,
    );
    for r in &err_rep.results {
        assert!(matches!(r.verdict, Verdict::Unknown { .. }));
        if let Verdict::Unknown { boundary, .. } = &r.verdict {
            assert!(boundary
                .reasons
                .iter()
                .any(|reason| reason.kind == "temporal_checker_error"));
        }
    }

    // Passing a truncated graph with a complete boundary must downgrade Pass -> Unknown.
    let g_trunc = explore_pn(
        &net,
        ExplorationBounds {
            max_states: 1,
            max_depth: 10,
        },
    );
    assert!(g_trunc.is_truncated());
    let trunc_rep = verify_pn_obligations_with(
        &net,
        &g_trunc,
        &SoundnessBoundary::complete(),
        &[],
        &verify_block(vec![VerifyRule {
            id: Some("inv".into()),
            kind: VerifyRuleKind::Invariant {
                scope: Vec::new(),
                expr: parse_expr("true").unwrap(),
            },
            non_vacuous: true,
            loc: loc(7),
        }]),
        &BuiltinCtlChecker,
        &BuiltinLtlChecker,
        &BuiltinPastLtlChecker,
    );
    assert!(!trunc_rep.complete);
    assert!(matches!(trunc_rep.overall, Verdict::Unknown { .. }));
    assert!(trunc_rep
        .boundary
        .reasons
        .iter()
        .any(|reason| reason.kind == "state_space_truncated"));
}
