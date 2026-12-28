//! Command implementations for `concir`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use concir_core::interfaces::DialectVerifier;
use concir_core::loc::FileId;
use concir_core::verdict::{Severity, Verdict, VerifyReport};
use concir_dialects::spec::VerifyBlock;
use concir_dialects::{diff_requirements, ConcUnit};
use concir_dsl::{format_unit, parse_str};
use concir_passes::{
    emit_agent_prompt, extract_design_cs, lower_design_to_pn, lower_req_to_pn,
    write_prompt_artifacts,
};
use concir_pn::{
    check_pn_refinement, concir_por_visible_for_blocks, explore_pn, explore_pn_with_por,
    export_dot, export_external, strip_to_pt_profile, verify_pn_obligations, AlphabetFilter,
    ExplorationBounds, ExploredGraph, ExternalFormat, PnModule, RefinementConfig,
};
use concir_repair::{repair_lock_order, AutoRepairOutcome, GateDecision, RepairSession};
use concir_smt::{verify_domain_invariants_with_options, SolverKind};
use unipn::analysis::PorPreservation;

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
        "prompt" => cmd_prompt(args),
        "analyze-crate" => crate::code_commands::cmd_analyze_crate(args),
        "verify-refinement" => crate::code_commands::cmd_verify_refinement(args),
        "bench" => crate::code_commands::cmd_bench(args),
        "mcp-schema" => crate::code_commands::cmd_mcp_schema(args),
        other => {
            eprintln!("unknown command '{other}' (run with --help)");
            2
        }
    }
}

pub(crate) struct ParsedArgs {
    pub positionals: Vec<String>,
    pub values: BTreeMap<String, String>,
    pub multi_values: BTreeMap<String, Vec<String>>,
    pub flags: BTreeSet<String>,
}

impl ParsedArgs {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    pub fn get_multi(&self, name: &str) -> Vec<String> {
        self.multi_values.get(name).cloned().unwrap_or_default()
    }

