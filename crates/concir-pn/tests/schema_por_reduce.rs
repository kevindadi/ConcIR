use std::collections::{BTreeMap, BTreeSet};

use concir_core::expr::{parse_expr, Value};
use concir_core::interfaces::{ActionLabel, DialectVerifier};
use concir_core::loc::{FileId, Location, Span};
use concir_core::ty::Type;
use concir_core::verdict::{ApproximationKind, Verdict};
use concir_dialects::spec::{TemporalFormula, VerifyBlock, VerifyRule, VerifyRuleKind};
use concir_pn::{
    concir_por_visible_for_blocks, explore_pn, explore_pn_with_por, export_external,
    from_universal_model, import_external, reduce_concir_net, to_universal_model,
    verify_pn_obligations, ArcDir, ConcirGuard, ConcirGuardCtx, ConcirNet, ConcirStepEvent,
    ConcirTransitionSystem, ConcirUpdate, ConcirUpdateCtx, ConcirUpdateError, ExplorationBounds,
    ExternalFormat, PlaceRole, PnModule, PnUpdate, PnVarDecl, Profile, RwFootprint,
};
use unipn::analysis::{
    AnalysisConfig, BuiltinExplorer, ObservableTransitionSystem, PorPreservation, StateExplorer,
};
use unipn::{GuardPredicate, StateUpdater, TransitionId};

fn loc(line: u32) -> Location {
    Location::DslSpan(Span::new(FileId(20), line, 1, line, 24))
}

#[test]
fn concir_net_schema_lifts_losslessly_to_universal_model_and_codecs() {
    let mut net = PnModule::new(
        "rich_schema_net",
        [Profile::Pt, Profile::Color, Profile::Data, Profile::Time],
    );
    net.add_var(
        "count",
        Type::BoundedInt { lo: 0, hi: 3 },
        parse_expr("1").unwrap(),
        loc(1),
    );
    let p_start = net.add_place(
        "start",
        PlaceRole::Control,
        Some("worker".into()),
        1,
        Some(2),
        loc(2),
    );
    let p_wait = net.add_place(
        "wait_q",
        PlaceRole::Wait,
        Some("worker".into()),
        0,
        None,
        loc(3),
    );
    let p_reacq = net.add_place(
        "reacq_q",
        PlaceRole::Reacquire,
        Some("worker".into()),
        0,
        None,
        loc(4),
    );
    let t_notify = net.add_transition(
        "notify_all",
        ActionLabel::Sync {
            op: "notify_all".into(),
            resource: "cv".into(),
        },
        Some(parse_expr("count > 0").unwrap()),
        vec![PnUpdate {
            target: "count".into(),
            expr: parse_expr("count - 1").unwrap(),
        }],
        RwFootprint {
            reads: vec!["count".into()],
            writes: vec!["count".into()],
        },
        loc(5),
    );
    net.transitions[t_notify].time_window = Some((1, 4));
    net.add_arc(p_start, t_notify, ArcDir::In, 1);
    net.add_arc(p_wait, t_notify, ArcDir::BroadcastIn, 0);
    net.add_arc(p_reacq, t_notify, ArcDir::BroadcastOut, 0);

    let (concir, _) = ConcirNet::from_pn_module(&net);
    let direct_model = concir.to_universal_model();
    let (bridged_model, prov) = to_universal_model(&net);
    assert_eq!(direct_model, bridged_model);
    assert_eq!(prov.transition_loc(TransitionId(t_notify)), loc(5));
    assert_eq!(
        direct_model.data_store.domains.get("count").copied(),
        Some((0, 3))
    );
    assert_eq!(direct_model.net.places[p_start].capacity.limit, Some(2));
    assert!(direct_model.profiles.contains(unipn::ProfileFlag::Time));
    assert!(direct_model.profiles.contains(unipn::ProfileFlag::Data));
    assert!(direct_model.profiles.contains(unipn::ProfileFlag::Color));
    assert!(
        direct_model
            .net
            .arcs()
            .iter()
            .any(|a| matches!(a.direction, unipn::ArcDir::Broadcast { .. }))
    );

    let lifted = from_universal_model(&direct_model, "lifted_back");
    assert!(lifted.verify_dialect().is_empty());
    assert_eq!(lifted.places[p_wait].role, PlaceRole::Wait);
    assert_eq!(lifted.places[p_reacq].role, PlaceRole::Reacquire);
    assert_eq!(lifted.transitions[t_notify].time_window, Some((1, 4)));
    assert_eq!(
        lifted.envelope.degradations.overall_approx(),
        ApproximationKind::OverApprox
    );

    for fmt in ExternalFormat::ALL {
        let exported = export_external(&net, *fmt).unwrap();
        let imported = import_external(&exported.content, *fmt, Some("codec_rt")).unwrap();
        assert!(imported.module.verify_dialect().is_empty());
        assert_eq!(imported.module.places.len(), net.places.len());
        assert_eq!(imported.module.transitions.len(), net.transitions.len());
    }
}

