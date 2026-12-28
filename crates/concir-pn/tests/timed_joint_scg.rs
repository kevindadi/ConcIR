use concir_core::expr::{parse_expr, BinaryOp, CoreExpr, Literal};
use concir_core::interfaces::ActionLabel;
use concir_core::loc::{FileId, Location, Span};
use concir_core::ty::Type;
use concir_core::verdict::{ApproximationKind, Verdict};
use concir_pn::{
    analyze_structural_invariants, analyze_timed_higher_order, analyze_timed_state_classes,
    concir_deadlock_query, lift_core_bool_expr, lift_core_expr, lift_core_updates, run_pn_backend,
    ArcDir, ConcirNet, PlaceRole, PnModule, PnUpdate, PnVarDecl, Profile, RwFootprint,
};
use unipn::analysis::tpn::{state_class_graph, TpnSemantics};
use unipn::analysis::{AnalysisConfig, SearchStrategy};
use unipn::{BoolExpr, BuiltinHigherOrderBackend, CmpOp, Expr, Op, PlaceId, QuerySpec, Val};

fn loc(line: u32) -> Location {
    Location::DslSpan(Span::new(FileId(30), line, 1, line, 24))
}

#[test]
fn pure_timed_concir_net_runs_state_class_graph_directly_without_universal_model() {
    let mut net = PnModule::new("pure_timed_race", [Profile::Pt, Profile::Time]);
    let p_start = net.add_place("start", PlaceRole::Control, None, 1, None, loc(1));
    let p_end = net.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc(2));
    let p_dead = net.add_place("dead", PlaceRole::Control, None, 0, None, loc(3));

    let t_fast = net.add_transition(
        "fast_finish",
        ActionLabel::FnComplete("run".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(4),
    );
    let t_slow = net.add_transition(
        "slow_deadlock",
        ActionLabel::Tau,
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(5),
    );
    net.transitions[t_fast].time_window = Some((1, 2));
    net.transitions[t_slow].time_window = Some((5, 6));
    net.add_arc(p_start, t_fast, ArcDir::In, 1);
    net.add_arc(p_end, t_fast, ArcDir::Out, 1);
    net.add_arc(p_start, t_slow, ArcDir::In, 1);
    net.add_arc(p_dead, t_slow, ArcDir::Out, 1);

    let (concir, _) = ConcirNet::from_pn_module(&net);
    let (timed_net, deg) = concir.to_timed_schema();
    assert_eq!(deg.overall_approx(), ApproximationKind::Exact);
    let scg = state_class_graph(
        &timed_net,
        concir.initial.clone(),
        TpnSemantics::default(),
        &AnalysisConfig {
            strategy: SearchStrategy::Bfs,
            max_states: 100,
        },
    )
    .expect("direct ConcirTimedSchema SCG");
    assert_eq!(scg.state_count(), 2);

    let rep = analyze_timed_state_classes(&net, 100);
    assert_eq!(rep.verdict, Verdict::Pass);
    assert_eq!(rep.deadlock_classes, 0);
    assert_eq!(rep.degradations.overall_approx(), ApproximationKind::Exact);
}

