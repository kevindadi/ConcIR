//! Semantic requirement comparison (`diff_requirements`) forming the deterministic
//! foundation of `RequirementPreservationGuard`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::req::SpecDecl;
use crate::spec::{VerifyBlock, VerifyRule};
use crate::ConcUnit;

/// Classification of a requirement or verification rule change between baseline and candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementChangeKind {
    Preserved,
    Strengthened,
    Weakened,
    Dropped,
}

/// One semantic difference entry emitted by [`diff_requirements`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementChange {
    pub scope: String,
    pub item_kind: String,
    pub name: String,
    pub change: RequirementChangeKind,
    pub detail: String,
}

/// Summary report determining whether a candidate patch strictly preserves all requirements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementDiffReport {
    pub changes: Vec<RequirementChange>,
    /// True iff zero requirements were `Weakened` or `Dropped`.
    pub preservation_safe: bool,
}

/// Semantically compare all `spec`, `glue`, and `verify` obligations between two [`ConcUnit`]s.
pub fn diff_requirements(baseline: &ConcUnit, candidate: &ConcUnit) -> RequirementDiffReport {
    let mut changes = Vec::new();

    diff_unit_scope(
        &baseline.specs,
        &baseline.designs,
        &baseline.verifies,
        &candidate.specs,
        &candidate.designs,
        &candidate.verifies,
        "root",
        &mut changes,
    );

    // 4. Modules (recursively diff contained specs, designs, and verify blocks).
    let cand_mods: BTreeMap<&str, &crate::ModuleDecl> = candidate
        .modules
        .iter()
        .map(|m| (m.name.as_str(), m))
        .collect();
    let base_mods: BTreeMap<&str, &crate::ModuleDecl> = baseline
        .modules
        .iter()
        .map(|m| (m.name.as_str(), m))
        .collect();
    for base_mod in &baseline.modules {
        let mod_prefix = format!("mod::{}", base_mod.name);
        let (b_specs, b_designs, b_verifies) = split_module_items(&base_mod.items);
        let Some(cand_mod) = cand_mods.get(base_mod.name.as_str()).copied() else {
            let has_reqs = !b_specs.is_empty()
                || !b_verifies.is_empty()
                || b_designs
                    .iter()
                    .any(|d| d.refines.is_some() || !d.glues.is_empty() || !d.verifies.is_empty());
            if has_reqs {
                changes.push(RequirementChange {
                    scope: mod_prefix.clone(),
                    item_kind: "module".into(),
                    name: base_mod.name.clone(),
                    change: RequirementChangeKind::Dropped,
                    detail: format!("module '{}' containing requirements was removed", base_mod.name),
                });
            }
            diff_unit_scope(
                &b_specs,
                &b_designs,
                &b_verifies,
                &[],
                &[],
                &[],
                &mod_prefix,
                &mut changes,
            );
            continue;
        };
        let (c_specs, c_designs, c_verifies) = split_module_items(&cand_mod.items);
        diff_unit_scope(
            &b_specs,
            &b_designs,
            &b_verifies,
            &c_specs,
            &c_designs,
            &c_verifies,
            &mod_prefix,
            &mut changes,
        );
    }
    for cand_mod in &candidate.modules {
        if base_mods.contains_key(cand_mod.name.as_str()) {
            continue;
        }
        let mod_prefix = format!("mod::{}", cand_mod.name);
        let (c_specs, c_designs, c_verifies) = split_module_items(&cand_mod.items);
        diff_unit_scope(
            &[],
            &[],
            &[],
            &c_specs,
            &c_designs,
            &c_verifies,
            &mod_prefix,
            &mut changes,
        );
    }

    let preservation_safe = changes.iter().all(|c| {
        matches!(
            c.change,
            RequirementChangeKind::Preserved | RequirementChangeKind::Strengthened
        )
    });

    RequirementDiffReport {
        changes,
        preservation_safe,
    }
}

