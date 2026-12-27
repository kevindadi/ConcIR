//! Two-track correspondence benchmark runner (`req_to_net` and `code_to_net`).

pub mod code_to_net;
pub mod req_to_net;

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use concir_core::verdict::ApproximationKind;
use concir_pn::{export_external, import_external, ExternalFormat, PnModule};
use concir_smt::SolverKind;
use serde::{Deserialize, Serialize};

pub use code_to_net::CodeToNetEntry;
pub use req_to_net::ReqToNetEntry;

/// Benchmark schema identifier emitted in JSON reports.
pub const BENCH_SCHEMA: &str = "concir-bench/1";

/// Shared six synchronous `.cir` benchmarks reused from `examples/`.
pub const SYNC_BENCHMARKS: &[&str] = &[
    "account_transfer.cir",
    "batch_barrier.cir",
    "config_cache.cir",
    "connection_pool.cir",
    "task_handoff.cir",
    "visit_counter.cir",
];

/// Benchmark subset selector for `concir bench --suite`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchSuite {
    Req,
    Code,
    All,
}

impl BenchSuite {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "req" => Some(Self::Req),
            "code" => Some(Self::Code),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Req => "req",
            Self::Code => "code",
            Self::All => "all",
        }
    }
}

/// Summary of exporting and re-importing a [`PnModule`] through one `unipn` codec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecCheckSummary {
    pub format: String,
    pub ok: bool,
    pub approx: String,
}

/// Complete JSON report produced by [`run_bench_suite`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchReport {
    pub schema: String,
    pub suite: String,
    pub total_cases: usize,
    pub matched_cases: usize,
    pub all_matched: bool,
    pub total_elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req_to_net: Vec<ReqToNetEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code_to_net: Vec<CodeToNetEntry>,
}

/// Locate the repository root holding both `examples/` and `benchmarks/`.
pub fn resolve_repo_root(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return if dir.join("examples").is_dir() && dir.join("benchmarks").is_dir() {
            Ok(std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf()))
        } else {
            Err(format!(
                "explicit root '{}' must contain both 'examples/' and 'benchmarks/'",
                dir.display()
            ))
        };
    }
    let candidates = [
        PathBuf::from("."),
        PathBuf::from("../.."),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."),
    ];
    for cand in candidates {
        if cand.join("examples").is_dir() && cand.join("benchmarks").is_dir() {
            return Ok(std::path::absolute(&cand).unwrap_or(cand));
        }
    }
    Err("could not locate repository root containing 'examples/' and 'benchmarks/'".to_string())
}

/// Execute the requested benchmark suite(s) against `root`.
pub fn run_bench_suite(
    suite: BenchSuite,
    solver: SolverKind,
    explicit_root: Option<&Path>,
) -> Result<BenchReport, String> {
    let root = resolve_repo_root(explicit_root)?;
    let start = Instant::now();

    let req_entries = if matches!(suite, BenchSuite::Req | BenchSuite::All) {
        req_to_net::run_req_to_net_suite(&root)?
    } else {
        Vec::new()
    };

    let code_entries = if matches!(suite, BenchSuite::Code | BenchSuite::All) {
        code_to_net::run_code_to_net_suite(&root, solver)?
    } else {
        Vec::new()
    };

    let total_cases = req_entries.len() + code_entries.len();
    let matched_cases = req_entries.iter().filter(|e| e.matched).count()
        + code_entries.iter().filter(|e| e.matched).count();
    let all_matched = matched_cases == total_cases;

    Ok(BenchReport {
        schema: BENCH_SCHEMA.to_string(),
        suite: suite.as_str().to_string(),
        total_cases,
        matched_cases,
        all_matched,
        total_elapsed_ms: start.elapsed().as_millis() as u64,
        req_to_net: req_entries,
        code_to_net: code_entries,
    })
}

/// Round-trip `net` through all six `unipn` external codecs and summarize results.
pub(crate) fn check_all_codecs(net: &PnModule) -> Vec<CodecCheckSummary> {
    let mut out = Vec::with_capacity(ExternalFormat::ALL.len());
    for &fmt in ExternalFormat::ALL {
        let summary = match export_external(net, fmt) {
            Ok(exported) => {
                let approx = approx_label(exported.degradations.overall_approx()).to_string();
                let ok = import_external(&exported.content, fmt, Some("bench_rt")).is_ok();
                CodecCheckSummary {
                    format: fmt.as_str().to_string(),
                    ok,
                    approx,
                }
            }
            Err(_) => CodecCheckSummary {
                format: fmt.as_str().to_string(),
                ok: false,
                approx: "error".to_string(),
            },
        };
        out.push(summary);
    }
    out
}

