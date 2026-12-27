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

    // 1. Top-level specs.
    let cand_specs: BTreeMap<&str, &SpecDecl> = candidate
        .specs
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    for base_spec in &baseline.specs {
        let scope = format!("spec::{}", base_spec.name);
        let Some(cand_spec) = cand_specs.get(base_spec.name.as_str()).copied() else {
            changes.push(RequirementChange {
                scope,
                item_kind: "spec".into(),
                name: base_spec.name.clone(),
                change: RequirementChangeKind::Dropped,
                detail: "spec block removed".into(),
            });
            continue;
        };
        diff_spec(base_spec, cand_spec, &scope, &mut changes);
    }

    // 2. Design glues and design-scoped verify blocks.
    let cand_designs: BTreeMap<&str, _> = candidate
        .designs
        .iter()
        .map(|d| (d.name.as_str(), d))
        .collect();
    for base_design in &baseline.designs {
        let scope = format!("design::{}", base_design.name);
        let Some(cand_design) = cand_designs.get(base_design.name.as_str()).copied() else {
            continue;
        };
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
        diff_verify_blocks(
            &base_design.verifies,
            &cand_design.verifies,
            &scope,
            &mut changes,
        );
    }

    // 3. Top-level verify blocks (Track A / standalone contracts).
    diff_verify_blocks(&baseline.verifies, &candidate.verifies, "root", &mut changes);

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

    for (key, base_rule) in &base_map {
        let Some(cand_rule) = cand_map.get(key) else {
            changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "verify_rule".into(),
                name: key.clone(),
                change: RequirementChangeKind::Dropped,
                detail: format!("verification rule '{key}' was removed"),
            });
            continue;
        };
        if base_rule.kind == cand_rule.kind && base_rule.non_vacuous == cand_rule.non_vacuous {
            changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "verify_rule".into(),
                name: key.clone(),
                change: RequirementChangeKind::Preserved,
                detail: "rule unchanged".into(),
            });
        } else if base_rule.kind == cand_rule.kind && !base_rule.non_vacuous && cand_rule.non_vacuous
        {
            changes.push(RequirementChange {
                scope: scope.to_string(),
                item_kind: "verify_rule".into(),
                name: key.clone(),
                change: RequirementChangeKind::Strengthened,
                detail: "non_vacuous enabled".into(),
            });
        } else {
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
        }
    }

    for key in cand_map.keys() {
        if !base_map.contains_key(key) {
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

fn index_rules(blocks: &[VerifyBlock]) -> BTreeMap<String, &VerifyRule> {
    let mut map = BTreeMap::new();
    for block in blocks {
        let prefix = block.name.as_deref().unwrap_or("");
        for rule in &block.rules {
            let key = if prefix.is_empty() {
                rule.stable_key()
            } else {
                format!("{prefix}::{}", rule.stable_key())
            };
            map.insert(key, rule);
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
    }
}