fn split_module_items(
    items: &[crate::ModuleItem],
) -> (
    Vec<SpecDecl>,
    Vec<crate::conc::DesignDecl>,
    Vec<VerifyBlock>,
) {
    let mut specs = Vec::new();
    let mut designs = Vec::new();
    let mut verifies = Vec::new();
    for item in items {
        match item {
            crate::ModuleItem::Spec(s) => specs.push(s.clone()),
            crate::ModuleItem::Design(d) => designs.push(d.clone()),
            crate::ModuleItem::Verify(v) => verifies.push(v.clone()),
            crate::ModuleItem::Use(_) | crate::ModuleItem::Type(_) => {}
        }
    }
    (specs, designs, verifies)
}

#[allow(clippy::too_many_arguments)]
fn diff_unit_scope(
    base_specs: &[SpecDecl],
    base_designs: &[crate::conc::DesignDecl],
    base_verifies: &[VerifyBlock],
    cand_specs: &[SpecDecl],
    cand_designs: &[crate::conc::DesignDecl],
    cand_verifies: &[VerifyBlock],
    scope_prefix: &str,
    changes: &mut Vec<RequirementChange>,
) {
    let qualify = |suffix: String| {
        if scope_prefix == "root" {
            suffix
        } else {
            format!("{scope_prefix}::{suffix}")
        }
    };

    // 1. Specs.
    let cand_spec_map: BTreeMap<&str, &SpecDecl> = cand_specs
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    for base_spec in base_specs {
        let scope = qualify(format!("spec::{}", base_spec.name));
        let Some(cand_spec) = cand_spec_map.get(base_spec.name.as_str()).copied() else {
            changes.push(RequirementChange {
                scope,
                item_kind: "spec".into(),
                name: base_spec.name.clone(),
                change: RequirementChangeKind::Dropped,
                detail: "spec block removed".into(),
            });
            continue;
        };
        diff_spec(base_spec, cand_spec, &scope, changes);
    }

    // 2. Design refines, glues, and design-scoped verify blocks.
    let cand_design_map: BTreeMap<&str, &crate::conc::DesignDecl> = cand_designs
        .iter()
        .map(|d| (d.name.as_str(), d))
        .collect();
    for base_design in base_designs {
        let scope = qualify(format!("design::{}", base_design.name));
        let Some(cand_design) = cand_design_map.get(base_design.name.as_str()).copied() else {
            changes.push(RequirementChange {
                scope: scope.clone(),
                item_kind: "design".into(),
                name: base_design.name.clone(),
                change: RequirementChangeKind::Dropped,
                detail: format!("design '{}' was removed or renamed", base_design.name),
            });
            if let Some(refines) = &base_design.refines {
                changes.push(RequirementChange {
                    scope: scope.clone(),
                    item_kind: "refines".into(),
                    name: refines.join("::"),
                    change: RequirementChangeKind::Dropped,
                    detail: "refines clause dropped with removed design".into(),
                });
            }
            for g in &base_design.glues {
                changes.push(RequirementChange {
                    scope: scope.clone(),
                    item_kind: "glue".into(),
                    name: g.expr.to_string(),
                    change: RequirementChangeKind::Dropped,
                    detail: "glue invariant dropped with removed design".into(),
                });
            }
            diff_verify_blocks(&base_design.verifies, &[], &scope, changes);
            continue;
        };

        // Compare `refines` target.
        match (&base_design.refines, &cand_design.refines) {
            (None, None) => {}
            (Some(b), None) => changes.push(RequirementChange {
                scope: scope.clone(),
                item_kind: "refines".into(),
                name: b.join("::"),
                change: RequirementChangeKind::Dropped,
                detail: format!("design '{}' stripped 'refines {}'", base_design.name, b.join("::")),
            }),
            (Some(b), Some(c)) if b == c => changes.push(RequirementChange {
                scope: scope.clone(),
                item_kind: "refines".into(),
                name: b.join("::"),
                change: RequirementChangeKind::Preserved,
                detail: "refines target unchanged".into(),
            }),
            (Some(b), Some(c)) => changes.push(RequirementChange {
                scope: scope.clone(),
                item_kind: "refines".into(),
                name: b.join("::"),
                change: RequirementChangeKind::Weakened,
                detail: format!(
                    "refines target changed from '{}' to '{}'",
                    b.join("::"),
                    c.join("::")
                ),
            }),
            (None, Some(c)) => changes.push(RequirementChange {
                scope: scope.clone(),
                item_kind: "refines".into(),
                name: c.join("::"),
                change: RequirementChangeKind::Strengthened,
                detail: format!("added 'refines {}'", c.join("::")),
            }),
        }

        let base_glues: Vec<String> = base_design
            .glues
            .iter()
            .map(|g| g.expr.to_string())
            .collect();
        let cand_glues: Vec<String> = cand_design
            .glues
            .iter()
            .map(|g| g.expr.to_string())
            .collect();
        for g in &base_glues {
            if cand_glues.contains(g) {
                changes.push(RequirementChange {
                    scope: scope.clone(),
                    item_kind: "glue".into(),
                    name: g.clone(),
                    change: RequirementChangeKind::Preserved,
                    detail: "glue invariant unchanged".into(),
                });
            } else {
                changes.push(RequirementChange {
                    scope: scope.clone(),
                    item_kind: "glue".into(),
                    name: g.clone(),
                    change: RequirementChangeKind::Dropped,
                    detail: "glue invariant removed or altered".into(),
                });
            }
        }
        for g in &cand_glues {
            if !base_glues.contains(g) {
                changes.push(RequirementChange {
                    scope: scope.clone(),
                    item_kind: "glue".into(),
                    name: g.clone(),
                    change: RequirementChangeKind::Strengthened,
                    detail: "new glue invariant added".into(),
                });
            }
        }
        diff_verify_blocks(&base_design.verifies, &cand_design.verifies, &scope, changes);
    }

    // 3. Scope-level verify blocks (Track A / standalone contracts / module verifies).
    diff_verify_blocks(base_verifies, cand_verifies, scope_prefix, changes);
}