fn build_joint_race_net(bad_window: (u64, u64), worker_window: (u64, u64)) -> PnModule {
    let mut net = PnModule::new("joint_time_data", [Profile::Pt, Profile::Data, Profile::Time]);
    net.add_var(
        "ready",
        Type::BoundedInt { lo: 0, hi: 1 },
        parse_expr("0").unwrap(),
        loc(1),
    );
    let p_w0 = net.add_place("w0", PlaceRole::Control, None, 1, None, loc(2));
    let p_w1 = net.add_place("w1", PlaceRole::ControlEnd, None, 0, None, loc(3));
    let p_c0 = net.add_place("c0", PlaceRole::Control, None, 1, None, loc(4));
    let p_c_end = net.add_place("c_end", PlaceRole::ControlEnd, None, 0, None, loc(5));
    let p_c_bad = net.add_place("c_bad", PlaceRole::Control, None, 0, None, loc(6));

    let t_worker = net.add_transition(
        "signal_ready",
        ActionLabel::Milestone("ready_set".into()),
        None,
        vec![PnUpdate {
            target: "ready".into(),
            expr: parse_expr("1").unwrap(),
        }],
        RwFootprint {
            reads: Vec::new(),
            writes: vec!["ready".into()],
        },
        loc(7),
    );
    let t_ok = net.add_transition(
        "consume_ok",
        ActionLabel::FnComplete("consumer".into()),
        Some(parse_expr("ready == 1").unwrap()),
        Vec::new(),
        RwFootprint {
            reads: vec!["ready".into()],
            writes: Vec::new(),
        },
        loc(8),
    );
    let t_bad = net.add_transition(
        "premature_deadlock",
        ActionLabel::Milestone("bad_branch".into()),
        Some(parse_expr("ready == 0").unwrap()),
        Vec::new(),
        RwFootprint {
            reads: vec!["ready".into()],
            writes: Vec::new(),
        },
        loc(9),
    );
    net.transitions[t_worker].time_window = Some(worker_window);
    net.transitions[t_ok].time_window = Some((3, 5));
    net.transitions[t_bad].time_window = Some(bad_window);

    net.add_arc(p_w0, t_worker, ArcDir::In, 1);
    net.add_arc(p_w1, t_worker, ArcDir::Out, 1);
    net.add_arc(p_c0, t_ok, ArcDir::In, 1);
    net.add_arc(p_c_end, t_ok, ArcDir::Out, 1);
    net.add_arc(p_c0, t_bad, ArcDir::In, 1);
    net.add_arc(p_c_bad, t_bad, ArcDir::Out, 1);
    net
}

#[test]
fn joint_time_and_data_proves_deadlock_freedom_and_catches_timed_data_deadlock() {
    // Worker signals ready in [1, 2], before premature_deadlock [4, 6] can fire.
    let safe = build_joint_race_net((4, 6), (1, 2));
    let skel = analyze_timed_state_classes(&safe, 1_000);
    assert!(matches!(skel.verdict, Verdict::Unknown { .. }));
    assert_eq!(
        skel.degradations.overall_approx(),
        ApproximationKind::OverApprox
    );

    let joint_ok = analyze_timed_higher_order(&safe, 1_000);
    assert_eq!(joint_ok.verdict, Verdict::Pass);
    assert!(joint_ok.complete);
    assert_eq!(joint_ok.deadlock_classes, 0);

    // Flip windows so premature_deadlock [1, 2] fires while ready == 0.
    let buggy = build_joint_race_net((1, 2), (5, 6));
    let joint_bad = analyze_timed_higher_order(&buggy, 1_000);
    assert!(matches!(joint_bad.verdict, Verdict::Fail { .. }));
    assert!(!joint_bad.witness.is_empty());
    assert_eq!(
        joint_bad.witness[0].transition_name.as_deref(),
        Some("premature_deadlock")
    );
    assert_eq!(
        joint_bad.witness[0].label,
        Some(ActionLabel::Milestone("bad_branch".into()))
    );
    assert_eq!(joint_bad.witness[0].loc, loc(9));
}