#[test]
fn concir_transition_system_matches_explore_pn_and_observes_faults() {
    // Simultaneous variable swap plus Broadcast arc execution.
    let mut net = PnModule::new("swap_broadcast", [Profile::Pt, Profile::Data]);
    net.add_var(
        "x",
        Type::BoundedInt { lo: 0, hi: 5 },
        parse_expr("1").unwrap(),
        loc(1),
    );
    net.add_var(
        "y",
        Type::BoundedInt { lo: 0, hi: 5 },
        parse_expr("2").unwrap(),
        loc(2),
    );
    let p0 = net.add_place("p0", PlaceRole::Control, None, 1, None, loc(3));
    let p1 = net.add_place("p1", PlaceRole::ControlEnd, None, 0, None, loc(4));
    let p_wait = net.add_place("wait", PlaceRole::Wait, None, 2, None, loc(5));
    let p_reacq = net.add_place("reacq", PlaceRole::Reacquire, None, 0, None, loc(6));
    let t_swap = net.add_transition(
        "swap",
        ActionLabel::Milestone("swapped".into()),
        Some(parse_expr("x < y").unwrap()),
        vec![
            PnUpdate {
                target: "x".into(),
                expr: parse_expr("y").unwrap(),
            },
            PnUpdate {
                target: "y".into(),
                expr: parse_expr("x").unwrap(),
            },
        ],
        RwFootprint::default(),
        loc(7),
    );
    net.add_arc(p0, t_swap, ArcDir::In, 1);
    net.add_arc(p1, t_swap, ArcDir::Out, 1);
    net.add_arc(p_wait, t_swap, ArcDir::BroadcastIn, 0);
    net.add_arc(p_reacq, t_swap, ArcDir::BroadcastOut, 0);

    let g_ref = explore_pn(&net, ExplorationBounds::default());
    let (concir, _) = ConcirNet::from_pn_module(&net);
    let sys = ConcirTransitionSystem::new(&concir);
    let g_schema = BuiltinExplorer::new(AnalysisConfig::default())
        .explore(&sys, concir.initial_pn_state())
        .unwrap();
    assert!(sys.take_faults().is_empty());
    assert_eq!(g_schema.states.len(), g_ref.states.len());
    assert_eq!(g_schema.edges.len(), g_ref.edges.len());
    assert_eq!(g_schema.states, g_ref.states);

    // Fault observation: non-Bool guard -> EvalFault; out-of-range update -> DomainOverflow.
    let mut faulty = PnModule::new("faulty_net", [Profile::Pt, Profile::Data]);
    faulty.add_var(
        "n",
        Type::BoundedInt { lo: 0, hi: 2 },
        parse_expr("2").unwrap(),
        loc(10),
    );
    let fp0 = faulty.add_place("start", PlaceRole::Control, None, 1, None, loc(11));
    let fp1 = faulty.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc(12));
    let ft_guard = faulty.add_transition(
        "bad_guard",
        ActionLabel::Tau,
        Some(parse_expr("1 + 2").unwrap()),
        Vec::new(),
        RwFootprint::default(),
        loc(13),
    );
    let ft_ovf = faulty.add_transition(
        "overflow_n",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "n".into(),
            expr: parse_expr("n + 1").unwrap(),
        }],
        RwFootprint::default(),
        loc(14),
    );
    faulty.add_arc(fp0, ft_guard, ArcDir::In, 1);
    faulty.add_arc(fp1, ft_guard, ArcDir::Out, 1);
    faulty.add_arc(fp0, ft_ovf, ArcDir::In, 1);
    faulty.add_arc(fp1, ft_ovf, ArcDir::Out, 1);

    let (fconcir, _) = ConcirNet::from_pn_module(&faulty);
    let fsys = ConcirTransitionSystem::new(&fconcir);
    let init = fconcir.initial_pn_state();

    let mut events_guard = Vec::new();
    assert!(
        fsys.fire_observed(&init, &TransitionId(ft_guard), &mut events_guard)
            .is_none()
    );
    assert!(matches!(
        events_guard.as_slice(),
        [ConcirStepEvent::EvalFault { transition, loc: l, .. }]
            if *transition == TransitionId(ft_guard) && *l == loc(13)
    ));

    let mut events_ovf = Vec::new();
    assert!(
        fsys.fire_observed(&init, &TransitionId(ft_ovf), &mut events_ovf)
            .is_none()
    );
    assert!(matches!(
        events_ovf.as_slice(),
        [ConcirStepEvent::DomainOverflow { transition, loc: l, .. }]
            if *transition == TransitionId(ft_ovf) && *l == loc(14)
    ));
}

