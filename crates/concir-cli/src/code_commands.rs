//! M5/M6 CLI commands: `lower`, `advise`, `analyze-crate`, `verify-refinement`, `mcp-schema`.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use concir_core::loc::Location;
use concir_core::verdict::{ApproximationKind, PropertyPolarity, SoundnessBoundary, Verdict};
use concir_passes::{extract_design_cs, lower_design_to_pn, lower_req_to_pn};
use concir_pn::{
    analyze_structural_invariants, analyze_timed_higher_order, analyze_timed_state_classes,
    concir_deadlock_query, concir_higher_order_backend, explore_pn_with_por, reduce_concir_net,
    run_pn_backend, ConcirNet, ExplorationBounds, Profile,
};
use concir_repair::{advise_from_json_report, analyze_rust_crate, verify_code_refinement};
use serde::{Deserialize, Serialize};
use unipn::analysis::PorPreservation;

use crate::commands::{load_unit, parse_args, parse_solver_opt, verdict_exit};

/// Summary of a POR reachability exploration run emitted by `concir analyze-pn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PorAnalyzeSummary {
    pub verdict: Verdict,
    pub states_explored: usize,
    pub transitions_explored: usize,
    pub deadlock_states: Vec<usize>,
    pub terminal_states: Vec<usize>,
    pub truncated: bool,
    pub complete: bool,
    pub boundary: SoundnessBoundary,
}

/// Summary of a schema-generic structural reduction pass emitted by `concir analyze-pn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReduceAnalyzeSummary {
    pub places_before: usize,
    pub places_after: usize,
    pub transitions_before: usize,
    pub transitions_after: usize,
    pub removed_places: usize,
    pub removed_transitions: usize,
    pub rules_applied: Vec<String>,
}

pub fn cmd_lower(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--target"], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir lower <file.cir> [--target req|design|all]");
        return 2;
    }
    let path = &parsed.positionals[0];
    let target = parsed.get("--target").unwrap_or("all");
    if !matches!(target, "req" | "design" | "all") {
        eprintln!("unsupported target '{target}' (expected req|design|all)");
        return 2;
    }
    let Ok(unit) = load_unit(path) else { return 2 };

    if target == "req" && unit.specs.is_empty() {
        eprintln!("no spec block in '{path}'");
        return 2;
    }
    if target == "design" && unit.designs.is_empty() {
        eprintln!("no design block in '{path}'");
        return 2;
    }
    if target == "all" && unit.specs.is_empty() && unit.designs.is_empty() {
        eprintln!("no spec or design block in '{path}'");
        return 2;
    }

    let pn_req = if target == "req" || target == "all" {
        if let Some(s) = unit.specs.first() {
            match lower_req_to_pn(s) {
                Ok(n) => Some(n),
                Err(diags) => {
                    println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
                    return 2;
                }
            }
        } else {
            None
        }
    } else {
        None
    };

    let (pn_design, cs) = if target == "design" || target == "all" {
        if let Some(d) = unit.designs.first() {
            let refined = if let Some(ref p) = d.refines {
                let Some(spec) = unit.find_spec(p) else {
                    eprintln!(
                        "design '{}' refines unresolved spec '{}'",
                        d.name,
                        p.join("::")
                    );
                    return 2;
                };
                Some(spec)
            } else {
                None
            };
            match lower_design_to_pn(d, refined) {
                Ok(n) => (Some(n), Some(extract_design_cs(d))),
                Err(diags) => {
                    println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
                    return 2;
                }
            }
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let bundle = serde_json::json!({
        "schema": "concir-ir/2",
        "pn_req": pn_req,
        "pn_design": pn_design,
        "cs": cs,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&bundle).unwrap_or_default()
    );
    0
}

pub fn cmd_advise(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--baseline", "--format"], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir advise <report.json> --baseline <base.cir> [--format json|markdown]");
        return 2;
    }
    let Some(base_path) = parsed.get("--baseline") else {
        eprintln!("usage: concir advise <report.json> --baseline <base.cir> [--format json|markdown]");
        return 2;
    };
    let format = parsed.get("--format").unwrap_or("json");
    if !matches!(format, "json" | "markdown") {
        eprintln!("unsupported format '{format}' (expected json|markdown)");
        return 2;
    }
    let report_path = &parsed.positionals[0];
    let Ok(base) = load_unit(base_path) else {
        return 2;
    };
    let Ok(report_text) = fs::read_to_string(report_path) else {
        eprintln!("failed reading report '{report_path}'");
        return 2;
    };
    let Ok(report_val): Result<serde_json::Value, _> = serde_json::from_str(&report_text) else {
        eprintln!("invalid JSON report '{report_path}'");
        return 2;
    };
    match advise_from_json_report(&base, &report_val) {
        Some(advice) => {
            if format == "markdown" {
                print!("{}", advice.to_prompt_markdown());
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&advice).unwrap_or_default()
                );
            }
        }
        None => {
            if format == "markdown" {
                println!("No repair needed (verification passed).");
            } else {
                println!("null");
            }
        }
    }
    0
}

