//! Subprocess driver for Z3 / cvc5 SMT-LIB2 solvers.

use std::io::Write;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

/// Solver selection preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SolverKind {
    #[default]
    Auto,
    Z3,
    Cvc5,
}

/// Raw result returned by an SMT solver invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SolverStatus {
    Unsat,
    Sat { model: String },
    Unknown { reason: String },
    Unavailable { reason: String },
}

/// Execute an SMT-LIB2 query against `z3` and/or `cvc5`, returning `(solver_name, status)`.
pub fn run_smt2(smt2: &str, solver: SolverKind) -> (String, SolverStatus) {
    let candidates: &[(&str, &[&str])] = match solver {
        SolverKind::Z3 => &[("z3", &["-in", "-smt2"])],
        SolverKind::Cvc5 => &[("cvc5", &["--lang", "smt2", "--produce-models"])],
        SolverKind::Auto => &[
            ("z3", &["-in", "-smt2"]),
            ("cvc5", &["--lang", "smt2", "--produce-models"]),
        ],
    };

    let mut last_err = String::from("no SMT solver configured");
    for &(bin, args) in candidates {
        let mut child = match Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                last_err = format!("failed spawning '{bin}': {e}");
                continue;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(smt2.as_bytes());
        }
        let output = match child.wait_with_output() {
            Ok(o) => o,
            Err(e) => {
                return (
                    bin.to_string(),
                    SolverStatus::Unknown {
                        reason: format!("solver '{bin}' wait failed: {e}"),
                    },
                );
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let mut lines = stdout.lines();
        let first = lines.next().unwrap_or("").trim();
        return match first {
            "unsat" => (bin.to_string(), SolverStatus::Unsat),
            "sat" => {
                let model = lines.collect::<Vec<_>>().join("\n").trim().to_string();
                (bin.to_string(), SolverStatus::Sat { model })
            }
            "unknown" => (
                bin.to_string(),
                SolverStatus::Unknown {
                    reason: if stderr.is_empty() {
                        "solver returned unknown".into()
                    } else {
                        stderr
                    },
                },
            ),
            other => (
                bin.to_string(),
                SolverStatus::Unknown {
                    reason: format!("unexpected solver output '{other}' stderr='{stderr}'"),
                },
            ),
        };
    }

    (
        "none".to_string(),
        SolverStatus::Unavailable { reason: last_err },
    )
}