#[test]
fn explore_pn_with_por_reduces_independent_threads_and_preserves_data_and_builtin_deps() {
    // 3 independent threads each taking 3 silent steps before completing.
    let mut net = PnModule::new("three_threads", [Profile::Pt]);
    let mut targets = Vec::new();
    for i in 0..3 {
        let scope = format!("t{i}");
        targets.push(vec![scope.clone()]);
        let p0 = net.add_place(format!("{scope}_p0"), PlaceRole::Control, Some(scope.clone()), 1, None, loc(1));
        let p1 = net.add_place(format!("{scope}_p1"), PlaceRole::Control, Some(scope.clone()), 0, None, loc(2));
        let p2 = net.add_place(format!("{scope}_p2"), PlaceRole::Control, Some(scope.clone()), 0, None, loc(3));
        let p3 = net.add_place(format!("{scope}_p3"), PlaceRole::Control, Some(scope.clone()), 0, None, loc(4));
        let pend = net.add_place(format!("{scope}_end"), PlaceRole::ControlEnd, Some(scope.clone()), 0, None, loc(5));
        for (k, (src, dst)) in [(p0, p1), (p1, p2), (p2, p3)].into_iter().enumerate() {
            let t = net.add_transition(
                format!("{scope}_tau_{k}"),
                ActionLabel::Tau,
                None,
                Vec::new(),
                RwFootprint::default(),
                loc(6 + k as u32),
            );
            net.add_arc(src, t, ArcDir::In, 1);
            net.add_arc(dst, t, ArcDir::Out, 1);
        }
        let td = net.add_transition(
            format!("{scope}_done"),
            ActionLabel::Milestone(format!("{scope}_ok")),
            None,
            Vec::new(),
            RwFootprint::default(),
            loc(10),
        );
        net.add_arc(p3, td, ArcDir::In, 1);
        net.add_arc(pend, td, ArcDir::Out, 1);
    }

    let full = explore_pn(&net, ExplorationBounds::default());
    let por = explore_pn_with_por(&net, ExplorationBounds::default(), PorPreservation::Liveness, &BTreeSet::new());
    assert!(!full.truncated);
    assert!(!por.truncated);
    assert!(
        por.states.len() * 2 < full.states.len(),
        "expected >2x POR state reduction, got full={} por={}",
        full.states.len(),
        por.states.len()
    );
    assert_eq!(por.reachable_milestones, full.reachable_milestones);

    let blocks = vec![VerifyBlock {
        name: Some("por_checks".into()),
        rules: vec![
            VerifyRule {
                id: Some("dl".into()),
                kind: VerifyRuleKind::DeadlockFree,
                non_vacuous: true,
                loc: loc(1),
            },
            VerifyRule {
                id: Some("done".into()),
                kind: VerifyRuleKind::Completes { targets },
                non_vacuous: true,
                loc: loc(2),
            },
        ],
        loc: loc(1),
    }];
    let rep_full = verify_pn_obligations(&net, &full, &blocks);
    let rep_por = verify_pn_obligations(&net, &por, &blocks);
    assert_eq!(rep_full.overall, Verdict::Pass);
    assert_eq!(rep_por.overall, Verdict::Pass);

    // Struct-field data dependency: flat field write to "acc.bal" vs guard `acc.bal > 0`
    // and cross-thread `emitted(ready)` guard dependency.
    let mut dep_net = PnModule::new("data_and_builtin_deps", [Profile::Pt, Profile::Data]);
    dep_net.add_var(
        "acc.bal",
        Type::BoundedInt { lo: 0, hi: 2 },
        parse_expr("0").unwrap(),
        loc(2),
    );
    let a0 = dep_net.add_place("a0", PlaceRole::Control, Some("a".into()), 1, None, loc(3));
    let a1 = dep_net.add_place("a1", PlaceRole::ControlEnd, Some("a".into()), 0, None, loc(4));
    let b0 = dep_net.add_place("b0", PlaceRole::Control, Some("b".into()), 1, None, loc(5));
    let b1 = dep_net.add_place("b1", PlaceRole::Control, Some("b".into()), 0, None, loc(6));
    let b2 = dep_net.add_place("b2", PlaceRole::ControlEnd, Some("b".into()), 0, None, loc(7));
    let t_write = dep_net.add_transition(
        "credit",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "acc.bal".into(),
            expr: parse_expr("1").unwrap(),
        }],
        RwFootprint::default(),
        loc(8),
    );
    let t_ready = dep_net.add_transition(
        "mark_ready",
        ActionLabel::Milestone("ready".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(9),
    );
    let t_check = dep_net.add_transition(
        "consume_ready",
        ActionLabel::Tau,
        Some(parse_expr("acc.bal > 0 && emitted(ready)").unwrap()),
        Vec::new(),
        RwFootprint::default(),
        loc(10),
    );
    dep_net.add_arc(a0, t_write, ArcDir::In, 1);
    dep_net.add_arc(a1, t_write, ArcDir::Out, 1);
    dep_net.add_arc(b0, t_ready, ArcDir::In, 1);
    dep_net.add_arc(b1, t_ready, ArcDir::Out, 1);
    dep_net.add_arc(b1, t_check, ArcDir::In, 1);
    dep_net.add_arc(b2, t_check, ArcDir::Out, 1);

    let g_dep_full = explore_pn(&dep_net, ExplorationBounds::default());
    let g_dep = explore_pn_with_por(
        &dep_net,
        ExplorationBounds::default(),
        PorPreservation::Liveness,
        &BTreeSet::new(),
    );
    assert!(g_dep.boundary.complete);
    assert!(g_dep_full.states.iter().any(|s| s.tokens[b2] == 1));
    assert!(g_dep.states.iter().any(|s| s.tokens[b2] == 1));

    // Faulty update during POR exploration marks soundness boundary incomplete.
    let mut fault_por = PnModule::new("fault_por", [Profile::Pt, Profile::Data]);
    fault_por.add_var(
        "k",
        Type::BoundedInt { lo: 0, hi: 1 },
        parse_expr("1").unwrap(),
        loc(1),
    );
    let fp0 = fault_por.add_place("fp0", PlaceRole::Control, None, 1, None, loc(2));
    let fp1 = fault_por.add_place("fp1", PlaceRole::ControlEnd, None, 0, None, loc(3));
    let ft = fault_por.add_transition(
        "bad_inc",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "k".into(),
            expr: parse_expr("k + 1").unwrap(),
        }],
        RwFootprint::default(),
        loc(4),
    );
    fault_por.add_arc(fp0, ft, ArcDir::In, 1);
    fault_por.add_arc(fp1, ft, ArcDir::Out, 1);
    let g_fault = explore_pn_with_por(
        &fault_por,
        ExplorationBounds::default(),
        PorPreservation::Safety,
        &BTreeSet::new(),
    );
    assert!(!g_fault.boundary.complete);
    assert!(g_fault
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "domain_overflow"));
}