pub fn cmd_analyze_crate(args: &[String]) -> u8 {
    let parsed = match parse_args(
        args,
        &["--contract", "--solver", "--format"],
        &[],
        &["--require-init"],
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!("usage: concir analyze-crate <crate_dir> [--contract <verify.cir>] [--require-init] [--solver auto|z3|cvc5] [--format json|sarif]");
        return 2;
    }
    let crate_dir = &parsed.positionals[0];
    let format = parsed.get("--format").unwrap_or("json");
    if !matches!(format, "json" | "sarif") {
        eprintln!("unsupported format '{format}' (expected json|sarif)");
        return 2;
    }
    let contract_path = parsed.get("--contract");
    let contract = match contract_path {
        Some(p) => match load_unit(p) {
            Ok(u) => Some(u),
            Err(c) => return c,
        },
        None => None,
    };
    let require_init = parsed.has("--require-init");
    let Ok(solver) = parse_solver_opt(parsed.get("--solver")) else {
        return 2;
    };
    match analyze_rust_crate(Path::new(crate_dir), contract.as_ref(), require_init, solver) {
        Ok(report) => {
            if format == "sarif" {
                let sarif = crate::sarif::from_code_audit(&report, crate_dir, contract_path);
                println!("{}", serde_json::to_string_pretty(&sarif).unwrap_or_default());
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
            }
            verdict_exit(&report.overall)
        }
        Err(e) => {
            eprintln!("analyze-crate error: {e}");
            2
        }
    }
}

