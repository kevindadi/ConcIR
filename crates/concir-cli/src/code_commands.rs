//! M5/M6 CLI commands: `lower`, `advise`, `analyze-crate`, `verify-refinement`, `mcp-schema`.

use std::fs;
use std::path::Path;

use concir_core::verdict::Verdict;
use concir_passes::{extract_design_cs, lower_design_to_pn, lower_req_to_pn};
use concir_pn::{
    analyze_structural_invariants, analyze_timed_state_classes, run_pn_backend,
};
use concir_repair::{advise_from_json_report, analyze_rust_crate, verify_code_refinement};

use crate::commands::{flag_value, load_unit, parse_solver, verdict_exit};

pub fn cmd_lower(args: &[String]) -> u8 {
    let Some(path) = args.first() else {
        eprintln!("usage: concir lower <file.cir> [--target req|design|all]");
        return 2;
    };
    let Ok(unit) = load_unit(path) else { return 2 };
    let target = flag_value(args, "--target").unwrap_or("all");

    let pn_req = if target == "req" || target == "all" {
        unit.specs.first().and_then(|s| lower_req_to_pn(s).ok())
    } else {
        None
    };
    let (pn_design, cs) = if target == "design" || target == "all" {
        if let Some(d) = unit.designs.first() {
            let refined = d.refines.as_ref().and_then(|p| unit.find_spec(p));
            (
                lower_design_to_pn(d, refined).ok(),
                Some(extract_design_cs(d)),
            )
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
    let (Some(report_path), Some(base_path)) = (args.first(), flag_value(args, "--baseline")) else {
        eprintln!("usage: concir advise <report.json> --baseline <base.cir> [--format json|markdown]");
        return 2;
    };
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
    let advice = advise_from_json_report(&base, &report_val);
    let format = flag_value(args, "--format").unwrap_or("json");
    if format == "markdown" {
        print!("{}", advice.to_prompt_markdown());
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&advice).unwrap_or_default()
        );
    }
    0
}

