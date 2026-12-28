//! Loop 0 deterministic zero-token lock-order repair over the `conc` dialect.

use std::collections::{BTreeMap, BTreeSet};

use concir_core::interfaces::DialectVerifier;
use concir_core::loc::Location;
use concir_core::verdict::Verdict;
use concir_dialects::conc::{Block, DesignDecl, FnBody, SelectArm, Stmt};
use concir_dialects::{diff_requirements, ConcUnit};
use concir_passes::{extract_design_cs, lower_design_to_pn, lower_req_to_pn};
use concir_pn::{
    check_pn_refinement, explore_pn, AlphabetFilter, ExplorationBounds, RefinementConfig,
};
use concir_smt::{verify_domain_invariants_with_options, SolverKind};
use serde::{Deserialize, Serialize};

use crate::advisor::{
    advise_from_diagnostics, advise_from_pn_report, advise_from_refinement,
    advise_from_smt_failure, FailureClass, RepairAdvice, RepairLoop,
};
use crate::funnel::collect_designs_recursive;
use crate::patch::{apply_patch, block_unlocks_guard, format_cir_diff, PatchArtifact, PatchOp};

/// One directed lock nesting edge observed in a `conc` design.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockOrderEdge {
    pub design: String,
    pub task: String,
    pub outer: String,
    pub inner: String,
    pub swappable: bool,
    #[serde(default)]
    pub loc: Location,
}

/// Result of attempting deterministic Loop 0 lock-order repair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AutoRepairOutcome {
    AlreadyValid,
    Fixed {
        patched: ConcUnit,
        patch_artifact: PatchArtifact,
        preservation_safe: bool,
    },
    NeedsLlm {
        advice: RepairAdvice,
    },
}

#[derive(Clone)]
struct HeldEntry {
    resource: String,
    guard: Option<String>,
    from_lock: bool,
}

/// Extract all nested lock-order edges per design (including designs inside modules)
/// and return any edges participating in intra-design cycles.
pub fn detect_lock_order_cycles(unit: &ConcUnit) -> (Vec<LockOrderEdge>, Vec<LockOrderEdge>) {
    let mut all_edges = Vec::new();
    let mut all_cycle_edges = Vec::new();

    for sd in collect_designs_recursive(unit) {
        let mut design_edges = Vec::new();
        for task in &sd.design.tasks {
            let mut held = Vec::new();
            collect_edges(sd.design, &task.name, &task.body, false, &mut held, &mut design_edges);
        }
        for func in &sd.design.functions {
            if let FnBody::Block(body) = &func.body {
                let mut held: Vec<HeldEntry> = func
                    .requires_locks
                    .iter()
                    .map(|r| HeldEntry {
                        resource: r.clone(),
                        guard: None,
                        from_lock: false,
                    })
                    .collect();
                collect_edges(sd.design, &func.name, body, false, &mut held, &mut design_edges);
            }
        }

        let mut adj: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for e in &design_edges {
            adj.entry(e.outer.as_str()).or_default().insert(e.inner.as_str());
        }
        for e in &design_edges {
            if can_reach(&adj, e.inner.as_str(), e.outer.as_str()) {
                all_cycle_edges.push(e.clone());
            }
        }
        all_edges.extend(design_edges);
    }

    (all_edges, all_cycle_edges)
}