#[test]
fn joint_time_and_data_reports_unknown_for_unsupported_core_expr() {
    let mut bad_guard = PnModule::new("bad_guard_net", [Profile::Pt, Profile::Data, Profile::Time]);
    let p0 = bad_guard.add_place("p0", PlaceRole::Control, None, 1, None, loc(1));
    let p1 = bad_guard.add_place("p1", PlaceRole::ControlEnd, None, 0, None, loc(2));
    let t0 = bad_guard.add_transition(
        "g_held",
        ActionLabel::Tau,
        Some(parse_expr("held(mtx)").unwrap()),
        Vec::new(),
        RwFootprint::default(),
        loc(3),
    );
    bad_guard.transitions[t0].time_window = Some((1, 2));
    bad_guard.add_arc(p0, t0, ArcDir::In, 1);
    bad_guard.add_arc(p1, t0, ArcDir::Out, 1);

    let guard_rep = analyze_timed_higher_order(&bad_guard, 100);
    assert!(matches!(guard_rep.verdict, Verdict::Unknown { .. }));
    assert!(!guard_rep.complete);
    assert!(guard_rep
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "unlifted_guard_expr"));
    assert_eq!(
        guard_rep.degradations.overall_approx(),
        ApproximationKind::Incomplete
    );

    let mut bad_upd = PnModule::new("bad_upd_net", [Profile::Pt, Profile::Data, Profile::Time]);
    bad_upd.add_var(
        "x",
        Type::BoundedInt { lo: 0, hi: 5 },
        parse_expr("0").unwrap(),
        loc(1),
    );
    let up0 = bad_upd.add_place("p0", PlaceRole::Control, None, 1, None, loc(2));
    let up1 = bad_upd.add_place("p1", PlaceRole::ControlEnd, None, 0, None, loc(3));
    let ut0 = bad_upd.add_transition(
        "u_checked",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "x".into(),
            expr: parse_expr("checked_add(x, 1)").unwrap(),
        }],
        RwFootprint::default(),
        loc(4),
    );
    bad_upd.transitions[ut0].time_window = Some((1, 2));
    bad_upd.add_arc(up0, ut0, ArcDir::In, 1);
    bad_upd.add_arc(up1, ut0, ArcDir::Out, 1);

    let upd_rep = analyze_timed_higher_order(&bad_upd, 100);
    assert!(matches!(upd_rep.verdict, Verdict::Unknown { .. }));
    assert!(!upd_rep.complete);
    assert!(upd_rep
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "unlifted_update_expr"));
    assert_eq!(
        upd_rep.degradations.overall_approx(),
        ApproximationKind::Incomplete
    );
}

