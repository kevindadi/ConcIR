use concir_core::expr::parse_expr;
use concir_core::interfaces::{ActionLabel, DialectVerifier};
use concir_core::loc::{FileId, Location, Span};
use concir_core::ty::Type;
use concir_core::verdict::{ApproximationKind, PropertyPolarity, SoundnessBoundary, Verdict};
use concir_pn::{
    analyze_structural_invariants, analyze_timed_state_classes, concir_deadlock_query, export_dot,
    export_external, export_pnml, from_universal_model, import_external, import_pnml,
    resolve_backend_witness, run_pn_backend, strip_to_pt_profile, to_universal_model, ArcDir,
    ExternalFormat, PlaceRole, PnModule, PnUpdate, Profile, RwFootprint,
};
use unipn::{BackendResult, BackendTraceStep, BackendVerdict, BuiltinLpnBackend, IdMap, QuerySpec};

#[test]
fn pn_interchange_dot_pnml_roundtrip_and_explicit_degradation() {
    let mut net = PnModule::new("demo_net", [Profile::Pt, Profile::Color, Profile::Data]);
    net.add_var(
        "x",
        Type::BoundedInt { lo: 0, hi: 5 },
        parse_expr("0").unwrap(),
        Location::Unknown,
    );
    let p0 = net.add_place("start", PlaceRole::Control, Some("w".into()), 1, None, Location::Unknown);
    let p1 = net.add_place("wait", PlaceRole::Wait, Some("w".into()), 0, None, Location::Unknown);
    let p2 = net.add_place("reacq", PlaceRole::Reacquire, Some("w".into()), 0, None, Location::Unknown);
    let t0 = net.add_transition(
        "step",
        ActionLabel::Milestone("did_step".into()),
        Some(parse_expr("x < 5").unwrap()),
        vec![PnUpdate {
            target: "x".into(),
            expr: parse_expr("x + 1").unwrap(),
        }],
        RwFootprint {
            reads: vec!["x".into()],
            writes: vec!["x".into()],
        },
        Location::Unknown,
    );
    net.add_arc(p0, t0, ArcDir::In, 1);
    net.add_arc(p1, t0, ArcDir::BroadcastIn, 0);
    net.add_arc(p2, t0, ArcDir::BroadcastOut, 0);

    assert!(net.verify_dialect().is_empty());

    let dot = export_dot(&net);
    assert!(dot.contains("digraph demo_net"));
    assert!(dot.contains("[ms:did_step]"));
    assert!(dot.contains("style=dashed"));

    let pt = strip_to_pt_profile(&net);
    assert_eq!(pt.profiles.len(), 1);
    assert!(pt.profiles.contains(&Profile::Pt));
    assert!(pt.vars.is_empty());
    assert!(pt.transitions[0].guard.is_none());
    assert!(pt.transitions[0].updates.is_empty());
    assert_eq!(
        pt.envelope.degradations.overall_approx(),
        ApproximationKind::Incomplete
    );

    // Incomplete broadcast stripping MUST NOT yield PASS for Safety, Liveness, or Relational.
    let complete = SoundnessBoundary::complete();
    for polarity in [
        PropertyPolarity::Safety,
        PropertyPolarity::Liveness,
        PropertyPolarity::Relational,
    ] {
        assert!(matches!(
            Verdict::sound_pass(&complete, pt.envelope.degradations.overall_approx(), polarity),
            Verdict::Unknown { .. }
        ));
    }

    // OverApprox (non-broadcast Color/Data net) passes Safety, rejects Liveness/Relational.
    let mut data_net = PnModule::new("data_only", [Profile::Pt, Profile::Color, Profile::Data]);
    data_net.add_var(
        "x",
        Type::BoundedInt { lo: 0, hi: 5 },
        parse_expr("0").unwrap(),
        Location::Unknown,
    );
    let dp0 = data_net.add_place("start", PlaceRole::Control, Some("w".into()), 1, None, Location::Unknown);
    let dt0 = data_net.add_transition(
        "step",
        ActionLabel::Tau,
        Some(parse_expr("x < 5").unwrap()),
        vec![],
        RwFootprint::default(),
        Location::Unknown,
    );
    data_net.add_arc(dp0, dt0, ArcDir::In, 1);
    let data_pt = strip_to_pt_profile(&data_net);
    assert_eq!(
        data_pt.envelope.degradations.overall_approx(),
        ApproximationKind::OverApprox
    );
    assert_eq!(
        Verdict::sound_pass(
            &complete,
            data_pt.envelope.degradations.overall_approx(),
            PropertyPolarity::Safety
        ),
        Verdict::Pass
    );
    assert!(matches!(
        Verdict::sound_pass(
            &complete,
            data_pt.envelope.degradations.overall_approx(),
            PropertyPolarity::Liveness
        ),
        Verdict::Unknown { .. }
    ));

    let (pnml, report) = export_pnml(&net);
    assert_eq!(report.overall_approx(), ApproximationKind::Incomplete);
    let (data_pnml, data_report) = export_pnml(&data_net);
    assert_eq!(data_report.overall_approx(), ApproximationKind::OverApprox);
    let _ = data_pnml;
    let imported = import_pnml(&pnml).expect("import pnml");
    assert!(imported.verify_dialect().is_empty());
    assert_eq!(imported.places.len(), net.places.len());
    assert_eq!(imported.transitions.len(), net.transitions.len());
    assert_eq!(imported.places[0].init_tokens, 1);
}

