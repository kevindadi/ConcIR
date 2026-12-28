//! `PatchIR` (`concir-patch/1`): reversible structural patches and clean `.cir` diffs.

use concir_core::loc::{FileId, Location};
use concir_core::verdict::Diagnostic;
use concir_dialects::conc::{Block, DesignDecl, FnBody, SelectArm, Stmt};
use concir_dialects::{ConcUnit, ModuleItem};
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

fn find_design_mut<'a>(unit: &'a mut ConcUnit, name: &str) -> Option<&'a mut DesignDecl> {
    if let Some(d) = unit.designs.iter_mut().find(|d| d.name == name) {
        return Some(d);
    }
    for m in &mut unit.modules {
        for item in &mut m.items {
            if let ModuleItem::Design(d) = item
                && d.name == name
            {
                return Some(d);
            }
        }
    }
    None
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
            let d = find_design_mut(&mut patched, design).ok_or_else(|| {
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
            if parsed.designs.len() != 1
                || parsed.designs[0].tasks.len() != 1
                || !parsed.specs.is_empty()
                || !parsed.verifies.is_empty()
                || !parsed.modules.is_empty()
                || !parsed.designs[0].functions.is_empty()
                || !parsed.designs[0].verifies.is_empty()
                || !parsed.designs[0].resources.is_empty()
                || !parsed.designs[0].glues.is_empty()
            {
                return Err(vec![Diagnostic::error(
                    "RP005",
                    "ReplaceHoleBody snippet must contain only statements inside the target hole",
                    Location::Unknown,
                )]);
            }
            let new_stmts = parsed.designs[0].tasks[0].body.stmts.clone();
            let mut patched = unit.clone();
            let d = find_design_mut(&mut patched, design).ok_or_else(|| {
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
            for f in &mut d.functions {
                match &mut f.body {
                    FnBody::Block(b) => {
                        if replace_hole_in_block(b, hole_id, &new_stmts) {
                            replaced = true;
                        }
                    }
                    FnBody::Hole(h) if h.id == *hole_id => {
                        h.modeled_body = Some(Block {
                            stmts: new_stmts.clone(),
                            loc: h.loc.clone(),
                        });
                        replaced = true;
                    }
                    FnBody::Hole(_) => {}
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

pub(crate) fn block_unlocks_guard(
    block: &Block,
    outer_guard: Option<&str>,
    outer_resource: &str,
) -> bool {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Unlock { guard, .. } => {
                if outer_guard.is_some_and(|og| og == guard) || guard == outer_resource {
                    return true;
                }
            }
            Stmt::Lock { body, .. }
            | Stmt::While { body, .. }
            | Stmt::WaitWhile {
                body: Some(body), ..
            } => {
                if block_unlocks_guard(body, outer_guard, outer_resource) {
                    return true;
                }
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                if block_unlocks_guard(then_body, outer_guard, outer_resource)
                    || else_body
                        .as_ref()
                        .is_some_and(|eb| block_unlocks_guard(eb, outer_guard, outer_resource))
                {
                    return true;
                }
            }
            Stmt::Match { arms, .. } => {
                if arms
                    .iter()
                    .any(|a| block_unlocks_guard(&a.body, outer_guard, outer_resource))
                {
                    return true;
                }
            }
            Stmt::Select { arms, .. }
                if arms.iter().any(|arm| {
                    let b = match arm {
                        SelectArm::Recv { body, .. }
                        | SelectArm::Wait { body, .. }
                        | SelectArm::Acquire { body, .. }
                        | SelectArm::Default { body, .. } => body,
                    };
                    block_unlocks_guard(b, outer_guard, outer_resource)
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn swap_locks_in_block(block: &mut Block, outer: &str, inner: &str) -> bool {
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Lock {
                mode,
                guard,
                resource,
                body,
                ..
            } => {
                if resource.join("::") == outer
                    && body.stmts.len() == 1
                    && let Stmt::Lock {
                        mode: inner_mode,
                        guard: inner_guard,
                        resource: inner_res,
                        body: inner_body,
                        ..
                    } = &mut body.stmts[0]
                    && inner_res.join("::") == inner
                {
                    if block_unlocks_guard(inner_body, guard.as_deref(), outer) {
                        return false;
                    }
                    std::mem::swap(mode, inner_mode);
                    std::mem::swap(guard, inner_guard);
                    std::mem::swap(resource, inner_res);
                    return true;
                }
                if swap_locks_in_block(body, outer, inner) {
                    return true;
                }
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                if swap_locks_in_block(then_body, outer, inner) {
                    return true;
                }
                if let Some(eb) = else_body
                    && swap_locks_in_block(eb, outer, inner)
                {
                    return true;
                }
            }
            Stmt::While { body, .. }
            | Stmt::WaitWhile {
                body: Some(body), ..
            } => {
                if swap_locks_in_block(body, outer, inner) {
                    return true;
                }
            }
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    if swap_locks_in_block(&mut arm.body, outer, inner) {
                        return true;
                    }
                }
            }
            Stmt::Select { arms, .. } => {
                for arm in arms {
                    let b = match arm {
                        SelectArm::Recv { body, .. }
                        | SelectArm::Wait { body, .. }
                        | SelectArm::Acquire { body, .. }
                        | SelectArm::Default { body, .. } => body,
                    };
                    if swap_locks_in_block(b, outer, inner) {
                        return true;
                    }
                }
            }
            _ => {}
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
            Stmt::Lock { body, .. }
            | Stmt::While { body, .. }
            | Stmt::WaitWhile {
                body: Some(body), ..
            } => {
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
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    if replace_hole_in_block(&mut arm.body, hole_id, new_stmts) {
                        return true;
                    }
                }
            }
            Stmt::Select { arms, .. } => {
                for arm in arms {
                    let b = match arm {
                        SelectArm::Recv { body, .. }
                        | SelectArm::Wait { body, .. }
                        | SelectArm::Acquire { body, .. }
                        | SelectArm::Default { body, .. } => body,
                    };
                    if replace_hole_in_block(b, hole_id, new_stmts) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Produce a zero-dependency LCS unified diff between canonical `.cir` renderings of `old` and `new`.
pub fn format_cir_diff(old: &ConcUnit, new: &ConcUnit) -> String {
    let old_text = format_unit(old);
    let new_text = format_unit(new);
    let a: Vec<&str> = old_text.lines().collect();
    let b: Vec<&str> = new_text.lines().collect();
    let n = a.len();
    let m = b.len();

    // Trim common prefix and suffix to keep DP matrix compact.
    let mut prefix = 0usize;
    while prefix < n && prefix < m && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < n - prefix && suffix < m - prefix && a[n - 1 - suffix] == b[m - 1 - suffix] {
        suffix += 1;
    }

    let mut out = String::from("--- baseline.cir\n+++ candidate.cir\n");
    if prefix == n && prefix == m {
        return out;
    }

    let a_mid = &a[prefix..n - suffix];
    let b_mid = &b[prefix..m - suffix];
    let rows = a_mid.len();
    let cols = b_mid.len();
    let mut dp = vec![vec![0usize; cols + 1]; rows + 1];
    for i in (0..rows).rev() {
        for j in (0..cols).rev() {
            dp[i][j] = if a_mid[i] == b_mid[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    // Reconstruct edit script over middle slice.
    enum DiffLine<'s> {
        Equal(&'s str),
        Remove(&'s str),
        Add(&'s str),
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < rows && j < cols {
        if a_mid[i] == b_mid[j] {
            ops.push(DiffLine::Equal(a_mid[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(DiffLine::Remove(a_mid[i]));
            i += 1;
        } else {
            ops.push(DiffLine::Add(b_mid[j]));
            j += 1;
        }
    }
    while i < rows {
        ops.push(DiffLine::Remove(a_mid[i]));
        i += 1;
    }
    while j < cols {
        ops.push(DiffLine::Add(b_mid[j]));
        j += 1;
    }

    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        prefix + 1,
        rows,
        prefix + 1,
        cols
    ));
    for op in ops {
        match op {
            DiffLine::Equal(s) => out.push_str(&format!(" {s}\n")),
            DiffLine::Remove(s) => out.push_str(&format!("-{s}\n")),
            DiffLine::Add(s) => out.push_str(&format!("+{s}\n")),
        }
    }
    out
}
