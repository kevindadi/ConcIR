//! Command implementations for `concir`.

use std::fs;
use std::path::Path;

use concir_codegen::{emit_anchor_crate, write_crate_to_dir};
use concir_core::interfaces::DialectVerifier;
use concir_core::loc::FileId;
use concir_core::verdict::{Verdict, VerifyReport};
use concir_dialects::{diff_requirements, ConcUnit};
use concir_dsl::{format_unit, parse_str};
use concir_passes::{extract_design_cs, lower_design_to_pn, lower_req_to_pn};
use concir_pn::{
    check_pn_refinement, explore_pn, export_dot, export_external, export_pnml,
    strip_to_pt_profile, verify_pn_obligations, AlphabetFilter, ExplorationBounds, ExternalFormat,
    RefinementConfig,
};
use concir_repair::{repair_lock_order, AutoRepairOutcome, GateDecision, RepairSession};
use concir_smt::{verify_domain_invariants, SolverKind};

pub fn dispatch(cmd: &str, args: &[String]) -> u8 {
    match cmd {
        "fmt" => cmd_fmt(args),
        "check" => cmd_check(args),
        "lower" => crate::code_commands::cmd_lower(args),
        "export-pn" => cmd_export_pn(args),
        "analyze-pn" => crate::code_commands::cmd_analyze_pn(args),
        "verify-req" => cmd_verify_req(args),
        "verify-design" => cmd_verify_design(args),
        "verify-domain" => cmd_verify_domain(args),
        "repair-auto" => cmd_repair_auto(args),
        "advise" => crate::code_commands::cmd_advise(args),
        "validate-patch" => cmd_validate_patch(args),
        "diff-requirements" => cmd_diff_requirements(args),
        "codegen" => cmd_codegen(args),
        "analyze-crate" => crate::code_commands::cmd_analyze_crate(args),
        "verify-refinement" => crate::code_commands::cmd_verify_refinement(args),
        "bench" => crate::code_commands::cmd_bench(args),
        "mcp-schema" => crate::code_commands::cmd_mcp_schema(),
        other => {
            eprintln!("unknown command '{other}' (run with --help)");
            2
        }
    }
}

pub(crate) fn load_unit(path: &str) -> Result<ConcUnit, u8> {
    let src = fs::read_to_string(path).map_err(|e| {
        eprintln!("failed reading '{path}': {e}");
        2u8
    })?;
    parse_str(&src, FileId(0)).map_err(|diags| {
        println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
        2u8
    })
}

pub(crate) fn flag_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

pub(crate) fn parse_solver(args: &[String]) -> SolverKind {
    match flag_value(args, "--solver").unwrap_or("auto") {
        "z3" => SolverKind::Z3,
        "cvc5" => SolverKind::Cvc5,
        _ => SolverKind::Auto,
    }
}

pub(crate) fn verdict_exit(v: &Verdict) -> u8 {
    match v {
        Verdict::Pass => 0,
        Verdict::Fail { .. } => 1,
        Verdict::Unknown { .. } => 3,
    }
}

fn cmd_fmt(args: &[String]) -> u8 {
    let Some(path) = args.first() else {
        eprintln!("usage: concir fmt <file.cir>");
        return 2;
    };
    match load_unit(path) {
        Ok(unit) => {
            print!("{}", format_unit(&unit));
            0
        }
        Err(code) => code,
    }
}

fn cmd_check(args: &[String]) -> u8 {
    let Some(path) = args.first() else {
        eprintln!("usage: concir check <file.cir>");
        return 2;
    };
    let Ok(unit) = load_unit(path) else { return 2 };
    let report = VerifyReport::from_diagnostics(unit.verify_dialect());
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    if report.valid { 0 } else { 1 }
}