#[test]
fn reduce_concir_net_eliminates_duplicate_silent_transitions_while_preserving_protected() {
    let mut net = PnModule::new("reduce_net", [Profile::Pt, Profile::Data]);
    net.add_var("flag", Type::Bool, parse_expr("true").unwrap(), loc(1));
    let p0 = net.add_place("p0", PlaceRole::Control, None, 1, None, loc(2));
    let p1 = net.add_place("p1", PlaceRole::Control, None, 0, None, loc(3));
    let t_dup_a = net.add_transition("tau_a", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(4));
    let t_dup_b = net.add_transition("tau_b", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(5));
    let t_guarded = net.add_transition(
        "tau_guarded",
        ActionLabel::Tau,
        Some(parse_expr("flag").unwrap()),
        Vec::new(),
        RwFootprint::default(),
        loc(6),
    );
    let t_prot = net.add_transition("tau_prot", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(7));
    let t_ms_a = net.add_transition("ms_a", ActionLabel::Milestone("m".into()), None, Vec::new(), RwFootprint::default(), loc(8));
    let t_ms_b = net.add_transition("ms_b", ActionLabel::Milestone("m".into()), None, Vec::new(), RwFootprint::default(), loc(9));
    for t in [t_dup_a, t_dup_b, t_guarded, t_prot, t_ms_a, t_ms_b] {
        net.add_arc(p0, t, ArcDir::In, 1);
        net.add_arc(p1, t, ArcDir::Out, 1);
    }

    let (concir, _) = ConcirNet::from_pn_module(&net);
    let mut extra_t = BTreeSet::new();
    extra_t.insert(TransitionId(t_prot));
    let (reduced, out) = reduce_concir_net(&concir, &BTreeSet::new(), &extra_t);
    assert_eq!(out.removed_transitions, 1);
    assert_eq!(reduced.net.num_transitions(), 5);
    assert!(out.transition_map[t_guarded].is_some());
    assert!(out.transition_map[t_prot].is_some());
    assert!(out.transition_map[t_ms_a].is_some());
    assert!(out.transition_map[t_ms_b].is_some());
    assert!(
        out.transition_map[t_dup_a].is_some() ^ out.transition_map[t_dup_b].is_some(),
        "exactly one of the unprotected duplicate silent transitions must be removed"
    );
}