#[test]
fn core_expr_lifter_supports_arithmetic_comparisons_booleans_enums_and_flat_fields() {
    let vars = vec![
        PnVarDecl {
            name: "x".into(),
            ty: Type::BoundedInt { lo: -10, hi: 10 },
            init: parse_expr("0").unwrap(),
            loc: loc(1),
        },
        PnVarDecl {
            name: "flag".into(),
            ty: Type::Bool,
            init: parse_expr("false").unwrap(),
            loc: loc(2),
        },
        PnVarDecl {
            name: "mode".into(),
            ty: Type::Enum {
                variants: vec!["Idle".into(), "Active".into()],
            },
            init: parse_expr("Idle").unwrap(),
            loc: loc(3),
        },
        PnVarDecl {
            name: "acc.bal".into(),
            ty: Type::BoundedInt { lo: 0, hi: 100 },
            init: parse_expr("5").unwrap(),
            loc: loc(4),
        },
    ];

    assert_eq!(
        lift_core_expr(&parse_expr("x + -2").unwrap(), &vars),
        Some(Expr::BinOp {
            op: Op::Add,
            lhs: Box::new(Expr::var("x")),
            rhs: Box::new(Expr::const_int(-2)),
        })
    );
    assert_eq!(
        lift_core_expr(&parse_expr("Active").unwrap(), &vars),
        Some(Expr::Lit(Val::enum_val("Active")))
    );
    assert_eq!(
        lift_core_expr(&parse_expr("acc.bal").unwrap(), &vars),
        Some(Expr::var("acc.bal"))
    );
    assert_eq!(
        lift_core_bool_expr(&parse_expr("flag && acc.bal >= 1").unwrap(), &vars),
        Some(BoolExpr::And(
            Box::new(BoolExpr::Cmp {
                op: CmpOp::Eq,
                lhs: Box::new(Expr::var("flag")),
                rhs: Box::new(Expr::Lit(Val::bool(true))),
            }),
            Box::new(BoolExpr::Cmp {
                op: CmpOp::Ge,
                lhs: Box::new(Expr::var("acc.bal")),
                rhs: Box::new(Expr::const_int(1)),
            }),
        ))
    );
    assert_eq!(
        lift_core_updates(
            &[PnUpdate {
                target: "x".into(),
                expr: parse_expr("x + 1").unwrap(),
            }],
            &vars
        )
        .map(|u| u.len()),
        Some(1)
    );

    // Reject unsupported constructs soundly.
    let overflow = CoreExpr::Lit(Literal::Int(i128::from(i64::MAX) + 1));
    assert_eq!(lift_core_expr(&overflow, &vars), None);
    let checked = CoreExpr::Binary {
        op: BinaryOp::CheckedAdd,
        lhs: Box::new(CoreExpr::Ident("x".into())),
        rhs: Box::new(CoreExpr::Lit(Literal::Int(1))),
    };
    assert_eq!(lift_core_expr(&checked, &vars), None);
    assert_eq!(
        lift_core_bool_expr(&parse_expr("held(mtx)").unwrap(), &vars),
        None
    );

    // Reject duplicate simultaneous update targets instead of silently overwriting.
    assert_eq!(
        lift_core_updates(
            &[
                PnUpdate {
                    target: "x".into(),
                    expr: parse_expr("x + 1").unwrap(),
                },
                PnUpdate {
                    target: "x".into(),
                    expr: parse_expr("x + 2").unwrap(),
                },
            ],
            &vars
        ),
        None
    );

    // Verify CoreExpr::Path(["a", "b"]) precedence: "a::b" > "a.b" > "b" > enum variant "b".
    let path_ab = CoreExpr::Path(vec!["a".into(), "b".into()]);
    let var_colon = PnVarDecl {
        name: "a::b".into(),
        ty: Type::Int,
        init: parse_expr("0").unwrap(),
        loc: loc(10),
    };
    let var_dot = PnVarDecl {
        name: "a.b".into(),
        ty: Type::Int,
        init: parse_expr("0").unwrap(),
        loc: loc(11),
    };
    let var_leaf = PnVarDecl {
        name: "b".into(),
        ty: Type::Int,
        init: parse_expr("0").unwrap(),
        loc: loc(12),
    };
    let var_enum = PnVarDecl {
        name: "e".into(),
        ty: Type::Enum {
            variants: vec!["b".into()],
        },
        init: parse_expr("b").unwrap(),
        loc: loc(13),
    };
    assert_eq!(
        lift_core_expr(
            &path_ab,
            &[var_colon.clone(), var_dot.clone(), var_leaf.clone(), var_enum.clone()]
        ),
        Some(Expr::var("a::b"))
    );
    assert_eq!(
        lift_core_expr(
            &path_ab,
            &[var_dot, var_leaf.clone(), var_enum.clone()]
        ),
        Some(Expr::var("a.b"))
    );
    assert_eq!(
        lift_core_expr(&path_ab, &[var_leaf, var_enum.clone()]),
        Some(Expr::var("b"))
    );
    assert_eq!(
        lift_core_expr(&path_ab, &[var_enum]),
        Some(Expr::Lit(Val::enum_val("b")))
    );
}