pub fn cmd_verify_refinement(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--spec", "--crate-dir", "--solver", "--format"], &[], &[])
    {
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
    let (Some(spec_path), Some(crate_dir)) = (parsed.get("--spec"), parsed.get("--crate-dir")) else {
        eprintln!("usage: concir verify-refinement --spec <design.cir> --crate-dir <dir> [--solver auto|z3|cvc5] [--format json|sarif]");
        return 2;
    };
    let format = parsed.get("--format").unwrap_or("json");
    if !matches!(format, "json" | "sarif") {
        eprintln!("unsupported format '{format}' (expected json|sarif)");
        return 2;
    }
    let Ok(unit) = load_unit(spec_path) else {
        return 2;
    };
    let Ok(solver) = parse_solver_opt(parsed.get("--solver")) else {
        return 2;
    };
    match verify_code_refinement(&unit, Path::new(crate_dir), solver) {
        Ok(report) => {
            if format == "sarif" {
                let sarif = crate::sarif::from_code_refinement(&report, spec_path, crate_dir);
                println!("{}", serde_json::to_string_pretty(&sarif).unwrap_or_default());
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
            }
            verdict_exit(&report.overall)
        }
        Err(e) => {
            eprintln!("verify-refinement error: {e}");
            2
        }
    }
}

pub fn cmd_analyze_pn(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--target", "--mode", "--backend", "--format"], &[], &[]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if parsed.positionals.len() != 1 {
        eprintln!(
            "usage: concir analyze-pn <file.cir> [--target req|design] [--mode invariants|timed|timed-higher-order|backend|por|reduce|all] [--backend auto|lpn|higher-order] [--format json|sarif]"
        );
        return 2;
    }
    let path = &parsed.positionals[0];
    let format = parsed.get("--format").unwrap_or("json");
    if !matches!(format, "json" | "sarif") {
        eprintln!("unsupported format '{format}' (expected json|sarif)");
        return 2;
    }
    let target = parsed.get("--target").unwrap_or("design");
    if !matches!(target, "req" | "design") {
        eprintln!("unsupported target '{target}' (expected req|design)");
        return 2;
    }
    let mode = parsed.get("--mode").unwrap_or("all");
    if !matches!(
        mode,
        "invariants" | "timed" | "timed-higher-order" | "backend" | "por" | "reduce" | "all"
    ) {
        eprintln!(
            "unsupported mode '{mode}' (expected invariants|timed|timed-higher-order|backend|por|reduce|all)"
        );
        return 2;
    }
    let backend_opt = parsed.get("--backend").unwrap_or("auto");
    if !matches!(backend_opt, "auto" | "lpn" | "higher-order") {
        eprintln!("unsupported backend '{backend_opt}' (expected auto|lpn|higher-order)");
        return 2;
    }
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
    let net = match raw_net {
        Ok(n) => n,
        Err(diags) => {
            println!("{}", serde_json::to_string_pretty(&diags).unwrap_or_default());
            return 2;
        }
    };

    let needs_higher_order = net.profiles.contains(&Profile::Data)
        || net.profiles.contains(&Profile::Color)
        || !net.vars.is_empty()
        || net
            .transitions
            .iter()
            .any(|t| t.guard.is_some() || !t.updates.is_empty());

    let invariants = if matches!(mode, "invariants" | "all") {
        Some(analyze_structural_invariants(&net, 100_000))
    } else {
        None
    };
    let timed = if mode == "timed-higher-order"
        || (matches!(mode, "timed" | "all") && needs_higher_order)
    {
        Some(analyze_timed_higher_order(&net, 20_000))
    } else if matches!(mode, "timed" | "all") {
        Some(analyze_timed_state_classes(&net, 20_000))
    } else {
        None
    };
    let (backend, backend_selected) = if matches!(mode, "backend" | "all") {
        if backend_opt == "higher-order" || (backend_opt == "auto" && needs_higher_order) {
            let rep = run_pn_backend(
                &net,
                &concir_higher_order_backend(20_000),
                &concir_deadlock_query(&net),
            );
            let name = rep.backend.clone();
            (Some(rep), Some(name))
        } else {
            let rep = run_pn_backend(
                &net,
                &unipn::BuiltinLpnBackend::default(),
                &concir_deadlock_query(&net),
            );
            let name = rep.backend.clone();
            (Some(rep), Some(name))
        }
    } else {
        (None, None)
    };
    let por = if matches!(mode, "por" | "all") {
        let g = explore_pn_with_por(
            &net,
            ExplorationBounds::default(),
            PorPreservation::Liveness,
            &BTreeSet::new(),
        );
        let mut por_boundary = g.boundary.clone();
        let approx = net.envelope.degradations.overall_approx();
        let exact_or_ext = matches!(approx, ApproximationKind::Exact | ApproximationKind::Extension);
        let has_semantic_fault = por_boundary
            .reasons
            .iter()
            .any(|r| r.kind != "state_space_truncated");
        let verdict = if !exact_or_ext {
            por_boundary.push_reason(
                "unsound_approximation",
                format!("{approx:?} cannot soundly verify deadlock_free under POR"),
                Location::Unknown,
            );
            Verdict::unknown(
                por_boundary.clone(),
                format!("POR deadlock check inconclusive under {approx:?}"),
            )
        } else if has_semantic_fault {
            Verdict::unknown(
                por_boundary.clone(),
                "POR exploration encountered semantic soundness boundary fault(s)",
            )
        } else if let Some(&first_dead) = g.deadlock_states.first() {
            let trace = g.trace_to(&net, first_dead);
            let loc = trace
                .last()
                .map(|s| s.loc.clone())
                .unwrap_or(Location::Unknown);
            Verdict::fail(
                format!(
                    "POR exploration found {} reachable deadlock state(s): {:?}",
                    g.deadlock_states.len(),
                    g.deadlock_states
                ),
                loc,
            )
        } else {
            Verdict::sound_pass(&por_boundary, approx, PropertyPolarity::Safety)
        };
        Some(PorAnalyzeSummary {
            verdict,
            states_explored: g.states.len(),
            transitions_explored: g.edges.len(),
            deadlock_states: g.deadlock_states,
            terminal_states: g.terminal_states,
            truncated: g.truncated,
            complete: por_boundary.complete,
            boundary: por_boundary,
        })
    } else {
        None
    };
    let reduce = if matches!(mode, "reduce" | "all") {
        let (concir, _) = ConcirNet::from_pn_module(&net);
        let places_before = concir.net.num_places();
        let transitions_before = concir.net.num_transitions();
        let (reduced, out) = reduce_concir_net(&concir, &BTreeSet::new(), &BTreeSet::new());
        Some(ReduceAnalyzeSummary {
            places_before,
            places_after: reduced.net.num_places(),
            transitions_before,
            transitions_after: reduced.net.num_transitions(),
            removed_places: out.removed_places,
            removed_transitions: out.removed_transitions,
            rules_applied: if out.removed_places > 0 || out.removed_transitions > 0 {
                vec!["duplicate_silent_net_transition".to_string()]
            } else {
                Vec::new()
            },
        })
    } else {
        None
    };

    let mut code = 0u8;
    if let Some(ref inv) = invariants
        && !inv.complete
    {
        code = 3;
    }
    for v in [
        timed.as_ref().map(|t| &t.verdict),
        backend.as_ref().map(|b| &b.verdict),
        por.as_ref().map(|p| &p.verdict),
    ]
    .into_iter()
    .flatten()
    {
        match v {
            Verdict::Fail { .. } => code = 1,
            Verdict::Unknown { .. } if code == 0 => code = 3,
            _ => {}
        }
    }

    let bundle = if format == "sarif" {
        crate::sarif::from_analyze_pn(
            target,
            invariants.as_ref(),
            timed.as_ref(),
            backend.as_ref(),
            por.as_ref(),
            reduce.as_ref(),
            path,
        )
    } else {
        serde_json::json!({
            "target": target,
            "mode": mode,
            "backend_selected": backend_selected,
            "invariants": invariants,
            "timed": timed,
            "backend": backend,
            "por": por,
            "reduce": reduce,
        })
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&bundle).unwrap_or_default()
    );
    code
}

