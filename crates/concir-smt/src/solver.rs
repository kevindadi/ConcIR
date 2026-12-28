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
        let (status, used_ok) = exec_once(bin, args, smt2);
        if !used_ok
            && let SolverStatus::Unavailable { reason } = status
        {
            last_err = reason;
            continue;
        }
        if let SolverStatus::Sat { model } = &status
            && model.is_empty()
            && !smt2.contains("(get-model)")
        {
            let mut with_model = smt2.to_string();
            with_model.push_str("(get-model)\n");
            let (m_status, _) = exec_once(bin, args, &with_model);
            if let SolverStatus::Sat { model } = m_status {
                return (bin.to_string(), SolverStatus::Sat { model });
            }
        }
        return (bin.to_string(), status);
    }

    (
        "none".to_string(),
        SolverStatus::Unavailable { reason: last_err },
    )
}

fn exec_once(bin: &str, args: &[&str], smt2: &str) -> (SolverStatus, bool) {
    let mut child = match Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                SolverStatus::Unavailable {
                    reason: format!("failed spawning '{bin}': {e}"),
                },
                false,
            );
        }
    };
    let write_res = if let Some(mut stdin) = child.stdin.take() {
        let bytes = smt2.as_bytes().to_vec();
        std::thread::scope(|s| {
            let handle = s.spawn(move || stdin.write_all(&bytes));
            let out = child.wait_with_output();
            let wr = handle.join().unwrap_or_else(|_| {
                Err(std::io::Error::other("stdin writer thread panicked"))
            });
            (wr, out)
        })
    } else {
        (Ok(()), child.wait_with_output())
    };
    let (wr, output_res) = write_res;
    let output = match output_res {
        Ok(o) => o,
        Err(e) => {
            return (
                SolverStatus::Unknown {
                    reason: format!("solver '{bin}' wait failed: {e}"),
                },
                true,
            );
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if let Err(e) = wr {
        return (
            SolverStatus::Unknown {
                reason: format!("failed writing SMT query to '{bin}': {e}; stderr='{stderr}'"),
            },
            true,
        );
    }
    let mut lines = stdout.lines();
    let first = lines.next().unwrap_or("").trim();
    let status = match first {
        "unsat" if output.status.success() => SolverStatus::Unsat,
        "unsat" if smt2.contains("(get-model)") => SolverStatus::Unsat,
        "sat" => {
            let model = lines.collect::<Vec<_>>().join("\n").trim().to_string();
            SolverStatus::Sat { model }
        }
        "unknown" => SolverStatus::Unknown {
            reason: if stderr.is_empty() {
                "solver returned unknown".into()
            } else {
                stderr
            },
        },
        other => SolverStatus::Unknown {
            reason: format!(
                "unexpected solver output '{other}' exit={:?} stderr='{stderr}'",
                output.status.code()
            ),
        },
    };
    (status, true)
}