#[test]
fn universal_model_roundtrip_preserves_broadcast_labels_roles_time_and_store() {
    let loc = Location::DslSpan(Span::new(FileId(1), 10, 1, 10, 24));
    let mut net = PnModule::new(
        "rich_net",
        [Profile::Pt, Profile::Color, Profile::Data, Profile::Time],
    );
    net.add_var(
        "count",
        Type::BoundedInt { lo: 0, hi: 3 },
        parse_expr("1").unwrap(),
        loc.clone(),
    );
    let p_start = net.add_place(
        "start",
        PlaceRole::Control,
        Some("worker".into()),
        1,
        None,
        loc.clone(),
    );
    let p_wait = net.add_place(
        "wait_q",
        PlaceRole::Wait,
        Some("worker".into()),
        0,
        None,
        loc.clone(),
    );
    let p_reacq = net.add_place(
        "reacq_q",
        PlaceRole::Reacquire,
        Some("worker".into()),
        0,
        None,
        loc.clone(),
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
        loc.clone(),
    );
    net.transitions[t_notify].time_window = Some((1, 4));
    net.add_arc(p_start, t_notify, ArcDir::In, 1);
    net.add_arc(p_wait, t_notify, ArcDir::BroadcastIn, 0);
    net.add_arc(p_reacq, t_notify, ArcDir::BroadcastOut, 0);

    let (model, prov) = to_universal_model(&net);
    assert_eq!(prov.transition_loc(unipn::TransitionId(t_notify)), loc);
    assert_eq!(
        model.data_store.domains.get("count").copied(),
        Some((0, 3))
    );
    assert!(model.profiles.contains(unipn::ProfileFlag::Time));
    assert!(model.profiles.contains(unipn::ProfileFlag::Data));
    assert!(model.profiles.contains(unipn::ProfileFlag::Color));
    assert!(
        model
            .net
            .arcs()
            .iter()
            .any(|a| matches!(a.direction, unipn::ArcDir::Broadcast { .. }))
    );

    let lifted = from_universal_model(&model, "rich_net_back");
    assert!(lifted.verify_dialect().is_empty());
    assert_eq!(lifted.places[p_wait].role, PlaceRole::Wait);
    assert_eq!(lifted.places[p_reacq].role, PlaceRole::Reacquire);
    assert_eq!(lifted.places[p_start].scope.as_deref(), Some("worker"));
    assert_eq!(lifted.transitions[t_notify].time_window, Some((1, 4)));
    assert_eq!(
        lifted.transitions[t_notify].label,
        ActionLabel::Sync {
            op: "notify_all".into(),
            resource: "cv".into(),
        }
    );
    assert!(lifted
        .arcs
        .iter()
        .any(|a| a.dir == ArcDir::BroadcastIn));
    assert!(lifted
        .arcs
        .iter()
        .any(|a| a.dir == ArcDir::BroadcastOut));
    assert_eq!(
        lifted.envelope.degradations.overall_approx(),
        ApproximationKind::OverApprox
    );
}