pub fn cmd_bench(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &["--suite", "--format", "--solver", "--root"], &[], &[]) {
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
    let suite_raw = parsed.get("--suite").unwrap_or("all");
    let Some(suite) = crate::bench::BenchSuite::parse(suite_raw) else {
        eprintln!("unsupported suite '{suite_raw}' (expected req|code|all)");
        return 2;
    };
    let format = parsed.get("--format").unwrap_or("json");
    if !matches!(format, "json" | "markdown") {
        eprintln!("unsupported format '{format}' (expected json|markdown)");
        return 2;
    }
    let Ok(solver) = parse_solver_opt(parsed.get("--solver")) else {
        return 2;
    };
    let root = parsed.get("--root").map(Path::new);
    match crate::bench::run_bench_suite(suite, solver, root) {
        Ok(report) => {
            if format == "markdown" {
                print!("{}", crate::bench::render_markdown(&report));
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
            }
            if report.all_matched { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("bench error: {e}");
            2
        }
    }
}

pub fn cmd_mcp_schema(args: &[String]) -> u8 {
    let parsed = match parse_args(args, &[], &[], &[]) {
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
    let manifest = serde_json::json!({
        "schema": "concir-mcp-manifest/2",
        "binary": "concir",
        "exit_codes": {
            "0": "pass",
            "1": "fail",
            "2": "error",
            "3": "unknown"
        },
        "wire_schemas": [
            "unipn-ir/1",
            "unipn-model/3",
            "sarif/2.1.0",
            "concir-ir/2",
            "concir-bench/1",
            "concir-repair-advice/2",
            "concir-patch/1",
            "concir-agent-prompt/1"
        ],
        "tools": [
            { "name": "fmt", "args": ["<file.cir>"], "description": "Format .cir source canonically." },
            { "name": "check", "args": ["<file.cir>"], "description": "Run static dialect verification (C101-C501, R001-R007)." },
            { "name": "lower", "args": ["<file.cir>", "--target req|design|all"], "description": "Emit canonical lowered concir-ir/2 JSON (pn_req, pn_design, cs)." },
            { "name": "export-pn", "args": ["<file.cir>", "--format json|unipn-json|dot|pnml|tina|lola|romeo|tapaal|oris", "--profile pt|full", "--target req|design", "--with-meta"], "description": "Export unipn-ir/1 or unipn-model/3 Petri net with explicit DegradationReport." },
            { "name": "analyze-pn", "args": ["<file.cir>", "--target req|design", "--mode invariants|timed|timed-higher-order|backend|por|reduce|all", "--backend auto|lpn|higher-order", "--format json|sarif"], "description": "Run UniPN structural P/T-semiflow invariants, pure/joint dense-time DBM state-class analysis, backend dispatch (auto/lpn/higher-order), POR, and structural reduction." },
            { "name": "verify-req", "args": ["<file.cir>", "--por"], "description": "Verify requirement net N_req and deadlock freedom (optional obligation-preserving POR)." },
            { "name": "verify-design", "args": ["<file.cir>", "--solver auto|z3|cvc5", "--por", "--format json|sarif"], "description": "Verify N_design protocol (optional obligation-preserving POR), N_req <= N_design refinement, and design-time SMT." },
            { "name": "verify-domain", "args": ["<file.cir>", "--solver auto|z3|cvc5"], "description": "Prove domain invariants across InitState and critical-section exits via SMT." },
            { "name": "repair-auto", "args": ["<file.cir>"], "description": "Run Loop 0 deterministic lock-order cycle repair." },
            { "name": "advise", "args": ["<report.json>", "--baseline <base.cir>", "--format json|markdown"], "description": "Compress failure reports into concir-repair-advice/2." },
            { "name": "validate-patch", "args": ["--baseline <base.cir>", "--candidate <cand.cir>", "--freeze <task>"], "description": "Run 4-gate requirement-preservation acceptance funnel." },
            { "name": "diff-requirements", "args": ["<old.cir>", "<new.cir>"], "description": "Classify spec/verify differences as Preserved|Strengthened|Weakened|Dropped." },
            { "name": "prompt", "args": ["<file.cir>", "--format markdown|json", "--out <path>", "--crate-dir <dir>"], "description": "Emit concir-agent-prompt/1 Markdown/JSON implementation contract for coding agents." },
            { "name": "analyze-crate", "args": ["<crate_dir>", "--contract <verify.cir>", "--require-init", "--solver auto|z3|cvc5", "--format json|sarif"], "description": "Track A standalone Rust MIR audit (O1/O3/await/TOCTOU/boundary/SMT)." },
            { "name": "verify-refinement", "args": ["--spec <design.cir>", "--crate-dir <dir>", "--solver auto|z3|cvc5", "--format json|sarif"], "description": "Track B Stage 4 code-to-design stuttering refinement (O1+O2+O3+SMT)." },
            { "name": "bench", "args": ["--suite req|code|all", "--format json|markdown", "--solver auto|z3|cvc5", "--root <dir>"], "description": "Run Requirement->Net and Code->Net correspondence benchmark suites." },
            { "name": "mcp-schema", "args": [], "description": "Emit deterministic MCP tool manifest for ConcPlanVerify integration." }
        ]
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&manifest).unwrap_or_default()
    );
    0
}