fn cmd_export_pn(args: &[String]) -> u8 {
    let Some(path) = args.first() else {
        eprintln!(
            "usage: concir export-pn <file.cir> [--format json|unipn-json|dot|pnml|tina|lola|romeo|tapaal|oris] [--profile pt|full] [--target req|design] [--with-meta]"
        );
        return 2;
    };
    let Ok(unit) = load_unit(path) else { return 2 };
    let target = flag_value(args, "--target").unwrap_or("design");
    let format = flag_value(args, "--format").unwrap_or("json");
    let profile = flag_value(args, "--profile").unwrap_or("full");
    let with_meta = args.iter().any(|a| a == "--with-meta");

    let raw_net = if target == "req" {
        let Some(spec) = unit.specs.first() else {
            eprintln!("no spec block in '{path}'");
            return 2;
        };
        lower_req_to_pn(spec)
    } else {
        let Some(design) = unit.designs.first() else {
            eprintln!("no design block in '{path}'");
            return 2;
        };
        let refined = design.refines.as_ref().and_then(|p| unit.find_spec(p));
        lower_design_to_pn(design, refined)
    };
    let Ok(mut net) = raw_net else {
        eprintln!("failed lowering to pn");
        return 2;
    };
    if profile == "pt" {
        net = strip_to_pt_profile(&net);
    }
    match format {
        "json" => println!("{}", serde_json::to_string_pretty(&net).unwrap_or_default()),
        "dot" => {
            let dot = export_dot(&net);
            if with_meta {
                let bundle = serde_json::json!({
                    "format": "dot",
                    "content": dot,
                    "degradations": net.envelope.degradations,
                });
                println!("{}", serde_json::to_string_pretty(&bundle).unwrap_or_default());
            } else {
                print!("{dot}");
            }
        }
        "pnml" if !with_meta => {
            let (xml, _deg) = export_pnml(&net);
            print!("{xml}");
        }
        other => {
            let Some(ext_fmt) = ExternalFormat::parse(other) else {
                eprintln!(
                    "unsupported format '{other}' (expected json|unipn-json|dot|pnml|tina|lola|romeo|tapaal|oris)"
                );
                return 2;
            };
            match export_external(&net, ext_fmt) {
                Ok(exported) => {
                    if with_meta {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&exported).unwrap_or_default()
                        );
                    } else {
                        print!("{}", exported.content);
                    }
                }
                Err(diags) => {
                    println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
                    return 2;
                }
            }
        }
    }
    0
}

fn cmd_verify_req(args: &[String]) -> u8 {
    let Some(path) = args.first() else {
        eprintln!("usage: concir verify-req <file.cir>");
        return 2;
    };
    let Ok(unit) = load_unit(path) else { return 2 };
    let Some(spec) = unit.specs.first() else {
        eprintln!("no spec block found");
        return 2;
    };
    let Ok(pn_req) = lower_req_to_pn(spec) else {
        eprintln!("failed lowering spec to pn");
        return 2;
    };
    let graph = explore_pn(&pn_req, ExplorationBounds::default());
    let rep = verify_pn_obligations(&pn_req, &graph, &spec.verifies);
    println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
    verdict_exit(&rep.overall)
}

fn cmd_verify_domain(args: &[String]) -> u8 {
    let Some(path) = args.first() else {
        eprintln!("usage: concir verify-domain <file.cir> [--solver auto|z3|cvc5]");
        return 2;
    };
    let Ok(unit) = load_unit(path) else { return 2 };
    let Some(design) = unit.designs.first() else {
        eprintln!("no design block found");
        return 2;
    };
    let cs = extract_design_cs(design);
    let rep = verify_domain_invariants(&cs, &design.verifies, parse_solver(args));
    println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
    verdict_exit(&rep.overall)
}

fn cmd_verify_design(args: &[String]) -> u8 {
    let Some(path) = args.first() else {
        eprintln!("usage: concir verify-design <file.cir> [--solver auto|z3|cvc5] [--format json|sarif]");
        return 2;
    };
    let format = flag_value(args, "--format").unwrap_or("json");
    if !matches!(format, "json" | "sarif") {
        eprintln!("unsupported format '{format}' (expected json|sarif)");
        return 2;
    }
    let Ok(unit) = load_unit(path) else { return 2 };
    let Some(design) = unit.designs.first() else {
        eprintln!("no design block found");
        return 2;
    };
    let bounds = ExplorationBounds::default();
    let refined = design.refines.as_ref().and_then(|p| unit.find_spec(p));
    let Ok(pn_design) = lower_design_to_pn(design, refined) else {
        eprintln!("failed lowering design");
        return 2;
    };
    let graph = explore_pn(&pn_design, bounds);
    let protocol = verify_pn_obligations(&pn_design, &graph, &design.verifies);

    let refinement = refined.and_then(|spec| {
        let pn_req = lower_req_to_pn(spec).ok()?;
        let cfg = RefinementConfig {
            alphabet_filter: AlphabetFilter::MilestoneOnly,
            gluing_rules: pn_design.envelope.gluing.clone(),
            ..RefinementConfig::default()
        };
        Some(check_pn_refinement(&pn_req, &pn_design, &cfg, bounds))
    });

    let cs = extract_design_cs(design);
    let domain = verify_domain_invariants(&cs, &design.verifies, parse_solver(args));

    let mut overall = protocol.overall.clone();
    if let Some(ref r) = refinement {
        merge_verdict(&mut overall, &r.verdict);
    }
    merge_verdict(&mut overall, &domain.overall);

    let bundle = if format == "sarif" {
        crate::sarif::from_verify_design(&overall, &protocol, refinement.as_ref(), &domain, path)
    } else {
        serde_json::json!({
            "overall": overall,
            "protocol": protocol,
            "refinement": refinement,
            "domain_smt": domain,
        })
    };
    println!("{}", serde_json::to_string_pretty(&bundle).unwrap_or_default());
    verdict_exit(&overall)
}

