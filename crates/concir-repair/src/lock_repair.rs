//! Loop 0 deterministic zero-token lock-order repair over the `conc` dialect.

use std::collections::{BTreeMap, BTreeSet};

use concir_core::interfaces::DialectVerifier;
use concir_core::loc::Location;
use concir_core::verdict::Verdict;
use concir_dialects::conc::{Block, DesignDecl, Stmt};
use concir_dialects::{diff_requirements, ConcUnit};
use concir_passes::{lower_design_to_pn, lower_req_to_pn};
use concir_pn::{check_pn_refinement, explore_pn, AlphabetFilter, ExplorationBounds, RefinementConfig};
use serde::{Deserialize, Serialize};

use crate::advisor::{advise_from_pn_report, advise_from_refinement, FailureClass, RepairAdvice, RepairLoop};
use crate::patch::{apply_patch, format_cir_diff, PatchArtifact, PatchOp};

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

/// Extract all nested lock-order edges and return any back-edges participating in cycles.
pub fn detect_lock_order_cycles(unit: &ConcUnit) -> (Vec<LockOrderEdge>, Vec<LockOrderEdge>) {
    let mut edges = Vec::new();
    for design in &unit.designs {
        for task in &design.tasks {
            let mut held = Vec::new();
            collect_edges(design, &task.name, &task.body, &mut held, &mut edges);
        }
    }

    let mut adj: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in &edges {
        adj.entry(e.outer.as_str()).or_default().insert(e.inner.as_str());
    }

    let mut cycle_edges = Vec::new();
    for e in &edges {
        if can_reach(&adj, e.inner.as_str(), e.outer.as_str()) {
            cycle_edges.push(e.clone());
        }
    }
    (edges, cycle_edges)
}

fn collect_edges(
    design: &DesignDecl,
    task: &str,
    block: &Block,
    held: &mut Vec<String>,
    edges: &mut Vec<LockOrderEdge>,
) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Lock {
                resource,
                body,
                loc,
                ..
            } => {
                let rname = resource.join("::");
                for outer in held.iter() {
                    let swappable = block.stmts.len() == 1;
                    edges.push(LockOrderEdge {
                        design: design.name.clone(),
                        task: task.to_string(),
                        outer: outer.clone(),
                        inner: rname.clone(),
                        swappable,
                        loc: loc.clone(),
                    });
                }
                held.push(rname);
                collect_edges(design, task, body, held, edges);
                held.pop();
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_edges(design, task, then_body, held, edges);
                if let Some(eb) = else_body {
                    collect_edges(design, task, eb, held, edges);
                }
            }
            Stmt::While { body, .. } => collect_edges(design, task, body, held, edges),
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

/// Deterministically eliminate ABBA lock-order cycles by canonicalizing nested `lock` regions
/// in alphabetical lock-name order, then verifying requirement preservation + deadlock freedom
/// + stuttering refinement.
pub fn repair_lock_order(unit: &ConcUnit, bounds: ExplorationBounds) -> AutoRepairOutcome {
    let (_, cycle_edges) = detect_lock_order_cycles(unit);
    if cycle_edges.is_empty() {
        return AutoRepairOutcome::AlreadyValid;
    }

    let mut working = unit.clone();
    let mut ops = Vec::new();
    let mut unswappable = Vec::new();

    for edge in &cycle_edges {
        // Canonical total order: alphabetical (`outer <= inner`).
        if edge.outer <= edge.inner {
            continue;
        }
        if !edge.swappable {
            unswappable.push(edge.clone());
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
        } else {
            unswappable.push(edge.clone());
        }
    }

    if ops.is_empty() || !unswappable.is_empty() {
        let mut advice = RepairAdvice::new(
            FailureClass::LockOrderDeadlock,
            RepairLoop::Loop2DesignEscalation,
            "Lock-order cycle could not be automatically swapped without reordering intervening statements.",
            unit,
        );
        advice.blame_locations = cycle_edges.iter().map(|e| e.loc.clone()).collect();
        advice.repair_guidance = vec![
            "Adopt a single global alphabetical lock acquisition order across all tasks.".into(),
            "Move side-effecting statements inside the innermost lock or out before acquiring the first lock.".into(),
        ];
        return AutoRepairOutcome::NeedsLlm { advice };
    }

    // Mandatory post-repair verification: diff + dialect verify + deadlock + refinement!
    let diff = diff_requirements(unit, &working);
    if !diff.preservation_safe || working.verify_dialect().iter().any(|d| d.severity == concir_core::verdict::Severity::Error) {
        return AutoRepairOutcome::NeedsLlm {
            advice: RepairAdvice::new(
                FailureClass::RequirementWeakened,
                RepairLoop::Loop2DesignEscalation,
                "Deterministic lock-order swap failed dialect or requirement preservation checks.",
                unit,
            ),
        };
    }

    for design in &working.designs {
        let refined = design.refines.as_ref().and_then(|p| working.find_spec(p));
        let Ok(pn_design) = lower_design_to_pn(design, refined) else {
            continue;
        };
        let graph = explore_pn(&pn_design, bounds);
        let pn_rep = concir_pn::verify_pn_obligations(&pn_design, &graph, &design.verifies);
        if !matches!(pn_rep.overall, Verdict::Pass) {
            return AutoRepairOutcome::NeedsLlm {
                advice: advise_from_pn_report(&working, &pn_design, &pn_rep),
            };
        }
        if let Some(spec) = refined
            && let Ok(pn_req) = lower_req_to_pn(spec)
        {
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
    }

    let cir_diff = format_cir_diff(unit, &working);
    let patch_artifact = PatchArtifact::new(
        format!("Canonicalized {} nested lock region(s) to eliminate ABBA deadlock cycle.", ops.len()),
        ops,
        cir_diff,
    );
    AutoRepairOutcome::Fixed {
        patched: working,
        patch_artifact,
        preservation_safe: diff.preservation_safe,
    }
}