fn diff_spec(
    base: &SpecDecl,
    cand: &SpecDecl,
    scope: &str,
    changes: &mut Vec<RequirementChange>,
) {
    // Milestones.
    for ms in &base.milestones {
        if cand.has_milestone(&ms.name) {
            changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "milestone".into(),
                name: ms.name.clone(),
                change: RequirementChangeKind::Preserved,
                detail: "milestone preserved".into(),
            });
        } else {
            changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "milestone".into(),
                name: ms.name.clone(),
                change: RequirementChangeKind::Dropped,
                detail: "milestone deleted".into(),
            });
        }
    }
    for ms in &cand.milestones {
        if !base.has_milestone(&ms.name) {
            changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "milestone".into(),
                name: ms.name.clone(),
                change: RequirementChangeKind::Strengthened,
                detail: "new milestone added".into(),
            });
        }
    }

    // State variables (type or init alteration may weaken the contract).
    for sv in &base.states {
        match cand.states.iter().find(|c| c.name == sv.name) {
            None => changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "state".into(),
                name: sv.name.clone(),
                change: RequirementChangeKind::Dropped,
                detail: "spec state removed".into(),
            }),
            Some(cs) if cs.ty == sv.ty && cs.init == sv.init => changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "state".into(),
                name: sv.name.clone(),
                change: RequirementChangeKind::Preserved,
                detail: "spec state unchanged".into(),
            }),
            Some(_) => changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "state".into(),
                name: sv.name.clone(),
                change: RequirementChangeKind::Weakened,
                detail: "spec state type or initializer changed".into(),
            }),
        }
    }

    // Roles (frozen requirement automaton N_req).
    for role in &base.roles {
        match cand.roles.iter().find(|r| r.name == role.name) {
            None => changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "role".into(),
                name: role.name.clone(),
                change: RequirementChangeKind::Dropped,
                detail: "spec role removed".into(),
            }),
            Some(cr) if cr.strip_spans() == role.strip_spans() => changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "role".into(),
                name: role.name.clone(),
                change: RequirementChangeKind::Preserved,
                detail: "spec role unchanged".into(),
            }),
            Some(cr) => {
                let detail = if cr.instances != role.instances {
                    format!(
                        "spec role multiplicity changed from {} to {}",
                        role.instances, cr.instances
                    )
                } else {
                    "spec role transition rules changed".into()
                };
                changes.push(RequirementChange {
                    scope: scope.to_string(),
                    item_kind: "role".into(),
                    name: role.name.clone(),
                    change: RequirementChangeKind::Weakened,
                    detail,
                });
            }
        }
    }
    for cr in &cand.roles {
        if !base.roles.iter().any(|r| r.name == cr.name) {
            changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "role".into(),
                name: cr.name.clone(),
                change: RequirementChangeKind::Weakened,
                detail: "added role in frozen spec may weaken refinement baseline".into(),
            });
        }
    }

    diff_verify_blocks(&base.verifies, &cand.verifies, scope, changes);
}