pub fn cmd_analyze_crate(args: &[String]) -> u8 {
    let Some(crate_dir) = args.first() else {
        eprintln!("usage: concir analyze-crate <crate_dir> [--contract <verify.cir>] [--require-init] [--solver auto|z3|cvc5] [--format json|sarif]");
        return 2;
    };
    let format = flag_value(args, "--format").unwrap_or("json");
    if !matches!(format, "json" | "sarif") {
        eprintln!("unsupported format '{format}' (expected json|sarif)");
        return 2;
    }
    let contract = match flag_value(args, "--contract") {
        Some(p) => match load_unit(p) {
            Ok(u) => Some(u),
            Err(c) => return c,
        },
        None => None,
    };
    let require_init = args.iter().any(|a| a == "--require-init");
    let solver = parse_solver(args);
    match analyze_rust_crate(Path::new(crate_dir), contract.as_ref(), require_init, solver) {
        Ok(report) => {
            if format == "sarif" {
                let sarif = crate::sarif::from_code_audit(&report, crate_dir);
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
    let (Some(spec_path), Some(crate_dir)) = (
        flag_value(args, "--spec"),
        flag_value(args, "--crate-dir"),
    ) else {
        eprintln!("usage: concir verify-refinement --spec <design.cir> --crate-dir <dir> [--solver auto|z3|cvc5] [--format json|sarif]");
        return 2;
    };
    let format = flag_value(args, "--format").unwrap_or("json");
    if !matches!(format, "json" | "sarif") {
        eprintln!("unsupported format '{format}' (expected json|sarif)");
        return 2;
    }
    let Ok(unit) = load_unit(spec_path) else {
        return 2;
    };
    let solver = parse_solver(args);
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
    let Some(path) = args.first() else {
        eprintln!("usage: concir analyze-pn <file.cir> [--target req|design] [--mode invariants|timed|backend|all] [--format json|sarif]");
        return 2;
    };
    let format = flag_value(args, "--format").unwrap_or("json");
    if !matches!(format, "json" | "sarif") {
        eprintln!("unsupported format '{format}' (expected json|sarif)");
        return 2;
    }
    let Ok(unit) = load_unit(path) else { return 2 };
    let target = flag_value(args, "--target").unwrap_or("design");
    let mode = flag_value(args, "--mode").unwrap_or("all");
    if !matches!(mode, "invariants" | "timed" | "backend" | "all") {
        eprintln!("unsupported mode '{mode}' (expected invariants|timed|backend|all)");
        return 2;
    }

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
    let Ok(net) = raw_net else {
        eprintln!("failed lowering to pn");
        return 2;
    };

    let invariants = if matches!(mode, "invariants" | "all") {
        Some(analyze_structural_invariants(&net, 100_000))
    } else {
        None
    };
    let timed = if matches!(mode, "timed" | "all") {
        Some(analyze_timed_state_classes(&net, 20_000))
    } else {
        None
    };
    let backend = if matches!(mode, "backend" | "all") {
        Some(run_pn_backend(
            &net,
            &unipn::BuiltinLpnBackend::default(),
            &unipn::QuerySpec::DeadlockFreedom,
        ))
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
            path,
        )
    } else {
        serde_json::json!({
            "target": target,
            "mode": mode,
            "invariants": invariants,
            "timed": timed,
            "backend": backend,
        })
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&bundle).unwrap_or_default()
    );
    code
}

pub fn cmd_bench(args: &[String]) -> u8 {
    let suite_raw = flag_value(args, "--suite").unwrap_or("all");
    let Some(suite) = crate::bench::BenchSuite::parse(suite_raw) else {
        eprintln!("unsupported suite '{suite_raw}' (expected req|code|all)");
        return 2;
    };
    let format = flag_value(args, "--format").unwrap_or("json");
    if !matches!(format, "json" | "markdown") {
        eprintln!("unsupported format '{format}' (expected json|markdown)");
        return 2;
    }
    let solver = parse_solver(args);
    let root = flag_value(args, "--root").map(Path::new);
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

pub fn cmd_mcp_schema() -> u8 {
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
            "unipn-model/1",
            "sarif/2.1.0",
            "concir-ir/2",
            "concir-bench/1",
            "concir-repair-advice/2",
            "concir-patch/1",
            "concir-provenance/2"
        ],
        "tools": [
            { "name": "fmt", "args": ["<file.cir>"], "description": "Format .cir source canonically." },
            { "name": "check", "args": ["<file.cir>"], "description": "Run static dialect verification (C101-C501, R001-R007)." },
            { "name": "lower", "args": ["<file.cir>", "--target req|design|all"], "description": "Emit canonical lowered concir-ir/2 JSON (pn_req, pn_design, cs)." },
            { "name": "export-pn", "args": ["<file.cir>", "--format json|unipn-json|dot|pnml|tina|lola|romeo|tapaal|oris", "--profile pt|full", "--target req|design", "--with-meta"], "description": "Export unipn-ir/1 or unipn-model/1 Petri net with explicit DegradationReport." },
            { "name": "analyze-pn", "args": ["<file.cir>", "--target req|design", "--mode invariants|timed|backend|all", "--format json|sarif"], "description": "Run UniPN structural P/T-semiflow invariants, dense-time DBM state-class analysis, and BuiltinLpnBackend checks." },
            { "name": "verify-req", "args": ["<file.cir>"], "description": "Verify requirement net N_req and deadlock freedom." },
            { "name": "verify-design", "args": ["<file.cir>", "--solver auto|z3|cvc5", "--format json|sarif"], "description": "Verify N_design protocol, N_req <= N_design refinement, and design-time SMT." },
            { "name": "verify-domain", "args": ["<file.cir>", "--solver auto|z3|cvc5"], "description": "Prove domain invariants across InitState and critical-section exits via SMT." },
            { "name": "repair-auto", "args": ["<file.cir>"], "description": "Run Loop 0 deterministic lock-order cycle repair." },
            { "name": "advise", "args": ["<report.json>", "--baseline <base.cir>", "--format json|markdown"], "description": "Compress failure reports into concir-repair-advice/2." },
            { "name": "validate-patch", "args": ["--baseline <base.cir>", "--candidate <cand.cir>", "--freeze <task>"], "description": "Run 4-gate requirement-preservation acceptance funnel." },
            { "name": "diff-requirements", "args": ["<old.cir>", "<new.cir>"], "description": "Classify spec/verify differences as Preserved|Strengthened|Weakened|Dropped." },
            { "name": "codegen", "args": ["<file.cir>", "--out <dir>"], "description": "Emit #![forbid(unsafe_code)] Anchor Safe Rust crate and provenance_map.json." },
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