#[test]
fn joint_time_and_data_flags_bounded_int_domain_overflow_and_div_by_zero_as_unknown() {
    // Case A: out-of-domain BoundedInt update widens to Unknown instead of silently dropping.
    let mut ovf = PnModule::new("domain_overflow", [Profile::Pt, Profile::Data, Profile::Time]);
    ovf.add_var(
        "x",
        Type::BoundedInt { lo: 0, hi: 2 },
        parse_expr("0").unwrap(),
        loc(1),
    );
    let p0 = ovf.add_place("p0", PlaceRole::Control, None, 1, None, loc(2));
    let p_end = ovf.add_place("p_end", PlaceRole::ControlEnd, None, 0, None, loc(3));
    let p_dead = ovf.add_place("p_dead", PlaceRole::Control, None, 0, None, loc(4));
    let t_safe = ovf.add_transition(
        "safe_finish",
        ActionLabel::FnComplete("run".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(5),
    );
    let t_ovf = ovf.add_transition(
        "overflow_deadlock",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "x".into(),
            expr: parse_expr("x + 10").unwrap(),
        }],
        RwFootprint {
            reads: vec!["x".into()],
            writes: vec!["x".into()],
        },
        loc(6),
    );
    ovf.transitions[t_safe].time_window = Some((1, 2));
    ovf.transitions[t_ovf].time_window = Some((1, 2));
    ovf.add_arc(p0, t_safe, ArcDir::In, 1);
    ovf.add_arc(p_end, t_safe, ArcDir::Out, 1);
    ovf.add_arc(p0, t_ovf, ArcDir::In, 1);
    ovf.add_arc(p_dead, t_ovf, ArcDir::Out, 1);

    let ovf_rep = analyze_timed_higher_order(&ovf, 100);
    assert!(matches!(ovf_rep.verdict, Verdict::Unknown { .. }));
    assert!(!ovf_rep.complete);
    assert!(ovf_rep
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "domain_widened_to_unknown"));
    assert_eq!(
        ovf_rep.degradations.overall_approx(),
        ApproximationKind::OverApprox
    );

    // Case B: division by zero produces Unknown even when no guard reads x.
    let mut div0 = PnModule::new("div_by_zero", [Profile::Pt, Profile::Data, Profile::Time]);
    div0.add_var(
        "x",
        Type::BoundedInt { lo: 0, hi: 5 },
        parse_expr("0").unwrap(),
        loc(1),
    );
    let dp0 = div0.add_place("p0", PlaceRole::Control, None, 1, None, loc(2));
    let dp_end = div0.add_place("p_end", PlaceRole::ControlEnd, None, 0, None, loc(3));
    let dt = div0.add_transition(
        "div_zero_step",
        ActionLabel::FnComplete("run".into()),
        None,
        vec![PnUpdate {
            target: "x".into(),
            expr: parse_expr("1 / 0").unwrap(),
        }],
        RwFootprint {
            reads: Vec::new(),
            writes: vec!["x".into()],
        },
        loc(4),
    );
    div0.transitions[dt].time_window = Some((1, 2));
    div0.add_arc(dp0, dt, ArcDir::In, 1);
    div0.add_arc(dp_end, dt, ArcDir::Out, 1);

    let div0_rep = analyze_timed_higher_order(&div0, 100);
    assert!(matches!(div0_rep.verdict, Verdict::Unknown { .. }));
    assert!(!div0_rep.complete);
    assert!(div0_rep
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "unknown_data_value"));
    assert_eq!(
        div0_rep.degradations.overall_approx(),
        ApproximationKind::Incomplete
    );
}

#[test]
fn timed_analyses_catch_mid_exploration_dbm_overflow_as_unknown() {
    let mut net = PnModule::new("mid_dbm_overflow", [Profile::Pt, Profile::Time]);
    let p0 = net.add_place("p0", PlaceRole::Control, None, 1, None, loc(1));
    let p1 = net.add_place("p1", PlaceRole::Control, None, 0, None, loc(2));
    let p_dead = net.add_place("p_dead", PlaceRole::Control, None, 0, None, loc(3));
    let t1 = net.add_transition(
        "enable_huge_window",
        ActionLabel::Tau,
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(4),
    );
    let t2 = net.add_transition(
        "huge_window_deadlock",
        ActionLabel::Tau,
        None,
        Vec::new(),
        RwFootprint::default(),
        loc(5),
    );
    net.transitions[t1].time_window = Some((0, 1));
    net.transitions[t2].time_window = Some((0, (i64::MAX as u64) + 1));
    net.add_arc(p0, t1, ArcDir::In, 1);
    net.add_arc(p1, t1, ArcDir::Out, 1);
    net.add_arc(p1, t2, ArcDir::In, 1);
    net.add_arc(p_dead, t2, ArcDir::Out, 1);

    let scg_rep = analyze_timed_state_classes(&net, 100);
    assert!(matches!(scg_rep.verdict, Verdict::Unknown { .. }));
    assert!(!scg_rep.complete);
    assert!(scg_rep
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "dbm_clock_overflow"));
    assert_eq!(
        scg_rep.degradations.overall_approx(),
        ApproximationKind::Incomplete
    );

    let ho_rep = analyze_timed_higher_order(&net, 100);
    assert!(matches!(ho_rep.verdict, Verdict::Unknown { .. }));
    assert!(!ho_rep.complete);
    assert!(ho_rep
        .boundary
        .reasons
        .iter()
        .any(|r| r.kind == "dbm_clock_overflow"));
    assert_eq!(
        ho_rep.degradations.overall_approx(),
        ApproximationKind::Incomplete
    );
}

