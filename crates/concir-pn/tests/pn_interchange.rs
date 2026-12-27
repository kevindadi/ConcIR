use concir_core::expr::parse_expr;
use concir_core::interfaces::{ActionLabel, DialectVerifier};
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::{ApproximationKind, PropertyPolarity, SoundnessBoundary, Verdict};
use concir_pn::{
    export_dot, export_pnml, import_pnml, strip_to_pt_profile, ArcDir, PlaceRole, PnModule,
    PnUpdate, Profile, RwFootprint,
};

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
        ApproximationKind::OverApprox
    );

    // OverApprox MUST NOT yield PASS for Liveness or Relational refinement.
    let complete = SoundnessBoundary::complete();
    assert!(matches!(
        Verdict::sound_pass(
            &complete,
            pt.envelope.degradations.overall_approx(),
            PropertyPolarity::Liveness
        ),
        Verdict::Unknown { .. }
    ));
    assert!(matches!(
        Verdict::sound_pass(
            &complete,
            pt.envelope.degradations.overall_approx(),
            PropertyPolarity::Relational
        ),
        Verdict::Unknown { .. }
    ));
    assert_eq!(
        Verdict::sound_pass(
            &complete,
            pt.envelope.degradations.overall_approx(),
            PropertyPolarity::Safety
        ),
        Verdict::Pass
    );

    let (pnml, report) = export_pnml(&net);
    assert_eq!(report.overall_approx(), ApproximationKind::OverApprox);
    let imported = import_pnml(&pnml).expect("import pnml");
    assert!(imported.verify_dialect().is_empty());
    assert_eq!(imported.places.len(), net.places.len());
    assert_eq!(imported.transitions.len(), net.transitions.len());
    assert_eq!(imported.arcs.len(), net.arcs.len());
    assert_eq!(imported.places[0].init_tokens, 1);
}