#[test]
fn concir_guard_and_updater_traits_enforce_eval_and_domain_bounds() {
    let mut net = PnModule::new("trait_caps", [Profile::Pt, Profile::Data]);
    net.add_var(
        "k",
        Type::BoundedInt { lo: 0, hi: 1 },
        parse_expr("1").unwrap(),
        loc(1),
    );
    let p0 = net.add_place("p0", PlaceRole::Control, None, 1, None, loc(2));
    let p1 = net.add_place("p1", PlaceRole::ControlEnd, None, 0, None, loc(3));
    let t = net.add_transition("step", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(4));
    net.add_arc(p0, t, ArcDir::In, 1);
    net.add_arc(p1, t, ArcDir::Out, 1);

    let (concir, _) = ConcirNet::from_pn_module(&net);
    let state = concir.initial_pn_state();
    let g_ctx = ConcirGuardCtx {
        concir: &concir,
        state: &state,
    };

    assert_eq!(
        ConcirGuard {
            expr: Some(parse_expr("k == 1").unwrap()),
            reads: Vec::new(),
        }
        .evaluate(&g_ctx),
        Ok(true)
    );
    assert_eq!(
        ConcirGuard {
            expr: Some(parse_expr("k == 0").unwrap()),
            reads: Vec::new(),
        }
        .evaluate(&g_ctx),
        Ok(false)
    );
    assert!(ConcirGuard {
        expr: Some(parse_expr("k + 1").unwrap()),
        reads: Vec::new(),
    }
    .evaluate(&g_ctx)
    .is_err());
    assert!(ConcirGuard {
        expr: Some(parse_expr("missing_var == 1").unwrap()),
        reads: Vec::new(),
    }
    .evaluate(&g_ctx)
    .is_err());

    let var_defs: BTreeMap<&str, &PnVarDecl> =
        concir.vars.iter().map(|v| (v.name.as_str(), v)).collect();

    let mut next_ok = state.vars.clone();
    let ok_upd = ConcirUpdate {
        updates: vec![PnUpdate {
            target: "k".into(),
            expr: parse_expr("0").unwrap(),
        }],
        reads: Vec::new(),
        writes: vec!["k".into()],
    };
    assert_eq!(
        ok_upd.apply(&mut ConcirUpdateCtx {
            concir: &concir,
            var_defs: &var_defs,
            current: &state,
            next_vars: &mut next_ok,
        }),
        Ok(())
    );
    assert_eq!(next_ok.get("k"), Some(&Value::Int(0)));

    let mut next_ovf = state.vars.clone();
    let ovf_upd = ConcirUpdate {
        updates: vec![PnUpdate {
            target: "k".into(),
            expr: parse_expr("k + 1").unwrap(),
        }],
        reads: Vec::new(),
        writes: vec!["k".into()],
    };
    assert!(matches!(
        ovf_upd.apply(&mut ConcirUpdateCtx {
            concir: &concir,
            var_defs: &var_defs,
            current: &state,
            next_vars: &mut next_ovf,
        }),
        Err(ConcirUpdateError::DomainOverflow(_))
    ));

    let mut next_err = state.vars.clone();
    let err_upd = ConcirUpdate {
        updates: vec![PnUpdate {
            target: "k".into(),
            expr: parse_expr("k / 0").unwrap(),
        }],
        reads: Vec::new(),
        writes: vec!["k".into()],
    };
    assert!(matches!(
        err_upd.apply(&mut ConcirUpdateCtx {
            concir: &concir,
            var_defs: &var_defs,
            current: &state,
            next_vars: &mut next_err,
        }),
        Err(ConcirUpdateError::EvalFault(_))
    ));
}