fn diff_verify_blocks(
    base_blocks: &[VerifyBlock],
    cand_blocks: &[VerifyBlock],
    scope: &str,
    changes: &mut Vec<RequirementChange>,
) {
    let base_map = index_rules(base_blocks);
    let cand_map = index_rules(cand_blocks);

    for (key, base_rules) in &base_map {
        let Some(cand_rules) = cand_map.get(key) else {
            for _ in base_rules {
                changes.push(RequirementChange {
                    scope: scope.to_string(),
                    item_kind: "verify_rule".into(),
                    name: key.clone(),
                    change: RequirementChangeKind::Dropped,
                    detail: format!("verification rule '{key}' was removed"),
                });
            }
            continue;
        };

        let mut cand_used = vec![false; cand_rules.len()];
        let mut base_unmatched = Vec::new();

        // First pass: exact matches (preserved).
        for base_rule in base_rules {
            if let Some(pos) = cand_rules.iter().enumerate().find_map(|(i, c)| {
                (!cand_used[i]
                    && base_rule.kind == c.kind
                    && base_rule.non_vacuous == c.non_vacuous)
                    .then_some(i)
            }) {
                cand_used[pos] = true;
                changes.push(RequirementChange {
                    scope: scope.to_string(),
                    item_kind: "verify_rule".into(),
                    name: key.clone(),
                    change: RequirementChangeKind::Preserved,
                    detail: "rule unchanged".into(),
                });
            } else {
                base_unmatched.push(*base_rule);
            }
        }

        // Second pass: non_vacuous false -> true strengthenings.
        let mut still_unmatched = Vec::new();
        for base_rule in base_unmatched {
            if let Some(pos) = cand_rules.iter().enumerate().find_map(|(i, c)| {
                (!cand_used[i]
                    && base_rule.kind == c.kind
                    && !base_rule.non_vacuous
                    && c.non_vacuous)
                    .then_some(i)
            }) {
                cand_used[pos] = true;
                changes.push(RequirementChange {
                    scope: scope.to_string(),
                    item_kind: "verify_rule".into(),
                    name: key.clone(),
                    change: RequirementChangeKind::Strengthened,
                    detail: "non_vacuous enabled".into(),
                });
            } else {
                still_unmatched.push(base_rule);
            }
        }

        let cand_unmatched: Vec<&VerifyRule> = cand_rules
            .iter()
            .enumerate()
            .filter_map(|(i, c)| (!cand_used[i]).then_some(*c))
            .collect();

        if still_unmatched.len() == 1
            && cand_unmatched.len() == 1
            && still_unmatched[0].id.is_some()
        {
            let base_rule = still_unmatched[0];
            let cand_rule = cand_unmatched[0];
            let detail = if base_rule.non_vacuous && !cand_rule.non_vacuous {
                "non_vacuous was disabled".into()
            } else if base_rule.kind.scope() != cand_rule.kind.scope() {
                format!(
                    "scope changed from ({}) to ({})",
                    base_rule.kind.scope().join(", "),
                    cand_rule.kind.scope().join(", ")
                )
            } else {
                "rule predicate or parameters changed".into()
            };
            changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "verify_rule".into(),
                name: key.clone(),
                change: RequirementChangeKind::Weakened,
                detail,
            });
        } else {
            for _ in still_unmatched {
                changes.push(RequirementChange {
                    scope: scope.to_string(),
                    item_kind: "verify_rule".into(),
                    name: key.clone(),
                    change: RequirementChangeKind::Dropped,
                    detail: format!("verification rule '{key}' was removed or altered"),
                });
            }
            for _ in cand_unmatched {
                changes.push(RequirementChange {
                    scope: scope.to_string(),
                    item_kind: "verify_rule".into(),
                    name: key.clone(),
                    change: RequirementChangeKind::Strengthened,
                    detail: format!("new verification rule '{key}' added"),
                });
            }
        }
    }

    for (key, cand_rules) in &cand_map {
        if !base_map.contains_key(key) {
            for _ in cand_rules {
                changes.push(RequirementChange {
                    scope: scope.to_string(),
                    item_kind: "verify_rule".into(),
                    name: key.clone(),
                    change: RequirementChangeKind::Strengthened,
                    detail: format!("new verification rule '{key}' added"),
                });
            }
        }
    }
}