#[test]
fn all_six_external_formats_export_and_import_with_degradations() {
    let mut net = PnModule::new("pt_timed_net", [Profile::Pt, Profile::Time]);
    let p0 = net.add_place("p0", PlaceRole::Control, None, 1, None, Location::Unknown);
    let p1 = net.add_place("p1", PlaceRole::ControlEnd, None, 0, None, Location::Unknown);
    let t0 = net.add_transition(
        "t0",
        ActionLabel::Tau,
        None,
        Vec::new(),
        RwFootprint::default(),
        Location::Unknown,
    );
    net.transitions[t0].time_window = Some((1, 3));
    net.add_arc(p0, t0, ArcDir::In, 1);
    net.add_arc(p1, t0, ArcDir::Out, 1);

    for fmt in ExternalFormat::ALL {
        let exported = export_external(&net, *fmt).unwrap();
        assert!(!exported.content.is_empty());
        match fmt {
            ExternalFormat::UnipnJson => {
                assert!(exported.content.contains("\"schema\": \"unipn-model/3\""));
                assert_eq!(
                    exported.degradations.overall_approx(),
                    ApproximationKind::Exact,
                    "expected exact export for {fmt:?}, got {:?}",
                    exported.degradations
                );
            }
            ExternalFormat::Tina | ExternalFormat::Romeo | ExternalFormat::Oris => {
                assert_eq!(
                    exported.degradations.overall_approx(),
                    ApproximationKind::Exact,
                    "expected exact export for {fmt:?}, got {:?}",
                    exported.degradations
                );
            }
            ExternalFormat::Pnml | ExternalFormat::Lola | ExternalFormat::Tapaal => {
                assert_eq!(
                    exported.degradations.overall_approx(),
                    ApproximationKind::OverApprox,
                    "expected time OverApprox export for {fmt:?}, got {:?}",
                    exported.degradations
                );
            }
        }
        let imported = import_external(&exported.content, *fmt, Some("roundtrip")).unwrap();
        assert!(imported.module.verify_dialect().is_empty());
        assert_eq!(imported.module.places.len(), 2);
        assert_eq!(imported.module.transitions.len(), 1);
        assert_eq!(imported.module.arcs.len(), 2);
    }
}

#[test]
fn structural_invariants_prove_mutex_bound_and_detect_conflicts() {
    let mut net = PnModule::new("mutex_net", [Profile::Pt]);
    let p_idle = net.add_place("idle", PlaceRole::Control, None, 2, None, Location::Unknown);
    let p_mtx = net.add_place("mtx", PlaceRole::Mutex, None, 1, Some(1), Location::Unknown);
    let p_cs = net.add_place("cs", PlaceRole::Control, None, 0, None, Location::Unknown);
    let t_enter_a = net.add_transition(
        "enter_a",
        ActionLabel::Sync {
            op: "lock".into(),
            resource: "mtx".into(),
        },
        None,
        Vec::new(),
        RwFootprint::default(),
        Location::Unknown,
    );
    let t_enter_b = net.add_transition(
        "enter_b",
        ActionLabel::Sync {
            op: "lock".into(),
            resource: "mtx".into(),
        },
        None,
        Vec::new(),
        RwFootprint::default(),
        Location::Unknown,
    );
    let t_exit = net.add_transition(
        "exit",
        ActionLabel::Sync {
            op: "unlock".into(),
            resource: "mtx".into(),
        },
        None,
        Vec::new(),
        RwFootprint::default(),
        Location::Unknown,
    );
    net.add_arc(p_idle, t_enter_a, ArcDir::In, 1);
    net.add_arc(p_mtx, t_enter_a, ArcDir::In, 1);
    net.add_arc(p_cs, t_enter_a, ArcDir::Out, 1);
    net.add_arc(p_idle, t_enter_b, ArcDir::In, 1);
    net.add_arc(p_mtx, t_enter_b, ArcDir::In, 1);
    net.add_arc(p_cs, t_enter_b, ArcDir::Out, 1);
    net.add_arc(p_cs, t_exit, ArcDir::In, 1);
    net.add_arc(p_mtx, t_exit, ArcDir::Out, 1);
    net.add_arc(p_idle, t_exit, ArcDir::Out, 1);

    let report = analyze_structural_invariants(&net, 10_000);
    assert!(report.complete);
    assert_eq!(report.place_upper_bounds.get("cs").copied(), Some(1));
    assert!(report.p_semiflows.iter().any(|f| f.holds_structurally));
    assert!(!report.t_semiflows.is_empty());
    assert!(report
        .conflict_pairs
        .contains(&("enter_a".to_string(), "enter_b".to_string())));
}