fn collect_edges(
    design: &DesignDecl,
    task: &str,
    block: &Block,
    direct_lock_body: bool,
    held: &mut Vec<HeldEntry>,
    edges: &mut Vec<LockOrderEdge>,
) {
    let is_single = block.stmts.len() == 1;
    for stmt in &block.stmts {
        match stmt {
            Stmt::Lock {
                guard,
                resource,
                body,
                loc,
                ..
            } => {
                let rname = resource.join("::");
                for (idx, outer) in held.iter().enumerate() {
                    let is_direct_parent = direct_lock_body && is_single && idx + 1 == held.len();
                    let swappable = is_direct_parent
                        && outer.from_lock
                        && !block_unlocks_guard(body, outer.guard.as_deref(), &outer.resource);
                    edges.push(LockOrderEdge {
                        design: design.name.clone(),
                        task: task.to_string(),
                        outer: outer.resource.clone(),
                        inner: rname.clone(),
                        swappable,
                        loc: loc.clone(),
                    });
                }
                let mut inner_held = held.clone();
                inner_held.push(HeldEntry {
                    resource: rname,
                    guard: guard.clone(),
                    from_lock: true,
                });
                collect_edges(design, task, body, true, &mut inner_held, edges);
            }
            Stmt::Unlock { guard, .. } => {
                if let Some(pos) = held
                    .iter()
                    .rposition(|h| h.guard.as_deref() == Some(guard) || h.resource == *guard)
                {
                    held.remove(pos);
                }
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                let mut then_held = held.clone();
                collect_edges(design, task, then_body, false, &mut then_held, edges);
                if let Some(eb) = else_body {
                    let mut else_held = held.clone();
                    collect_edges(design, task, eb, false, &mut else_held, edges);
                }
            }
            Stmt::While { body, .. }
            | Stmt::WaitWhile {
                body: Some(body), ..
            } => {
                let mut loop_held = held.clone();
                collect_edges(design, task, body, false, &mut loop_held, edges);
            }
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    let mut arm_held = held.clone();
                    collect_edges(design, task, &arm.body, false, &mut arm_held, edges);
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
                    let mut arm_held = held.clone();
                    collect_edges(design, task, b, false, &mut arm_held, edges);
                }
            }
            _ => {}
        }
    }
}

fn can_reach<'a>(adj: &BTreeMap<&'a str, BTreeSet<&'a str>>, start: &'a str, target: &'a str) -> bool {
    let mut visited = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(cur) = stack.pop() {
        if cur == target {
            return true;
        }
        if !visited.insert(cur) {
            continue;
        }
        if let Some(nexts) = adj.get(cur) {
            for &n in nexts {
                stack.push(n);
            }
        }
    }
    false
}