pub(crate) fn approx_label(kind: ApproximationKind) -> &'static str {
    match kind {
        ApproximationKind::Exact => "exact",
        ApproximationKind::Extension => "extension",
        ApproximationKind::OverApprox => "over_approx",
        ApproximationKind::UnderApprox => "under_approx",
        ApproximationKind::Incomplete => "incomplete",
    }
}

pub(crate) fn profile_names(model: &unipn::UniversalModel) -> Vec<String> {
    model
        .profiles
        .flags()
        .into_iter()
        .map(|f| format!("{f:?}"))
        .collect()
}

/// Render a [`BenchReport`] as concise English Markdown tables.
pub fn render_markdown(report: &BenchReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# ConcIR Correspondence Benchmark Report (`{}`)\n",
        report.schema
    );
    let _ = writeln!(
        out,
        "Suite: `{}` | Matched: **{}/{}** | Elapsed: `{} ms`\n",
        report.suite, report.matched_cases, report.total_cases, report.total_elapsed_ms
    );

    if !report.req_to_net.is_empty() {
        out.push_str("## Suite 1: Requirement -> Net (`req_to_net`)\n\n");
        out.push_str("| Case | Category | Expected | Actual | Match | Req (P/T/A) | Design (P/T/A) | States (R/D) | P/T Flows | Codecs | Time (ms) |\n");
        out.push_str("| :--- | :--- | :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: | ---: |\n");
        for e in &report.req_to_net {
            let codecs_ok = e.codecs.iter().filter(|c| c.ok).count();
            let _ = writeln!(
                out,
                "| `{}` | `{}` | `{}` | `{}` | {} | {}/{}/{} | {}/{}/{} | {}/{} | {}/{} | {}/{} | {} |",
                e.id,
                e.category,
                e.expected,
                e.actual,
                if e.matched { "OK" } else { "DIFF" },
                e.req_places,
                e.req_transitions,
                e.req_arcs,
                e.design_places,
                e.design_transitions,
                e.design_arcs,
                e.req_states,
                e.design_states,
                e.p_semiflows,
                e.t_semiflows,
                codecs_ok,
                e.codecs.len(),
                e.elapsed_ms
            );
        }
        out.push('\n');
    }

    if !report.code_to_net.is_empty() {
        out.push_str("## Suite 2: Code -> Net (`code_to_net`)\n\n");
        out.push_str("| Case | Track | Expected | Actual | Match | MIR Fns | Impl (P/T/A) | P/T Flows | O1/O3/Aw/TC/Bnd | SMT | Codecs | Time (ms) |\n");
        out.push_str("| :--- | :--- | :--- | :--- | :---: | ---: | :---: | :---: | :---: | :--- | :---: | ---: |\n");
        for e in &report.code_to_net {
            let codecs_ok = e.codecs.iter().filter(|c| c.ok).count();
            let flags = format!(
                "{}/{}/{}/{}/{}",
                yn(e.o1_ok),
                yn(e.o3_ok),
                yn(e.lock_across_await_ok),
                yn(e.toctou_ok),
                yn(e.boundary_complete)
            );
            let _ = writeln!(
                out,
                "| `{}` | `{}` | `{}` | `{}` | {} | {} | {}/{}/{} | {}/{} | `{}` | `{}` | {}/{} | {} |",
                e.id,
                e.track,
                e.expected,
                e.actual,
                if e.matched { "OK" } else { "DIFF" },
                e.mir_functions,
                e.impl_places,
                e.impl_transitions,
                e.impl_arcs,
                e.p_semiflows,
                e.t_semiflows,
                flags,
                e.smt_verdict,
                codecs_ok,
                e.codecs.len(),
                e.elapsed_ms
            );
        }
        out.push('\n');
    }

    out
}

fn yn(flag: bool) -> &'static str {
    if flag { "Y" } else { "N" }
}