#[test]
fn timed_state_classes_verify_deadlock_freedom_and_guard_non_exact() {
    let loc = Location::DslSpan(Span::new(FileId(2), 3, 1, 3, 15));

    // Clean timed transition ending at ControlEnd.
    let mut ok = PnModule::new("timed_ok", [Profile::Pt, Profile::Time]);
    let s = ok.add_place("start", PlaceRole::Control, None, 1, None, loc.clone());
    let e = ok.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc.clone());
    let t = ok.add_transition(
        "finish",
        ActionLabel::FnComplete("run".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc.clone(),
    );
    ok.transitions[t].time_window = Some((1, 3));
    ok.add_arc(s, t, ArcDir::In, 1);
    ok.add_arc(e, t, ArcDir::Out, 1);

    let ok_rep = analyze_timed_state_classes(&ok, 1_000);
    assert_eq!(ok_rep.verdict, Verdict::Pass);
    assert_eq!(ok_rep.deadlock_classes, 0);

    // Deadlocking timed transition stopping in Control waiting on an unavailable mutex.
    let mut dead = PnModule::new("timed_dead", [Profile::Pt, Profile::Time]);
    let ds = dead.add_place("start", PlaceRole::Control, None, 1, None, loc.clone());
    let dm = dead.add_place("mid", PlaceRole::Control, None, 0, None, loc.clone());
    let d_end = dead.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc.clone());
    let d_mtx = dead.add_place("held_mtx", PlaceRole::Mutex, None, 0, None, loc.clone());
    let dt = dead.add_transition(
        "enter_dead",
        ActionLabel::Tau,
        None,
        Vec::new(),
        RwFootprint::default(),
        loc.clone(),
    );
    let dt_block = dead.add_transition(
        "blocked_lock",
        ActionLabel::Sync {
            op: "lock".into(),
            resource: "held_mtx".into(),
        },
        None,
        Vec::new(),
        RwFootprint::default(),
        loc.clone(),
    );
    dead.transitions[dt].time_window = Some((1, 2));
    dead.transitions[dt_block].time_window = Some((1, 2));
    dead.add_arc(ds, dt, ArcDir::In, 1);
    dead.add_arc(dm, dt, ArcDir::Out, 1);
    dead.add_arc(dm, dt_block, ArcDir::In, 1);
    dead.add_arc(d_mtx, dt_block, ArcDir::In, 1);
    dead.add_arc(d_end, dt_block, ArcDir::Out, 1);

    let dead_rep = analyze_timed_state_classes(&dead, 1_000);
    assert!(matches!(dead_rep.verdict, Verdict::Fail { .. }));
    assert_eq!(dead_rep.witness.len(), 1);
    assert_eq!(dead_rep.witness[0].transition_name.as_deref(), Some("enter_dead"));
    assert_eq!(dead_rep.witness[0].loc, loc);

    // Adding Profile::Data makes timed projection OverApprox -> Unknown.
    let mut data_net = ok;
    data_net.profiles.insert(Profile::Data);
    data_net.add_var(
        "flag",
        Type::Bool,
        parse_expr("true").unwrap(),
        Location::Unknown,
    );
    let data_rep = analyze_timed_state_classes(&data_net, 1_000);
    assert!(matches!(data_rep.verdict, Verdict::Unknown { .. }));
}

#[test]
fn backend_dispatch_and_witness_id_map_resolution() {
    let loc = Location::DslSpan(Span::new(FileId(3), 5, 1, 5, 18));
    let mut net = PnModule::new("backend_net", [Profile::Pt]);
    let s = net.add_place("start", PlaceRole::Control, None, 1, None, loc.clone());
    let t = net.add_transition(
        "stall",
        ActionLabel::Milestone("stuck".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc.clone(),
    );
    let m = net.add_place("mid", PlaceRole::Control, None, 0, None, loc.clone());
    let end = net.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc.clone());
    let mtx = net.add_place("held_mtx", PlaceRole::Mutex, None, 0, Some(1), loc.clone());
    let t_block = net.add_transition(
        "blocked_lock",
        ActionLabel::Sync {
            op: "lock".into(),
            resource: "held_mtx".into(),
        },
        None,
        Vec::new(),
        RwFootprint::default(),
        loc.clone(),
    );
    net.add_arc(s, t, ArcDir::In, 1);
    net.add_arc(m, t, ArcDir::Out, 1);
    net.add_arc(m, t_block, ArcDir::In, 1);
    net.add_arc(mtx, t_block, ArcDir::In, 1);
    net.add_arc(end, t_block, ArcDir::Out, 1);

    let res = run_pn_backend(&net, &BuiltinLpnBackend::default(), &concir_deadlock_query(&net));
    assert_eq!(res.raw_verdict, "violated");
    assert!(matches!(res.verdict, Verdict::Fail { .. }));
    assert_eq!(res.witness.len(), 1);
    assert_eq!(res.witness[0].transition_name.as_deref(), Some("stall"));
    assert_eq!(
        res.witness[0].label,
        Some(ActionLabel::Milestone("stuck".into()))
    );
    assert_eq!(res.witness[0].loc, loc);

    let (_, prov) = to_universal_model(&net);
    let mut id_map = IdMap::new();
    id_map.insert_transition(unipn::TransitionId(t), "ext_stall_0");
    let raw = BackendResult {
        backend: "external".to_string(),
        verdict: BackendVerdict::Violated,
        witness: vec![BackendTraceStep {
            transition: None,
            external_id: "ext_stall_0".to_string(),
            delay: Some("2.0".to_string()),
        }],
        degradations: unipn::DegradationReport::new(),
        summary: "external counterexample".to_string(),
    };
    let resolved = resolve_backend_witness(&raw, Some(&id_map), &prov);
    assert_eq!(resolved[0].transition_id, Some(t));
    assert_eq!(resolved[0].transition_name.as_deref(), Some("stall"));
    assert_eq!(resolved[0].delay.as_deref(), Some("2.0"));
    assert_eq!(resolved[0].loc, loc);
}