    pub fn has(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

pub(crate) fn parse_args(
    args: &[String],
    value_flags: &[&str],
    multi_value_flags: &[&str],
    bool_flags: &[&str],
) -> Result<ParsedArgs, String> {
    let mut parsed = ParsedArgs {
        positionals: Vec::new(),
        values: BTreeMap::new(),
        multi_values: BTreeMap::new(),
        flags: BTreeSet::new(),
    };
    let mut i = 0;
    let mut after_sep = false;
    while i < args.len() {
        let arg = &args[i];
        if after_sep {
            parsed.positionals.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            after_sep = true;
            i += 1;
            continue;
        }
        if bool_flags.contains(&arg.as_str()) {
            parsed.flags.insert(arg.clone());
            i += 1;
            continue;
        }
        if value_flags.contains(&arg.as_str()) {
            let Some(val) = args.get(i + 1) else {
                return Err(format!("missing value for option '{arg}'"));
            };
            if val.starts_with("--") {
                return Err(format!("missing value for option '{arg}' (got '{val}')"));
            }
            if parsed.values.contains_key(arg) {
                return Err(format!("duplicate option '{arg}'"));
            }
            parsed.values.insert(arg.clone(), val.clone());
            i += 2;
            continue;
        }
        if multi_value_flags.contains(&arg.as_str()) {
            let Some(val) = args.get(i + 1) else {
                return Err(format!("missing value for option '{arg}'"));
            };
            if val.starts_with("--") {
                return Err(format!("missing value for option '{arg}' (got '{val}')"));
            }
            parsed
                .multi_values
                .entry(arg.clone())
                .or_default()
                .push(val.clone());
            i += 2;
            continue;
        }
        if arg.starts_with('-') && arg != "-" {
            return Err(format!("unknown flag '{arg}'"));
        }
        parsed.positionals.push(arg.clone());
        i += 1;
    }
    Ok(parsed)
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

pub(crate) fn parse_solver_opt(raw: Option<&str>) -> Result<SolverKind, u8> {
    match raw.unwrap_or("auto") {
        "auto" => Ok(SolverKind::Auto),
        "z3" => Ok(SolverKind::Z3),
        "cvc5" => Ok(SolverKind::Cvc5),
        other => {
            eprintln!("unsupported solver '{other}' (expected auto|z3|cvc5)");
            Err(2)
        }
    }
}

pub(crate) fn verdict_exit(v: &Verdict) -> u8 {
    match v {
        Verdict::Pass => 0,
        Verdict::Fail { .. } => 1,
        Verdict::Unknown { .. } => 3,
    }
}

fn has_dialect_errors(unit: &ConcUnit) -> Result<(), u8> {
    let diags = unit.verify_dialect();
    if diags.iter().any(|d| d.severity == Severity::Error) {
        println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
        return Err(2);
    }
    Ok(())
}

fn cmd_fmt(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &[], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir fmt <file.cir>");
        return 2;
    }
    match load_unit(&parsed.positionals[0]) {
        Ok(unit) => {
            print!("{}", format_unit(&unit));
            0
        }
        Err(code) => code,
    }
}

fn cmd_check(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &[], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir check <file.cir>");
        return 2;
    }
    let Ok(unit) = load_unit(&parsed.positionals[0]) else {
        return 2;
    };
    let report = VerifyReport::from_diagnostics(unit.verify_dialect());
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    if report.valid { 0 } else { 1 }
}

fn cmd_export_pn(args: &[String]) -> u8 {
    let parsed = match parse_args(
        args,
        &["--format", "--profile", "--target"],
        &[],
        &["--with-meta"],
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!(
            "usage: concir export-pn <file.cir> [--format json|unipn-json|dot|pnml|tina|lola|romeo|tapaal|oris] [--profile pt|full] [--target req|design] [--with-meta]"
        );
        return 2;
    }
    let path = &parsed.positionals[0];
    let target = parsed.get("--target").unwrap_or("design");
    if !matches!(target, "req" | "design") {
        eprintln!("unsupported target '{target}' (expected req|design)");
        return 2;
    }
    let format = parsed.get("--format").unwrap_or("json");
    let profile = parsed.get("--profile").unwrap_or("full");
    if !matches!(profile, "pt" | "full") {
        eprintln!("unsupported profile '{profile}' (expected pt|full)");
        return 2;
    }
    let with_meta = parsed.has("--with-meta");

    let Ok(unit) = load_unit(path) else { return 2 };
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
        let refined = if let Some(ref p) = design.refines {
            let Some(spec) = unit.find_spec(p) else {
                eprintln!(
                    "design '{}' refines unresolved spec '{}'",
                    design.name,
                    p.join("::")
                );
                return 2;
            };
            Some(spec)
        } else {
            None
        };
        lower_design_to_pn(design, refined)
    };
    let mut net = match raw_net {
        Ok(n) => n,
        Err(diags) => {
            println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
            return 2;
        }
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

fn explore_for_verifies(
    net: &PnModule,
    bounds: ExplorationBounds,
    verifies: &[VerifyBlock],
    use_por: bool,
) -> ExploredGraph {
    if use_por
        && let Some(vis) = concir_por_visible_for_blocks(net, verifies)
    {
        return explore_pn_with_por(net, bounds, PorPreservation::Liveness, &vis);
    }
    explore_pn(net, bounds)
}

fn cmd_verify_req(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &[], &[], &["--por"]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir verify-req <file.cir> [--por]");
        return 2;
    }
    let Ok(unit) = load_unit(&parsed.positionals[0]) else {
        return 2;
    };
    let Some(spec) = unit.specs.first() else {
        eprintln!("no spec block found");
        return 2;
    };
    let pn_req = match lower_req_to_pn(spec) {
        Ok(n) => n,
        Err(diags) => {
            println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
            return 2;
        }
    };
    let graph = explore_for_verifies(
        &pn_req,
        ExplorationBounds::default(),
        &spec.verifies,
        parsed.has("--por"),
    );
    let rep = verify_pn_obligations(&pn_req, &graph, &spec.verifies);
    println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
    verdict_exit(&rep.overall)
}

fn cmd_verify_domain(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--solver"], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir verify-domain <file.cir> [--solver auto|z3|cvc5]");
        return 2;
    }
    let Ok(solver) = parse_solver_opt(parsed.get("--solver")) else {
        return 2;
    };
    let Ok(unit) = load_unit(&parsed.positionals[0]) else {
        return 2;
    };
    let Some(design) = unit.designs.first() else {
        eprintln!("no design block found");
        return 2;
    };
    let mut all_verifies = design.verifies.clone();
    all_verifies.extend(unit.verifies.iter().cloned());
    let cs = extract_design_cs(design);
    let rep = verify_domain_invariants_with_options(&cs, &all_verifies, solver, true);
    println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
    verdict_exit(&rep.overall)
}