#[test]
fn higher_order_backend_proves_data_net_and_fails_closed_on_unlifted_update() {
    // (a) Deadlock-free bounded Data net passes via BuiltinHigherOrderBackend.
    let mut safe = PnModule::new("ho_safe", [Profile::Pt, Profile::Data]);
    safe.add_var(
        "n",
        Type::BoundedInt { lo: 0, hi: 2 },
        parse_expr("0").unwrap(),
        loc(1),
    );
    let sp0 = safe.add_place("start", PlaceRole::Control, None, 1, None, loc(2));
    let sp_end = safe.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc(3));
    let st = safe.add_transition(
        "advance",
        ActionLabel::FnComplete("run".into()),
        Some(parse_expr("n < 2").unwrap()),
        vec![PnUpdate {
            target: "n".into(),
            expr: parse_expr("n + 1").unwrap(),
        }],
        RwFootprint::default(),
        loc(4),
    );
    safe.add_arc(sp0, st, ArcDir::In, 1);
    safe.add_arc(sp_end, st, ArcDir::Out, 1);
    let safe_rep = run_pn_backend(
        &safe,
        &BuiltinHigherOrderBackend::default(),
        &concir_deadlock_query(&safe),
    );
    assert_eq!(safe_rep.verdict, Verdict::Pass);

    // (b) Deadlocking Data net fails with resolved witness Location.
    let mut bad = PnModule::new("ho_deadlock", [Profile::Pt, Profile::Data]);
    bad.add_var(
        "n",
        Type::BoundedInt { lo: 0, hi: 2 },
        parse_expr("0").unwrap(),
        loc(10),
    );
    let bp0 = bad.add_place("start", PlaceRole::Control, None, 1, None, loc(11));
    let bp1 = bad.add_place("mid", PlaceRole::Control, None, 0, None, loc(12));
    let bp_end = bad.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc(13));
    let bt1 = bad.add_transition(
        "step_one",
        ActionLabel::Tau,
        None,
        vec![PnUpdate {
            target: "n".into(),
            expr: parse_expr("1").unwrap(),
        }],
        RwFootprint::default(),
        loc(14),
    );
    let bt2 = bad.add_transition(
        "blocked_finish",
        ActionLabel::FnComplete("run".into()),
        Some(parse_expr("n == 2").unwrap()),
        Vec::new(),
        RwFootprint::default(),
        loc(15),
    );
    bad.add_arc(bp0, bt1, ArcDir::In, 1);
    bad.add_arc(bp1, bt1, ArcDir::Out, 1);
    bad.add_arc(bp1, bt2, ArcDir::In, 1);
    bad.add_arc(bp_end, bt2, ArcDir::Out, 1);
    let bad_rep = run_pn_backend(
        &bad,
        &BuiltinHigherOrderBackend::default(),
        &concir_deadlock_query(&bad),
    );
    assert!(matches!(bad_rep.verdict, Verdict::Fail { .. }));
    assert!(!bad_rep.witness.is_empty());
    assert_eq!(bad_rep.witness.last().unwrap().loc, loc(14));

    // (c) Unlifted CheckedAdd update fails closed to Unknown (never false Pass/Fail).
    let mut unlifted = PnModule::new("ho_unlifted", [Profile::Pt, Profile::Data]);
    unlifted.add_var(
        "n",
        Type::BoundedInt { lo: 0, hi: 2 },
        parse_expr("0").unwrap(),
        loc(20),
    );
    let up0 = unlifted.add_place("start", PlaceRole::Control, None, 1, None, loc(21));
    let up_end = unlifted.add_place("end", PlaceRole::ControlEnd, None, 0, None, loc(22));
    let ut = unlifted.add_transition(
        "checked_step",
        ActionLabel::FnComplete("run".into()),
        None,
        vec![PnUpdate {
            target: "n".into(),
            expr: CoreExpr::Binary {
                op: BinaryOp::CheckedAdd,
                lhs: Box::new(CoreExpr::Ident("n".into())),
                rhs: Box::new(CoreExpr::Lit(Literal::Int(1))),
            },
        }],
        RwFootprint::default(),
        loc(23),
    );
    unlifted.add_arc(up0, ut, ArcDir::In, 1);
    unlifted.add_arc(up_end, ut, ArcDir::Out, 1);
    let unk_rep = run_pn_backend(
        &unlifted,
        &BuiltinHigherOrderBackend::default(),
        &concir_deadlock_query(&unlifted),
    );
    assert!(
        matches!(&unk_rep.verdict, Verdict::Unknown { boundary, .. } if boundary.reasons.iter().any(|r| r.kind == "unlifted_update_expr")),
        "expected unlifted_update_expr Unknown verdict, got {:?}",
        unk_rep.verdict
    );
    assert_eq!(
        unk_rep.degradations.overall_approx(),
        ApproximationKind::Incomplete
    );

    // Even when an OverApprox degradation is already present, a Data-capable backend
    // must still fail closed on unlifted updates instead of proving PlaceBound.
    unlifted.envelope.degradations.push(
        "prior_pass",
        ApproximationKind::OverApprox,
        "synthetic over-approximation",
        loc(24),
    );
    let pb_rep = run_pn_backend(
        &unlifted,
        &BuiltinHigherOrderBackend::default(),
        &QuerySpec::PlaceBound {
            place: PlaceId(up_end),
        },
    );
    assert!(
        matches!(&pb_rep.verdict, Verdict::Unknown { boundary, .. } if boundary.reasons.iter().any(|r| r.kind == "unlifted_update_expr")),
        "expected unlifted_update_expr Unknown verdict even with OverApprox, got {:?}",
        pb_rep.verdict
    );

    // (d) Direct schema-generic structural invariants preserve mutex bounds & semiflows.
    let mut mutex_net = PnModule::new("schema_mutex_inv", [Profile::Pt]);
    let mtx = mutex_net.add_place("mtx", PlaceRole::Mutex, None, 1, Some(1), loc(30));
    let idle = mutex_net.add_place("idle", PlaceRole::Control, None, 2, None, loc(31));
    let crit = mutex_net.add_place("crit", PlaceRole::Control, None, 0, None, loc(32));
    let acq = mutex_net.add_transition("acquire", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(33));
    let rel = mutex_net.add_transition("release", ActionLabel::Tau, None, Vec::new(), RwFootprint::default(), loc(34));
    mutex_net.add_arc(idle, acq, ArcDir::In, 1);
    mutex_net.add_arc(mtx, acq, ArcDir::In, 1);
    mutex_net.add_arc(crit, acq, ArcDir::Out, 1);
    mutex_net.add_arc(crit, rel, ArcDir::In, 1);
    mutex_net.add_arc(idle, rel, ArcDir::Out, 1);
    mutex_net.add_arc(mtx, rel, ArcDir::Out, 1);

    let inv = analyze_structural_invariants(&mutex_net, 10_000);
    assert!(inv.complete);
    assert!(inv.p_semiflows.len() >= 2);
    assert!(!inv.t_semiflows.is_empty());
    assert_eq!(inv.place_upper_bounds.get("mtx"), Some(&1));
    assert_eq!(inv.place_upper_bounds.get("crit"), Some(&1));
    assert_eq!(inv.place_upper_bounds.get("idle"), Some(&2));
}