fn index_rules(blocks: &[VerifyBlock]) -> BTreeMap<String, Vec<&VerifyRule>> {
    let mut map: BTreeMap<String, Vec<&VerifyRule>> = BTreeMap::new();
    for block in blocks {
        let prefix = block.name.as_deref().unwrap_or("");
        for rule in &block.rules {
            let key = if prefix.is_empty() {
                rule.stable_key()
            } else {
                format!("{prefix}::{}", rule.stable_key())
            };
            map.entry(key).or_default().push(rule);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conc::*;
    use crate::req::*;
    use crate::spec::*;
    use concir_core::expr::parse_expr;
    use concir_core::interfaces::DialectVerifier;
    use concir_core::loc::Location;
    use concir_core::ty::Type;

    fn sample_unit() -> ConcUnit {
        ConcUnit {
            specs: vec![SpecDecl {
                name: "S".into(),
                states: vec![StateVarDecl {
                    name: "x".into(),
                    ty: Type::BoundedInt { lo: 0, hi: 10 },
                    init: parse_expr("0").unwrap(),
                    loc: Location::Unknown,
                }],
                milestones: vec![MilestoneDecl {
                    name: "m1".into(),
                    loc: Location::Unknown,
                }],
                roles: vec![RoleDecl {
                    name: "Worker".into(),
                    instances: 1,
                    rules: vec![RoleRule {
                        from: "idle".into(),
                        to: "done".into(),
                        guard: Some(parse_expr("x == 0").unwrap()),
                        body: vec![
                            RuleStmt::Assign {
                                target: "x".into(),
                                expr: parse_expr("1").unwrap(),
                                loc: Location::Unknown,
                            },
                            RuleStmt::Emit {
                                milestone: "m1".into(),
                                loc: Location::Unknown,
                            },
                        ],
                        loc: Location::Unknown,
                    }],
                    loc: Location::Unknown,
                }],
                verifies: vec![VerifyBlock {
                    name: None,
                    rules: vec![VerifyRule {
                        id: Some("bound".into()),
                        kind: VerifyRuleKind::Invariant {
                            scope: vec![],
                            expr: parse_expr("x <= 10").unwrap(),
                        },
                        non_vacuous: true,
                        loc: Location::Unknown,
                    }],
                    loc: Location::Unknown,
                }],
                loc: Location::Unknown,
            }],
            designs: vec![DesignDecl {
                name: "D".into(),
                refines: Some(vec!["S".into()]),
                resources: vec![
                    ResourceDecl {
                        is_pub: false,
                        name: "mtx".into(),
                        kind: ResourceKind::Mutex {
                            is_async: false,
                            fields: vec![FieldInit {
                                name: "v".into(),
                                ty: Type::BoundedInt { lo: 0, hi: 10 },
                                init: Some(parse_expr("0").unwrap()),
                                loc: Location::Unknown,
                            }],
                        },
                        loc: Location::Unknown,
                    },
                    ResourceDecl {
                        is_pub: false,
                        name: "cv".into(),
                        kind: ResourceKind::Condvar {
                            on_lock: vec!["mtx".into()],
                        },
                        loc: Location::Unknown,
                    },
                ],
                glues: vec![GlueDecl {
                    expr: parse_expr("S.x == mtx.v").unwrap(),
                    loc: Location::Unknown,
                }],
                tasks: vec![TaskDecl {
                    is_pub: false,
                    is_async: false,
                    is_entry: false,
                    name: "worker".into(),
                    bound: Some(1),
                    body: Block {
                        stmts: vec![Stmt::Lock {
                            mode: LockMode::Mutex,
                            guard: None,
                            resource: vec!["mtx".into()],
                            body: Block {
                                stmts: vec![Stmt::WaitWhile {
                                    condvar: "cv".into(),
                                    cond: parse_expr("mtx.v == 0").unwrap(),
                                    body: None,
                                    loc: Location::Unknown,
                                }],
                                loc: Location::Unknown,
                            },
                            loc: Location::Unknown,
                        }],
                        loc: Location::Unknown,
                    },
                    loc: Location::Unknown,
                }],
                functions: vec![],
                verifies: vec![],
                loc: Location::Unknown,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn valid_unit_passes_and_anti_cheating_diff_catches_mutations() {
        let base = sample_unit();
        let diags = base.verify_dialect();
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");

        // Identical -> safe.
        assert!(diff_requirements(&base, &base).preservation_safe);

        // Adding a rule -> Strengthened, still safe.
        let mut strengthened = base.clone();
        strengthened.specs[0].verifies[0].rules.push(VerifyRule {
            id: Some("df".into()),
            kind: VerifyRuleKind::DeadlockFree,
            non_vacuous: true,
            loc: Location::Unknown,
        });
        let rep = diff_requirements(&base, &strengthened);
        assert!(rep.preservation_safe);
        assert!(rep
            .changes
            .iter()
            .any(|c| c.change == RequirementChangeKind::Strengthened));

        // Dropping a verify rule -> unsafe.
        let mut dropped_rule = base.clone();
        dropped_rule.specs[0].verifies[0].rules.clear();
        let rep = diff_requirements(&base, &dropped_rule);
        assert!(!rep.preservation_safe);
        assert!(rep
            .changes
            .iter()
            .any(|c| c.change == RequirementChangeKind::Dropped && c.item_kind == "verify_rule"));

        // Dropping a milestone -> unsafe.
        let mut dropped_ms = base.clone();
        dropped_ms.specs[0].milestones.clear();
        let rep = diff_requirements(&base, &dropped_ms);
        assert!(!rep.preservation_safe);
        assert!(rep
            .changes
            .iter()
            .any(|c| c.change == RequirementChangeKind::Dropped && c.item_kind == "milestone"));

        // Weakening an invariant predicate -> unsafe.
        let mut weakened = base.clone();
        weakened.specs[0].verifies[0].rules[0].kind = VerifyRuleKind::Invariant {
            scope: vec![],
            expr: parse_expr("x <= 100").unwrap(),
        };
        let rep = diff_requirements(&base, &weakened);
        assert!(!rep.preservation_safe);
        assert!(rep
            .changes
            .iter()
            .any(|c| c.change == RequirementChangeKind::Weakened));
    }

    #[test]
    fn conc_verifier_catches_unprotected_access_wait_without_lock_await_and_impure_hole() {
        let mut u = sample_unit();
        // Unprotected access outside lock (C301).
        u.designs[0].tasks[0].body.stmts.push(Stmt::Assign {
            target: parse_expr("mtx.v").unwrap(),
            value: parse_expr("2").unwrap(),
            loc: Location::Unknown,
        });
        // Wait without lock (C302).
        u.designs[0].tasks[0].body.stmts.push(Stmt::WaitWhile {
            condvar: "cv".into(),
            cond: parse_expr("false").unwrap(),
            body: None,
            loc: Location::Unknown,
        });
        // Impure @hole containing lock (C501).
        u.designs[0].tasks[0].body.stmts.push(Stmt::Hole(HoleSpec {
            id: "h1".into(),
            desc: "bad hole".into(),
            effects: vec![],
            modeled_body: Some(Block {
                stmts: vec![Stmt::Notify {
                    condvar: "cv".into(),
                    all: true,
                    loc: Location::Unknown,
                }],
                loc: Location::Unknown,
            }),
            emit: None,
            loc: Location::Unknown,
        }));
        let diags = u.verify_dialect();
        assert!(diags.iter().any(|d| d.code == "C301"), "{diags:?}");
        assert!(diags.iter().any(|d| d.code == "C302"), "{diags:?}");
        assert!(diags.iter().any(|d| d.code == "C501"), "{diags:?}");

        // Blocking mutex across await fails (C401), async mutex passes.
        let mut async_u = sample_unit();
        async_u.designs[0].tasks[0].is_async = true;
        async_u.designs[0].tasks[0].body.stmts = vec![Stmt::Lock {
            mode: LockMode::Mutex,
            guard: None,
            resource: vec!["mtx".into()],
            body: Block {
                stmts: vec![Stmt::Await {
                    target: AwaitTarget::Handle("h".into()),
                    loc: Location::Unknown,
                }],
                loc: Location::Unknown,
            },
            loc: Location::Unknown,
        }];
        assert!(async_u.verify_dialect().iter().any(|d| d.code == "C401"));

        if let ResourceKind::Mutex { is_async, .. } = &mut async_u.designs[0].resources[0].kind {
            *is_async = true;
        }
        assert!(async_u.verify_dialect().is_empty());

        // Write under RwLock read fails (C301).
        let mut rw_u = sample_unit();
        rw_u.designs[0].resources[0].kind = ResourceKind::RwLock {
            is_async: false,
            fields: vec![FieldInit {
                name: "v".into(),
                ty: Type::Bool,
                init: Some(parse_expr("false").unwrap()),
                loc: Location::Unknown,
            }],
        };
        rw_u.designs[0].tasks[0].body.stmts = vec![Stmt::Lock {
            mode: LockMode::RwRead,
            guard: None,
            resource: vec!["mtx".into()],
            body: Block {
                stmts: vec![Stmt::Assign {
                    target: parse_expr("mtx.v").unwrap(),
                    value: parse_expr("true").unwrap(),
                    loc: Location::Unknown,
                }],
                loc: Location::Unknown,
            },
            loc: Location::Unknown,
        }];
        assert!(rw_u.verify_dialect().iter().any(|d| d.code == "C301"));

        // U3 temporary mitigation: Atomic* and pure local helper call inside @hole emit C501.
        let mut hole_u = sample_unit();
        hole_u.designs[0].resources.push(ResourceDecl {
            is_pub: false,
            name: "cnt".into(),
            kind: ResourceKind::Atomic {
                ty: Type::BoundedInt { lo: 0, hi: 10 },
                init: parse_expr("0").unwrap(),
            },
            loc: Location::Unknown,
        });
        hole_u.designs[0].functions.push(FnDecl {
            is_pub: false,
            is_async: false,
            name: "pure_helper".into(),
            params: vec![],
            returns: Some(Type::Int),
            requires_locks: vec![],
            body: FnBody::Block(Block {
                stmts: vec![Stmt::Return {
                    value: Some(parse_expr("1").unwrap()),
                    loc: Location::Unknown,
                }],
                loc: Location::Unknown,
            }),
            loc: Location::Unknown,
        });
        hole_u.designs[0].tasks[0].body.stmts = vec![Stmt::Hole(HoleSpec {
            id: "h_mitig".into(),
            desc: "mitigation".into(),
            effects: vec![],
            modeled_body: Some(Block {
                stmts: vec![
                    Stmt::AtomicStore {
                        resource: "cnt".into(),
                        value: parse_expr("1").unwrap(),
                        ordering: Some(MemoryOrder::Relaxed),
                        loc: Location::Unknown,
                    },
                    Stmt::CallStmt {
                        func: vec!["pure_helper".into()],
                        args: vec![],
                        loc: Location::Unknown,
                    },
                ],
                loc: Location::Unknown,
            }),
            emit: None,
            loc: Location::Unknown,
        })];
        let h_diags = hole_u.verify_dialect();
        assert!(
            h_diags.iter().filter(|d| d.code == "C501").count() >= 2,
            "expected C501 for both AtomicStore and pure helper call in @hole: {h_diags:?}"
        );

        // U4 Option A: channel capacity == 0 emits C102.
        let mut ch_u = sample_unit();
        ch_u.designs[0].resources.push(ResourceDecl {
            is_pub: false,
            name: "rz".into(),
            kind: ResourceKind::Channel {
                elem_ty: Type::BoundedInt { lo: 0, hi: 10 },
                capacity: 0,
            },
            loc: Location::Unknown,
        });
        assert!(
            ch_u.verify_dialect().iter().any(|d| d.code == "C102"),
            "expected C102 for zero-capacity channel"
        );
    }
}