#[test]
fn explore_pn_unifies_with_concir_transition_system_on_depth_faults_and_zero_weight() {
    // 1. max_depth truncation produces truncated_states and incomplete boundary.
    let mut chain = PnModule::new("depth_chain", [Profile::Pt]);
    let p0 = chain.add_place("p0", PlaceRole::Control, None, 1, None, loc(1));
    let p1 = chain.add_place("p1", PlaceRole::Control, None, 0, None, loc(2));
    let p2 = chain.add_place("p2", PlaceRole::ControlEnd, None, 0, None, loc(3));
    let t1 = chain.add_transition("step1", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(4));
    let t2 = chain.add_transition("step2", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(5));
    chain.add_arc(p0, t1, ArcDir::In, 1);
    chain.add_arc(p1, t1, ArcDir::Out, 1);
    chain.add_arc(p1, t2, ArcDir::In, 1);
    chain.add_arc(p2, t2, ArcDir::Out, 1);

    let g_trunc = explore_pn(
        &chain,
        ExplorationBounds {
            max_states: 100,
            max_depth: 1,
        },
    );
    assert!(g_trunc.truncated);
    assert_eq!(g_trunc.states.len(), 2);
    assert_eq!(g_trunc.truncated_states, vec![1]);
    assert!(g_trunc
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "state_space_truncated"));

    // 2. Domain overflow blocks successor firing and marks state blocked + incomplete.
    let mut ovf = PnModule::new("overflow_net", [Profile::Pt, Profile::Data]);
    ovf.add_var(
        "x",
        Type::BoundedInt { lo: 0, hi: 1 },
        parse_expr("1").unwrap(),
        loc(10),
    );
    let op0 = ovf.add_place("p0", PlaceRole::Control, None, 1, None, loc(11));
    let op1 = ovf.add_place("p1", PlaceRole::ControlEnd, None, 0, None, loc(12));
    let ot = ovf.add_transition(
        "inc",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "x".into(),
            expr: parse_expr("x + 1").unwrap(),
        }],
        RwFootprint::default(),
        loc(13),
    );
    ovf.add_arc(op0, ot, ArcDir::In, 1);
    ovf.add_arc(op1, ot, ArcDir::Out, 1);
    let g_ovf = explore_pn(&ovf, ExplorationBounds::default());
    assert_eq!(g_ovf.deadlock_states, vec![0]);
    assert!(!g_ovf.boundary.complete);
    assert!(g_ovf
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "domain_overflow"));

    // 3. Guard eval error marks boundary incomplete with eval_error.
    let mut eval_bad = PnModule::new("eval_bad", [Profile::Pt, Profile::Data]);
    let ep0 = eval_bad.add_place("p0", PlaceRole::Control, None, 1, None, loc(20));
    let ep1 = eval_bad.add_place("p1", PlaceRole::ControlEnd, None, 0, None, loc(21));
    let et = eval_bad.add_transition(
        "bad_guard",
        ActionLabel::Tau,
        Some(parse_expr("unknown_var == 1").unwrap()),
        Vec::new(),
        RwFootprint::default(),
        loc(22),
    );
    eval_bad.add_arc(ep0, et, ArcDir::In, 1);
    eval_bad.add_arc(ep1, et, ArcDir::Out, 1);
    let g_eval = explore_pn(&eval_bad, ExplorationBounds::default());
    assert!(!g_eval.boundary.complete);
    assert!(g_eval
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "eval_error"));

    // 4. Zero-weight arc marks boundary incomplete in both explore_pn and explore_pn_with_por.
    let mut zw = PnModule::new("zero_weight", [Profile::Pt]);
    let zp0 = zw.add_place("p0", PlaceRole::Control, None, 1, None, loc(30));
    let zp1 = zw.add_place("p1", PlaceRole::ControlEnd, None, 0, None, loc(31));
    let zt = zw.add_transition("zw_step", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(32));
    zw.add_arc(zp0, zt, ArcDir::In, 0);
    zw.add_arc(zp1, zt, ArcDir::Out, 1);
    let g_zw = explore_pn(&zw, ExplorationBounds::default());
    assert!(!g_zw.boundary.complete);
    assert!(g_zw
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "zero_weight_arc"));
    let g_zw_por = explore_pn_with_por(
        &zw,
        ExplorationBounds::default(),
        PorPreservation::Safety,
        &BTreeSet::new(),
    );
    assert!(!g_zw_por.boundary.complete);
    assert!(g_zw_por
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "zero_weight_arc"));

    // 5. Invalid time window [5, 2] marks soundness boundary incomplete.
    let mut bad_tw = PnModule::new("invalid_tw", [Profile::Pt]);
    let bp0 = bad_tw.add_place("p0", PlaceRole::Control, None, 1, None, loc(40));
    let bp1 = bad_tw.add_place("p1", PlaceRole::ControlEnd, None, 0, None, loc(41));
    let bt = bad_tw.add_transition("bad_tw_step", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(42));
    bad_tw.transitions[bt].time_window = Some((5, 2));
    bad_tw.add_arc(bp0, bt, ArcDir::In, 1);
    bad_tw.add_arc(bp1, bt, ArcDir::Out, 1);
    let g_tw = explore_pn(&bad_tw, ExplorationBounds::default());
    assert!(!g_tw.boundary.complete);
    assert!(g_tw
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "invalid_time_window"));
}