#[test]
fn unnotified_wait_sink_is_deadlock_across_explorer_timed_and_backend() {
    let loc = Location::DslSpan(Span::new(FileId(4), 1, 1, 1, 10));
    let mut net = PnModule::new("wait_sink_net", [Profile::Pt, Profile::Time]);
    let s = net.add_place("start", PlaceRole::Control, None, 1, None, loc.clone());
    let w = net.add_place("wait_p", PlaceRole::Wait, None, 0, None, loc.clone());
    let t = net.add_transition(
        "t_wait",
        ActionLabel::Sync {
            op: "wait".into(),
            resource: "cv".into(),
        },
        None,
        Vec::new(),
        RwFootprint::default(),
        loc,
    );
    net.transitions[t].time_window = Some((1, 2));
    net.add_arc(s, t, ArcDir::In, 1);
    net.add_arc(w, t, ArcDir::Out, 1);

    let g = concir_pn::explore_pn(&net, concir_pn::ExplorationBounds::default());
    assert!(
        !g.deadlock_states.is_empty(),
        "explore_pn must report unnotified Wait sink as deadlock"
    );
    let timed = analyze_timed_state_classes(&net, 1_000);
    assert!(
        matches!(timed.verdict, Verdict::Fail { .. }),
        "timed analysis must report unnotified Wait sink as deadlock: {timed:?}"
    );
    let timed_backend =
        run_pn_backend(&net, &BuiltinLpnBackend::default(), &concir_deadlock_query(&net));
    assert_eq!(
        timed_backend.raw_verdict, "unknown",
        "untimed BuiltinLpnBackend must abstain on timed net: {timed_backend:?}"
    );
    let mut untimed = net.clone();
    untimed.profiles.retain(|p| *p != Profile::Time);
    untimed.transitions[t].time_window = None;
    let backend = run_pn_backend(
        &untimed,
        &BuiltinLpnBackend::default(),
        &concir_deadlock_query(&untimed),
    );
    assert_eq!(backend.raw_verdict, "violated");
    assert!(
        matches!(backend.verdict, Verdict::Fail { .. }),
        "BuiltinLpnBackend must report unnotified Wait sink as deadlock: {backend:?}"
    );
}

#[test]
fn deadlock_query_exempts_control_end_and_resources_while_raw_deadlock_flags_them() {
    let loc = Location::DslSpan(Span::new(FileId(5), 1, 1, 1, 12));
    let mut net = PnModule::new("clean_terminal_net", [Profile::Pt]);
    let s = net.add_place("start", PlaceRole::Control, None, 1, None, loc.clone());
    let mtx = net.add_place("mtx", PlaceRole::Mutex, None, 1, Some(1), loc.clone());
    let end = net.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc.clone());
    let t_run = net.add_transition(
        "finish",
        ActionLabel::FnComplete("run".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc,
    );
    net.add_arc(s, t_run, ArcDir::In, 1);
    net.add_arc(mtx, t_run, ArcDir::Read, 1);
    net.add_arc(end, t_run, ArcDir::Out, 1);

    let scoped = run_pn_backend(
        &net,
        &BuiltinLpnBackend::default(),
        &concir_deadlock_query(&net),
    );
    assert_eq!(scoped.raw_verdict, "satisfied");
    assert_eq!(scoped.verdict, Verdict::Pass);

    let raw = run_pn_backend(&net, &BuiltinLpnBackend::default(), &QuerySpec::DeadlockFreedom);
    assert_eq!(raw.raw_verdict, "violated");
    assert!(matches!(raw.verdict, Verdict::Fail { .. }));
}