/// Deterministically eliminate ABBA (and multi-lock) order cycles by iteratively swapping
/// adjacent nested `lock` regions into alphabetical lock-name order, then verifying
/// requirement preservation + deadlock freedom + stuttering refinement + domain SMT.
pub fn repair_lock_order(unit: &ConcUnit, bounds: ExplorationBounds) -> AutoRepairOutcome {
    let (_, initial_cycles) = detect_lock_order_cycles(unit);
    if initial_cycles.is_empty() {
        return AutoRepairOutcome::AlreadyValid;
    }

    let mut working = unit.clone();
    let mut ops = Vec::new();
    let mut stuck_cycles = Vec::new();

    for _ in 0..32 {
        let (_, cycle_edges) = detect_lock_order_cycles(&working);
        if cycle_edges.is_empty() {
            stuck_cycles.clear();
            break;
        }
        let mut swapped_any = false;
        for edge in &cycle_edges {
            if edge.outer <= edge.inner || !edge.swappable {
                continue;
            }
            let op = PatchOp::SwapNestedLocks {
                design: edge.design.clone(),
                task: edge.task.clone(),
                outer_lock: edge.outer.clone(),
                inner_lock: edge.inner.clone(),
            };
            if let Ok(next) = apply_patch(&working, &op) {
                working = next;
                ops.push(op);
                swapped_any = true;
                break;
            }
        }
        if !swapped_any {
            stuck_cycles = cycle_edges;
            break;
        }
    }

    let (_, remaining_cycles) = detect_lock_order_cycles(&working);
    if ops.is_empty() || !remaining_cycles.is_empty() {
        let blame_src = if !stuck_cycles.is_empty() {
            &stuck_cycles
        } else {
            &remaining_cycles
        };
        let mut advice = RepairAdvice::new(
            FailureClass::LockOrderDeadlock,
            RepairLoop::Loop2DesignEscalation,
            "Lock-order cycle could not be automatically swapped without reordering intervening statements.",
            unit,
        );
        advice.blame_locations = blame_src.iter().map(|e| e.loc.clone()).collect();
        advice.repair_guidance = vec![
            "Adopt a single global alphabetical lock acquisition order across all tasks.".into(),
            "Move side-effecting statements inside the innermost lock or out before acquiring the first lock.".into(),
        ];
        return AutoRepairOutcome::NeedsLlm { advice };
    }

    // Mandatory post-repair verification: diff + dialect verify + deadlock + refinement + SMT.
    let diff = diff_requirements(unit, &working);
    if !diff.preservation_safe
        || working
            .verify_dialect()
            .iter()
            .any(|d| d.severity == concir_core::verdict::Severity::Error)
    {
        return AutoRepairOutcome::NeedsLlm {
            advice: RepairAdvice::new(
                FailureClass::RequirementWeakened,
                RepairLoop::Loop2DesignEscalation,
                "Deterministic lock-order swap failed dialect or requirement preservation checks.",
                unit,
            ),
        };
    }

    for sd in collect_designs_recursive(&working) {
        let refined = if let Some(ref p) = sd.design.refines {
            match working.find_spec_in_module(p, sd.module) {
                Some(s) => Some(s),
                None => {
                    return AutoRepairOutcome::NeedsLlm {
                        advice: RepairAdvice::new(
                            FailureClass::SchemaInvalid,
                            RepairLoop::Loop2DesignEscalation,
                            format!(
                                "design '{}' refines unresolved spec '{}'",
                                sd.design.name,
                                p.join("::")
                            ),
                            &working,
                        ),
                    };
                }
            }
        } else {
            None
        };
        let pn_design = match lower_design_to_pn(sd.design, refined) {
            Ok(n) => n,
            Err(diags) => {
                return AutoRepairOutcome::NeedsLlm {
                    advice: advise_from_diagnostics(&working, &diags),
                };
            }
        };
        let graph = explore_pn(&pn_design, bounds);
        let pn_rep = concir_pn::verify_pn_obligations(&pn_design, &graph, &sd.combined_verifies);
        if !graph.deadlock_states.is_empty()
            || !graph.boundary.complete
            || !matches!(pn_rep.overall, Verdict::Pass)
        {
            return AutoRepairOutcome::NeedsLlm {
                advice: advise_from_pn_report(&working, &pn_design, &pn_rep),
            };
        }
        if let Some(spec) = refined {
            let pn_req = match lower_req_to_pn(spec) {
                Ok(n) => n,
                Err(diags) => {
                    return AutoRepairOutcome::NeedsLlm {
                        advice: advise_from_diagnostics(&working, &diags),
                    };
                }
            };
            let cfg = RefinementConfig {
                alphabet_filter: AlphabetFilter::MilestoneOnly,
                gluing_rules: pn_design.envelope.gluing.clone(),
                ..RefinementConfig::default()
            };
            let ref_rep = check_pn_refinement(&pn_req, &pn_design, &cfg, bounds);
            if !matches!(ref_rep.verdict, Verdict::Pass) {
                return AutoRepairOutcome::NeedsLlm {
                    advice: advise_from_refinement(&working, &pn_design, &ref_rep),
                };
            }
        }
        let cs = extract_design_cs(sd.design);
        let smt_rep = verify_domain_invariants_with_options(
            &cs,
            &sd.combined_verifies,
            SolverKind::Auto,
            true,
        );
        if !matches!(smt_rep.overall, Verdict::Pass) {
            let advice = if let Some(row) = smt_rep
                .rows
                .iter()
                .find(|r| matches!(r.verdict, Verdict::Fail { .. }))
            {
                advise_from_smt_failure(
                    &working,
                    &row.rule_id,
                    row.exit_kind,
                    row.model.as_deref().unwrap_or("counterexample"),
                    row.loc.clone(),
                )
            } else {
                RepairAdvice::new(
                    FailureClass::SoundnessBoundaryIncomplete,
                    RepairLoop::Loop1LocalCode,
                    format!(
                        "Post-repair SMT check for design '{}' returned Unknown.",
                        sd.design.name
                    ),
                    &working,
                )
            };
            return AutoRepairOutcome::NeedsLlm { advice };
        }
    }

    let cir_diff = format_cir_diff(unit, &working);
    let patch_artifact = PatchArtifact::new(
        format!(
            "Canonicalized {} nested lock region(s) to eliminate lock-order cycle.",
            ops.len()
        ),
        ops,
        cir_diff,
    );
    AutoRepairOutcome::Fixed {
        patched: working,
        patch_artifact,
        preservation_safe: diff.preservation_safe,
    }
}