#[test]
fn concir_por_visible_for_blocks_guards_ctl_and_next_and_preserves_obligations() {
    let mut net = PnModule::new("por_vis_blocks", [Profile::Pt, Profile::Data]);
    net.add_var(
        "flag",
        Type::Bool,
        parse_expr("false").unwrap(),
        loc(1),
    );
    net.add_var(
        "ready",
        Type::Bool,
        parse_expr("false").unwrap(),
        loc(2),
    );
    let p_a0 = net.add_place("a0", PlaceRole::Control, Some("a".into()), 1, None, loc(3));
    let p_a1 = net.add_place("a1", PlaceRole::ControlEnd, Some("a".into()), 0, None, loc(4));
    let p_b0 = net.add_place("b0", PlaceRole::Control, Some("b".into()), 1, None, loc(5));
    let p_b1 = net.add_place("b1", PlaceRole::ControlEnd, Some("b".into()), 0, None, loc(6));

    let t_a = net.add_transition(
        "a_flip_flag",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "flag".into(),
            expr: parse_expr("true").unwrap(),
        }],
        RwFootprint {
            reads: Vec::new(),
            writes: vec!["flag".into()],
        },
        loc(7),
    );
    let t_b = net.add_transition(
        "b_set_ready",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "ready".into(),
            expr: parse_expr("true").unwrap(),
        }],
        RwFootprint {
            reads: Vec::new(),
            writes: vec!["ready".into()],
        },
        loc(8),
    );
    net.add_arc(p_a0, t_a, ArcDir::In, 1);
    net.add_arc(p_a1, t_a, ArcDir::Out, 1);
    net.add_arc(p_b0, t_b, ArcDir::In, 1);
    net.add_arc(p_b1, t_b, ArcDir::Out, 1);

    let ctl_block = vec![VerifyBlock {
        name: None,
        rules: vec![VerifyRule {
            id: Some("ctl_rule".into()),
            kind: VerifyRuleKind::Ctl {
                formula: TemporalFormula::EF(Box::new(TemporalFormula::Atom(
                    parse_expr("flag").unwrap(),
                ))),
            },
            non_vacuous: false,
            loc: loc(10),
        }],
        loc: loc(10),
    }];
    assert!(concir_por_visible_for_blocks(&net, &ctl_block).is_none());

    let next_ltl_block = vec![VerifyBlock {
        name: None,
        rules: vec![VerifyRule {
            id: Some("ltl_x".into()),
            kind: VerifyRuleKind::Ltl {
                formula: TemporalFormula::X(Box::new(TemporalFormula::Atom(
                    parse_expr("flag").unwrap(),
                ))),
                fairness: Vec::new(),
            },
            non_vacuous: false,
            loc: loc(11),
        }],
        loc: loc(11),
    }];
    assert!(concir_por_visible_for_blocks(&net, &next_ltl_block).is_none());

    let ax_ltl_block = vec![VerifyBlock {
        name: None,
        rules: vec![VerifyRule {
            id: Some("ltl_ax".into()),
            kind: VerifyRuleKind::Ltl {
                formula: TemporalFormula::AX(Box::new(TemporalFormula::Atom(
                    parse_expr("flag").unwrap(),
                ))),
                fairness: Vec::new(),
            },
            non_vacuous: false,
            loc: loc(11),
        }],
        loc: loc(11),
    }];
    assert!(concir_por_visible_for_blocks(&net, &ax_ltl_block).is_none());

    let path_var_block = vec![VerifyBlock {
        name: None,
        rules: vec![VerifyRule {
            id: Some("path_goal".into()),
            kind: VerifyRuleKind::Reachable {
                goals: vec![parse_expr("M::flag").unwrap()],
            },
            non_vacuous: false,
            loc: loc(11),
        }],
        loc: loc(11),
    }];
    assert!(
        concir_por_visible_for_blocks(&net, &path_var_block)
            .expect("expected Some(vis) for 2-segment path variable")
            .contains(&t_a)
    );

    let mixed_blocks = vec![VerifyBlock {
        name: None,
        rules: vec![
            VerifyRule {
                id: Some("inv_flag".into()),
                kind: VerifyRuleKind::Invariant {
                    scope: Vec::new(),
                    expr: parse_expr("flag == false || flag == true").unwrap(),
                },
                non_vacuous: false,
                loc: loc(12),
            },
            VerifyRule {
                id: Some("resp".into()),
                kind: VerifyRuleKind::Response {
                    cause: parse_expr("flag").unwrap(),
                    effect: parse_expr("ready").unwrap(),
                    fairness: None,
                },
                non_vacuous: true,
                loc: loc(13),
            },
            VerifyRule {
                id: Some("bc".into()),
                kind: VerifyRuleKind::BeforeCompletion {
                    witness: parse_expr("flag").unwrap(),
                    completion: parse_expr("ready").unwrap(),
                    per_invocation: None,
                },
                non_vacuous: false,
                loc: loc(14),
            },
            VerifyRule {
                id: Some("comp_a".into()),
                kind: VerifyRuleKind::Completes {
                    targets: vec![vec!["a".into()]],
                },
                non_vacuous: false,
                loc: loc(15),
            },
        ],
        loc: loc(12),
    }];

    let vis = concir_por_visible_for_blocks(&net, &mixed_blocks).expect("expected Some(vis)");
    assert!(vis.contains(&t_a), "expected silent writer of 'flag' to be visible");
    assert!(vis.contains(&t_b), "expected silent writer of 'ready' to be visible");

    let full_g = explore_pn(&net, ExplorationBounds::default());
    let por_g = explore_pn_with_por(&net, ExplorationBounds::default(), PorPreservation::Liveness, &vis);
    let full_rep = verify_pn_obligations(&net, &full_g, &mixed_blocks);
    let por_rep = verify_pn_obligations(&net, &por_g, &mixed_blocks);
    assert_eq!(full_rep.overall, por_rep.overall);
    for (fr, pr) in full_rep.results.iter().zip(por_rep.results.iter()) {
        assert_eq!(fr.verdict, pr.verdict, "mismatch on rule {}", fr.id);
    }
}