fn merge_verdict(acc: &mut Verdict, next: &Verdict) {
    match next {
        Verdict::Fail { .. } => {
            if !matches!(acc, Verdict::Fail { .. }) {
                *acc = next.clone();
            }
        }
        Verdict::Unknown { .. } => {
            if matches!(acc, Verdict::Pass) {
                *acc = next.clone();
            }
        }
        Verdict::Pass => {}
    }
}

fn cmd_repair_auto(args: &[String]) -> u8 {
    let Some(path) = args.first() else {
        eprintln!("usage: concir repair-auto <file.cir>");
        return 2;
    };
    let Ok(unit) = load_unit(path) else { return 2 };
    let outcome = repair_lock_order(&unit, ExplorationBounds::default());
    println!("{}", serde_json::to_string_pretty(&outcome).unwrap_or_default());
    match outcome {
        AutoRepairOutcome::AlreadyValid | AutoRepairOutcome::Fixed { .. } => 0,
        AutoRepairOutcome::NeedsLlm { .. } => 1,
    }
}

fn cmd_validate_patch(args: &[String]) -> u8 {
    let (Some(base_p), Some(cand_p)) = (flag_value(args, "--baseline"), flag_value(args, "--candidate")) else {
        eprintln!("usage: concir validate-patch --baseline <base.cir> --candidate <cand.cir> [--freeze <task>]");
        return 2;
    };
    let Ok(base) = load_unit(base_p) else { return 2 };
    let Ok(cand_src) = fs::read_to_string(cand_p) else {
        eprintln!("failed reading '{cand_p}'");
        return 2;
    };
    let mut frozen = Vec::new();
    for w in args.windows(2) {
        if w[0] == "--freeze" {
            frozen.push(w[1].clone());
        }
    }
    let mut session = RepairSession::new(base, frozen, ExplorationBounds::default());
    let decision = session.evaluate_candidate(&cand_src);
    println!("{}", serde_json::to_string_pretty(&decision).unwrap_or_default());
    match decision {
        GateDecision::Accepted { .. } => 0,
        GateDecision::Rejected { .. } => 1,
    }
}

fn cmd_diff_requirements(args: &[String]) -> u8 {
    if args.len() < 2 {
        eprintln!("usage: concir diff-requirements <old.cir> <new.cir>");
        return 2;
    }
    let Ok(old) = load_unit(&args[0]) else { return 2 };
    let Ok(new) = load_unit(&args[1]) else { return 2 };
    let rep = diff_requirements(&old, &new);
    println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
    if rep.preservation_safe { 0 } else { 1 }
}

fn cmd_codegen(args: &[String]) -> u8 {
    let (Some(path), Some(out_dir)) = (args.first(), flag_value(args, "--out")) else {
        eprintln!("usage: concir codegen <file.cir> --out <dir>");
        return 2;
    };
    let Ok(unit) = load_unit(path) else { return 2 };
    let Some(design) = unit.designs.first() else {
        eprintln!("no design block found");
        return 2;
    };
    let generated = emit_anchor_crate(design);
    if let Err(e) = write_crate_to_dir(&generated, Path::new(out_dir)) {
        eprintln!("failed writing generated crate: {e}");
        return 2;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&generated.provenance).unwrap_or_default()
    );
    0
}