fn cmd_verify_design(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--solver", "--format"], &[], &["--por"]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir verify-design <file.cir> [--solver auto|z3|cvc5] [--por] [--format json|sarif]");
        return 2;
    }
    let path = &parsed.positionals[0];
    let format = parsed.get("--format").unwrap_or("json");
    if !matches!(format, "json" | "sarif") {
        eprintln!("unsupported format '{format}' (expected json|sarif)");
        return 2;
    }
    let Ok(solver) = parse_solver_opt(parsed.get("--solver")) else {
        return 2;
    };
    let Ok(unit) = load_unit(path) else { return 2 };
    if has_dialect_errors(&unit).is_err() {
        return 2;
    }
    let Some(design) = unit.designs.first() else {
        eprintln!("no design block found");
        return 2;
    };
    let refined = if let Some(ref p) = design.refines {
        let Some(spec) = unit.find_spec(p) else {
            eprintln!(
                "design '{}' refines unresolved spec '{}'",
                design.name,
                p.join("::")
            );
            return 2;
        };
        Some(spec)
    } else {
        None
    };

    let bounds = ExplorationBounds::default();
    let pn_design = match lower_design_to_pn(design, refined) {
        Ok(n) => n,
        Err(diags) => {
            println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
            return 2;
        }
    };
    let mut all_verifies = design.verifies.clone();
    all_verifies.extend(unit.verifies.iter().cloned());

    let graph = explore_for_verifies(&pn_design, bounds, &all_verifies, parsed.has("--por"));
    let protocol = verify_pn_obligations(&pn_design, &graph, &all_verifies);

    let refinement = if let Some(spec) = refined {
        let pn_req = match lower_req_to_pn(spec) {
            Ok(n) => n,
            Err(diags) => {
                println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
                return 2;
            }
        };
        let cfg = RefinementConfig {
            alphabet_filter: AlphabetFilter::MilestoneOnly,
            gluing_rules: pn_design.envelope.gluing.clone(),
            ..RefinementConfig::default()
        };
        Some(check_pn_refinement(&pn_req, &pn_design, &cfg, bounds))
    } else {
        None
    };

    let cs = extract_design_cs(design);
    let domain = verify_domain_invariants_with_options(&cs, &all_verifies, solver, true);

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
    let parsed = match parse_args(args, &[], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir repair-auto <file.cir>");
        return 2;
    }
    let Ok(unit) = load_unit(&parsed.positionals[0]) else {
        return 2;
    };
    let outcome = repair_lock_order(&unit, ExplorationBounds::default());
    println!("{}", serde_json::to_string_pretty(&outcome).unwrap_or_default());
    match outcome {
        AutoRepairOutcome::AlreadyValid | AutoRepairOutcome::Fixed { .. } => 0,
        AutoRepairOutcome::NeedsLlm { .. } => 1,
    }
}

fn cmd_validate_patch(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--baseline", "--candidate"], &["--freeze"], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if !parsed.positionals.is_empty() {
        eprintln!("unexpected positional argument '{}'", parsed.positionals[0]);
        return 2;
    }
    let (Some(base_p), Some(cand_p)) = (parsed.get("--baseline"), parsed.get("--candidate")) else {
        eprintln!("usage: concir validate-patch --baseline <base.cir> --candidate <cand.cir> [--freeze <task>]");
        return 2;
    };
    let Ok(base) = load_unit(base_p) else { return 2 };
    let Ok(cand_src) = fs::read_to_string(cand_p) else {
        eprintln!("failed reading '{cand_p}'");
        return 2;
    };
    let frozen = parsed.get_multi("--freeze");
    let mut session = RepairSession::new(base, frozen, ExplorationBounds::default());
    let decision = session.evaluate_candidate(&cand_src);
    println!("{}", serde_json::to_string_pretty(&decision).unwrap_or_default());
    match decision {
        GateDecision::Accepted { .. } => 0,
        GateDecision::Rejected { .. } => 1,
    }
}

fn cmd_diff_requirements(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &[], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 2 {
        eprintln!("usage: concir diff-requirements <old.cir> <new.cir>");
        return 2;
    }
    let Ok(old) = load_unit(&parsed.positionals[0]) else {
        return 2;
    };
    let Ok(new) = load_unit(&parsed.positionals[1]) else {
        return 2;
    };
    let rep = diff_requirements(&old, &new);
    println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
    if rep.preservation_safe { 0 } else { 1 }
}

fn cmd_prompt(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--format", "--out", "--crate-dir"], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir prompt <file.cir> [--format markdown|json] [--out <path>] [--crate-dir <dir>]");
        return 2;
    }
    let format = parsed.get("--format").unwrap_or("markdown");
    if !matches!(format, "markdown" | "json") {
        eprintln!("unsupported prompt format '{format}' (expected 'markdown' or 'json')");
        return 2;
    }
    let Ok(unit) = load_unit(&parsed.positionals[0]) else {
        return 2;
    };
    if has_dialect_errors(&unit).is_err() {
        return 2;
    }
    let prompt = match emit_agent_prompt(&unit, Some(&parsed.positionals[0]), parsed.get("--crate-dir")) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if let Some(out) = parsed.get("--out")
        && let Err(e) = write_prompt_artifacts(&prompt, Path::new(out))
    {
        eprintln!("failed writing prompt artifacts: {e}");
        return 2;
    }
    if format == "json" {
        println!("{}", serde_json::to_string_pretty(&prompt).unwrap_or_default());
    } else {
        print!("{}", prompt.markdown);
    }
    0
}
