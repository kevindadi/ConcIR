//! `PatchIR` (`concir-patch/1`): reversible structural patches and clean `.cir` diffs.

use concir_core::loc::{FileId, Location};
use concir_core::verdict::Diagnostic;
use concir_dialects::conc::{Block, Stmt};
use concir_dialects::ConcUnit;
use concir_dsl::{format_unit, parse_str};
use serde::{Deserialize, Serialize};

pub const PATCH_IR_SCHEMA: &str = "concir-patch/1";

/// One structured patch operation targeting a `conc` region or full `.cir` candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PatchOp {
    SwapNestedLocks {
        design: String,
        task: String,
        outer_lock: String,
        inner_lock: String,
    },
    ReplaceHoleBody {
        design: String,
        hole_id: String,
        new_stmts_src: String,
    },
    ReplaceUnitSource {
        new_src: String,
    },
}

/// Persisted/exchangeable repair patch bundle with human-readable `.cir` diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchArtifact {
    pub schema: String,
    pub description: String,
    pub ops: Vec<PatchOp>,
    pub cir_diff: String,
}

impl PatchArtifact {
    pub fn new(description: impl Into<String>, ops: Vec<PatchOp>, cir_diff: String) -> Self {
        Self {
            schema: PATCH_IR_SCHEMA.to_string(),
            description: description.into(),
            ops,
            cir_diff,
        }
    }
}

/// Apply one [`PatchOp`] to `unit`, returning a freshly cloned patched [`ConcUnit`].
pub fn apply_patch(unit: &ConcUnit, op: &PatchOp) -> Result<ConcUnit, Vec<Diagnostic>> {
    match op {
        PatchOp::SwapNestedLocks {
            design,
            task,
            outer_lock,
            inner_lock,
        } => {
            let mut patched = unit.clone();
            let d = patched
                .designs
                .iter_mut()
                .find(|d| d.name == *design)
                .ok_or_else(|| {
                    vec![Diagnostic::error(
                        "RP001",
                        format!("design '{design}' not found for SwapNestedLocks"),
                        Location::Unknown,
                    )]
                })?;
            let t = d
                .tasks
                .iter_mut()
                .find(|t| t.name == *task)
                .ok_or_else(|| {
                    vec![Diagnostic::error(
                        "RP002",
                        format!("task '{task}' not found in design '{design}'"),
                        Location::Unknown,
                    )]
                })?;
            if !swap_locks_in_block(&mut t.body, outer_lock, inner_lock) {
                return Err(vec![Diagnostic::error(
                    "RP003",
                    format!(
                        "could not safely swap nested locks '{outer_lock}' -> '{inner_lock}' in '{design}::{task}'"
                    ),
                    t.loc.clone(),
                )]);
            }
            Ok(patched)
        }
        PatchOp::ReplaceHoleBody {
            design,
            hole_id,
            new_stmts_src,
        } => {
            let snippet = format!(
                "design __PatchSnippet {{ task __t {{ {new_stmts_src} }} }}"
            );
            let parsed = parse_str(&snippet, FileId(999))?;
            let new_stmts = parsed.designs[0].tasks[0].body.stmts.clone();
            let mut patched = unit.clone();
            let d = patched
                .designs
                .iter_mut()
                .find(|d| d.name == *design)
                .ok_or_else(|| {
                    vec![Diagnostic::error(
                        "RP001",
                        format!("design '{design}' not found for ReplaceHoleBody"),
                        Location::Unknown,
                    )]
                })?;
            let mut replaced = false;
            for t in &mut d.tasks {
                if replace_hole_in_block(&mut t.body, hole_id, &new_stmts) {
                    replaced = true;
                }
            }
            if !replaced {
                return Err(vec![Diagnostic::error(
                    "RP004",
                    format!("@hole '{hole_id}' not found in design '{design}'"),
                    Location::Unknown,
                )]);
            }
            Ok(patched)
        }
        PatchOp::ReplaceUnitSource { new_src } => parse_str(new_src, FileId(0)),
    }
}

fn swap_locks_in_block(block: &mut Block, outer: &str, inner: &str) -> bool {
    for stmt in &mut block.stmts {
        if let Stmt::Lock {
            resource,
            body,
            ..
        } = stmt
        {
            if resource.join("::") == outer
                && body.stmts.len() == 1
                && let Stmt::Lock {
                    resource: inner_res,
                    body: inner_body,
                    ..
                } = &mut body.stmts[0]
                && inner_res.join("::") == inner
            {
                std::mem::swap(resource, inner_res);
                let _ = inner_body;
                return true;
            }
            if swap_locks_in_block(body, outer, inner) {
                return true;
            }
        } else if let Stmt::If {
            then_body,
            else_body,
            ..
        } = stmt
        {
            if swap_locks_in_block(then_body, outer, inner) {
                return true;
            }
            if let Some(eb) = else_body
                && swap_locks_in_block(eb, outer, inner)
            {
                return true;
            }
        } else if let Stmt::While { body, .. } = stmt
            && swap_locks_in_block(body, outer, inner)
        {
            return true;
        }
    }
    false
}

fn replace_hole_in_block(block: &mut Block, hole_id: &str, new_stmts: &[Stmt]) -> bool {
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Hole(h) if h.id == hole_id => {
                h.modeled_body = Some(Block {
                    stmts: new_stmts.to_vec(),
                    loc: h.loc.clone(),
                });
                return true;
            }
            Stmt::Lock { body, .. } | Stmt::While { body, .. } => {
                if replace_hole_in_block(body, hole_id, new_stmts) {
                    return true;
                }
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                if replace_hole_in_block(then_body, hole_id, new_stmts) {
                    return true;
                }
                if let Some(eb) = else_body
                    && replace_hole_in_block(eb, hole_id, new_stmts)
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Produce a clean unified-style diff between the canonical `.cir` renderings of `old` and `new`.
pub fn format_cir_diff(old: &ConcUnit, new: &ConcUnit) -> String {
    let old_text = format_unit(old);
    let new_text = format_unit(new);
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();

    let max_len = old_lines.len().max(new_lines.len());
    let mut out = String::from("--- baseline.cir\n+++ candidate.cir\n");
    for i in 0..max_len {
        match (old_lines.get(i), new_lines.get(i)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => {
                out.push_str(&format!("@@ line {} @@\n-{a}\n+{b}\n", i + 1));
            }
            (Some(a), None) => {
                out.push_str(&format!("@@ line {} @@\n-{a}\n", i + 1));
            }
            (None, Some(b)) => {
                out.push_str(&format!("@@ line {} @@\n+{b}\n", i + 1));
            }
            (None, None) => {}
        }
    }
    out
}
