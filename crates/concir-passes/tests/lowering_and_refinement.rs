use std::fs;
use std::path::Path;

use concir_core::interfaces::DialectVerifier;
use concir_core::loc::FileId;
use concir_core::verdict::Verdict;
use concir_dsl::parse_str;
use concir_passes::{extract_design_cs, lower_design_to_pn, lower_req_to_pn};
use concir_pn::{
    check_pn_refinement, explore_pn, verify_pn_obligations, AlphabetFilter, ExplorationBounds,
    RefinementConfig,
};

fn load_example(name: &str) -> concir_dialects::ConcUnit {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join(name);
    let src = fs::read_to_string(&path).expect("read example");
    parse_str(&src, FileId(0)).unwrap_or_else(|e| panic!("parse {name}: {e:?}"))
}

#[test]
fn all_six_benchmarks_lower_and_self_check() {
    let files = [
        "account_transfer.cir",
        "batch_barrier.cir",
        "config_cache.cir",
        "connection_pool.cir",
        "task_handoff.cir",
        "visit_counter.cir",
    ];
    let bounds = ExplorationBounds {
        max_states: 10_000,
        max_depth: 64,
    };
    let mut failures = Vec::new();
    for file in files {
        let unit = load_example(file);
        let spec = &unit.specs[0];
        let design = &unit.designs[0];

        let pn_req = lower_req_to_pn(spec).unwrap_or_else(|e| panic!("{file} lower_req: {e:?}"));
        let req_graph = explore_pn(&pn_req, bounds);
        let req_rep = verify_pn_obligations(&pn_req, &req_graph, &spec.verifies);
        if !matches!(req_rep.overall, Verdict::Pass) {
            failures.push(format!("{file} N_req failed: {:?}", req_rep.overall));
        }

        let pn_design = lower_design_to_pn(design, Some(spec))
            .unwrap_or_else(|e| panic!("{file} lower_design: {e:?}"));
        let des_graph = explore_pn(&pn_design, bounds);
        let des_rep = verify_pn_obligations(&pn_design, &des_graph, &design.verifies);
        if !matches!(des_rep.overall, Verdict::Pass) {
            failures.push(format!("{file} N_design verify: {:?}", des_rep.overall));
        }

        let cfg = RefinementConfig {
            alphabet_filter: AlphabetFilter::MilestoneOnly,
            gluing_rules: pn_design.envelope.gluing.clone(),
            ..RefinementConfig::default()
        };
        let ref_rep = check_pn_refinement(&pn_req, &pn_design, &cfg, bounds);
        if !matches!(ref_rep.verdict, Verdict::Pass) {
            failures.push(format!(
                "{file} refinement: {:?} viols={:?} missing={:?}",
                ref_rep.verdict, ref_rep.violations, ref_rep.missing_milestones
            ));
        }
    }
    assert!(failures.is_empty(), "Benchmark failures:\n{}", failures.join("\n"));
}

#[test]
fn adversarial_refinement_catches_order_missing_gluing_and_truncation() {
    let unit = load_example("account_transfer.cir");
    let spec = &unit.specs[0];
    let pn_req = lower_req_to_pn(spec).expect("lower req");

    // 1. Wrong milestone order: emit transfer_ba before transfer_ab on spec that forbids it.
    let order_src = r#"
spec TwoStep {
    state x: 0..=1 = 0
    milestone m1, m2
    role R {
        a -> b when x == 0 {
            x = 1
            emit m1
        }
        b -> c when x == 1 {
            emit m2
        }
    }
}
design BadOrder refines TwoStep {
    mutex mtx { x: 0..=1 = 0 }
    task t {
        lock mtx {
            emit m2
            emit m1
        }
    }
}
"#;
    let bad_order = parse_str(order_src, FileId(1)).expect("parse");
    let r_abs = lower_req_to_pn(&bad_order.specs[0]).expect("lower abs");
    let r_bad = lower_design_to_pn(&bad_order.designs[0], Some(&bad_order.specs[0])).expect("lower bad");
    let rep = check_pn_refinement(&r_abs, &r_bad, &RefinementConfig::default(), ExplorationBounds::default());
    assert!(matches!(rep.verdict, Verdict::Fail { .. }), "{rep:?}");
    assert!(rep.violations.iter().any(|v| v.kind == "unexpected_milestone_order"));

    // 2. Missing milestone (trivial pruning).
    let missing_src = r#"
spec TwoStep {
    state x: 0..=1 = 0
    milestone m1, m2
    role R {
        a -> b when x == 0 { x = 1; emit m1 }
        b -> c when x == 1 { emit m2 }
    }
}
design EmptyImpl refines TwoStep {
    task t {
        return
    }
}
"#;
    let missing = parse_str(missing_src, FileId(2)).expect("parse");
    let m_abs = lower_req_to_pn(&missing.specs[0]).expect("lower abs");
    let m_imp = lower_design_to_pn(&missing.designs[0], Some(&missing.specs[0])).expect("lower imp");
    let rep = check_pn_refinement(&m_abs, &m_imp, &RefinementConfig::default(), ExplorationBounds::default());
    assert!(matches!(rep.verdict, Verdict::Fail { .. }), "{rep:?}");
    assert!(rep.violations.iter().any(|v| v.kind == "missing_milestone_capability"));

    // 3. Broken state gluing.
    let glue_src = r#"
spec S {
    state x: 0..=2 = 0
    milestone tick
    role R {
        a -> b when x == 0 {
            x = 1
            emit tick
        }
    }
}
design BadGlue refines S {
    mutex mtx { v: 0..=2 = 0 }
    glue S.x == mtx.v
    task t {
        lock mtx {
            mtx.v = 2
            emit tick
        }
    }
}
"#;
    let glue_u = parse_str(glue_src, FileId(3)).expect("parse");
    let g_abs = lower_req_to_pn(&glue_u.specs[0]).expect("lower abs");
    let g_imp = lower_design_to_pn(&glue_u.designs[0], Some(&glue_u.specs[0])).expect("lower imp");
    let cfg = RefinementConfig {
        gluing_rules: g_imp.envelope.gluing.clone(),
        ..RefinementConfig::default()
    };
    let rep = check_pn_refinement(&g_abs, &g_imp, &cfg, ExplorationBounds::default());
    assert!(matches!(rep.verdict, Verdict::Fail { .. }), "{rep:?}");
    assert!(rep.violations.iter().any(|v| v.kind == "gluing_violation"));

    // 4. Truncated exploration MUST return Unknown, never Pass.
    let pn_design = lower_design_to_pn(&unit.designs[0], Some(spec)).expect("lower design");
    let tiny = ExplorationBounds {
        max_states: 2,
        max_depth: 10,
    };
    let trunc_rep = check_pn_refinement(&pn_req, &pn_design, &RefinementConfig::default(), tiny);
    assert!(matches!(trunc_rep.verdict, Verdict::Unknown { .. }), "{trunc_rep:?}");
    assert!(!trunc_rep.complete);
}

#[test]
fn extract_design_cs_produces_valid_init_and_sections() {
    let unit = load_example("account_transfer.cir");
    let cs = extract_design_cs(&unit.designs[0]);
    assert!(cs.verify_dialect().is_empty());
    assert_eq!(cs.initializations.len(), 2);
    assert!(!cs.sections.is_empty());
}
