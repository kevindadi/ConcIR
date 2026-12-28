//! Path-sensitive design-time critical-section SSA (`cs` dialect) extractor from `conc`.
//!
//! Preserves `if`/`else` branch conditions in `CsTerminator::Branch`, substitutes symbolic
//! pre-state variables (`pre(lock.field)`), and emits maximal nested critical sections so
//! `concir-smt` can prove `conserves`, `bounds`, `monotonic`, and `invariant` before implementation.

use std::collections::BTreeMap;

use concir_core::expr::{BuiltinFn, CoreExpr};
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_dialects::conc::{Block, DesignDecl, FnBody, LockMode, ResourceKind, Stmt};
use concir_dialects::cs::{
    CriticalSection, CsBlock, CsExit, CsModule, CsTerminator, ExitKind, InitState,
};

/// Extract all [`InitState`]s and path-sensitive [`CriticalSection`]s from a [`DesignDecl`].
pub fn extract_design_cs(design: &DesignDecl) -> CsModule {
    let mut initializations = Vec::new();
    let mut sections = Vec::new();
    let mut field_types: BTreeMap<String, Type> = BTreeMap::new();

    for res in &design.resources {
        match &res.kind {
            ResourceKind::Mutex { fields, .. } | ResourceKind::RwLock { fields, .. } => {
                let mut values = BTreeMap::new();
                let mut complete = true;
                for f in fields {
                    let key = format!("{}.{}", res.name, f.name);
                    if f.ty.is_modeled_default() || matches!(f.ty, Type::Int) {
                        field_types.insert(key.clone(), f.ty.clone());
                        if let Some(init) = &f.init {
                            values.insert(key, init.clone());
                        } else {
                            complete = false;
                        }
                    }
                }
                initializations.push(InitState {
                    function: format!("{}::init", design.name),
                    lock: res.name.clone(),
                    values,
                    complete,
                    loc: res.loc.clone(),
                });
            }
            _ => {}
        }
    }

    for task in &design.tasks {
        let mut active_locks = Vec::new();
        let mut read_locks = Vec::new();
        collect_sections(
            &task.name,
            &task.body,
            &mut active_locks,
            &mut read_locks,
            &field_types,
            &mut sections,
        );
    }

    for func in &design.functions {
        let mut active_locks = func.requires_locks.clone();
        let mut read_locks = Vec::new();
        match &func.body {
            FnBody::Block(block) => {
                if !func.requires_locks.is_empty() {
                    emit_section(
                        &func.name,
                        &block.stmts,
                        &active_locks,
                        &read_locks,
                        &field_types,
                        &func.loc,
                        &mut sections,
                    );
                } else {
                    collect_sections(
                        &func.name,
                        block,
                        &mut active_locks,
                        &mut read_locks,
                        &field_types,
                        &mut sections,
                    );
                }
            }
            FnBody::Hole(hole) => {
                if !func.requires_locks.is_empty() {
                    let stmts = hole
                        .modeled_body
                        .as_ref()
                        .map(|b| b.stmts.clone())
                        .unwrap_or_default();
                    let mut sec = build_section(
                        &func.name,
                        &stmts,
                        &active_locks,
                        &read_locks,
                        &field_types,
                        &hole.loc,
                    );
                    if hole.modeled_body.is_none() {
                        sec.complete = false;
                    }
                    sections.push(sec);
                }
            }
        }
    }

    CsModule {
        sections,
        initializations,
        facts: Default::default(),
    }
}

fn build_section(
    fn_name: &str,
    raw_stmts: &[Stmt],
    active_locks: &[String],
    read_locks: &[String],
    field_types: &BTreeMap<String, Type>,
    loc: &Location,
) -> CriticalSection {
    let mut inputs = BTreeMap::new();
    let mut env = BTreeMap::new();
    for (k, ty) in field_types {
        if active_locks
            .iter()
            .chain(read_locks.iter())
            .any(|lk| k.starts_with(&format!("{lk}.")))
        {
            inputs.insert(k.clone(), ty.clone());
            env.insert(k.clone(), pre_expr(k));
        }
    }
    let mut blocks = Vec::new();
    let mut complete = true;
    let flat_stmts = flatten_holes(raw_stmts, &mut complete);
    build_cfg(
        &flat_stmts,
        env,
        BTreeMap::new(),
        &mut blocks,
        &mut inputs,
        field_types,
        &mut complete,
        loc,
    );
    CriticalSection {
        function: fn_name.to_string(),
        locks: active_locks.to_vec(),
        inputs,
        blocks,
        complete,
        loc: loc.clone(),
    }
}

fn emit_section(
    fn_name: &str,
    raw_stmts: &[Stmt],
    active_locks: &[String],
    read_locks: &[String],
    field_types: &BTreeMap<String, Type>,
    loc: &Location,
    out: &mut Vec<CriticalSection>,
) {
    out.push(build_section(
        fn_name,
        raw_stmts,
        active_locks,
        read_locks,
        field_types,
        loc,
    ));
}

fn collect_sections(
    fn_name: &str,
    block: &Block,
    active_locks: &mut Vec<String>,
    read_locks: &mut Vec<String>,
    field_types: &BTreeMap<String, Type>,
    out: &mut Vec<CriticalSection>,
) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Lock {
                mode,
                resource,
                body,
                loc,
                ..
            } => {
                let rname = resource.join("::");
                if *mode != LockMode::RwRead {
                    active_locks.push(rname);
                    let only_nested_lock = body.stmts.len() == 1
                        && matches!(&body.stmts[0], Stmt::Lock { mode, .. } if *mode != LockMode::RwRead);
                    if only_nested_lock {
                        collect_sections(fn_name, body, active_locks, read_locks, field_types, out);
                    } else {
                        emit_section(
                            fn_name,
                            &body.stmts,
                            active_locks,
                            read_locks,
                            field_types,
                            loc,
                            out,
                        );
                    }
                    active_locks.pop();
                } else {
                    read_locks.push(rname);
                    collect_sections(fn_name, body, active_locks, read_locks, field_types, out);
                    read_locks.pop();
                }
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_sections(fn_name, then_body, active_locks, read_locks, field_types, out);
                if let Some(eb) = else_body {
                    collect_sections(fn_name, eb, active_locks, read_locks, field_types, out);
                }
            }
            Stmt::While { body, .. } => {
                collect_sections(fn_name, body, active_locks, read_locks, field_types, out);
            }
            Stmt::Match { arms, .. } => {
                for arm in arms {
                    collect_sections(fn_name, &arm.body, active_locks, read_locks, field_types, out);
                }
            }
            Stmt::Select { arms, .. } => {
                for arm in arms {
                    let abody = match arm {
                        concir_dialects::conc::SelectArm::Recv { body, .. }
                        | concir_dialects::conc::SelectArm::Wait { body, .. }
                        | concir_dialects::conc::SelectArm::Acquire { body, .. }
                        | concir_dialects::conc::SelectArm::Default { body, .. } => body,
                    };
                    collect_sections(fn_name, abody, active_locks, read_locks, field_types, out);
                }
            }
            Stmt::WaitWhile {
                body: Some(wb), ..
            } => {
                collect_sections(fn_name, wb, active_locks, read_locks, field_types, out);
            }
            Stmt::Hole(h) => {
                if let Some(hb) = &h.modeled_body {
                    collect_sections(fn_name, hb, active_locks, read_locks, field_types, out);
                }
            }
            _ => {}
        }
    }
}

fn flatten_holes(stmts: &[Stmt], complete: &mut bool) -> Vec<Stmt> {
    let mut out = Vec::new();
    for st in stmts {
        match st {
            Stmt::Hole(h) => {
                if let Some(body) = &h.modeled_body {
                    out.extend(flatten_holes(&body.stmts, complete));
                } else {
                    // An unmodeled hole inside a lock may mutate guarded fields outside SMT visibility.
                    if h.effects.iter().any(|e| {
                        matches!(e.kind, concir_dialects::conc::HoleEffectKind::Writes)
                    }) {
                        *complete = false;
                    }
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                loc,
            } => {
                out.push(Stmt::If {
                    cond: cond.clone(),
                    then_body: Block {
                        stmts: flatten_holes(&then_body.stmts, complete),
                        loc: then_body.loc.clone(),
                    },
                    else_body: else_body.as_ref().map(|eb| Block {
                        stmts: flatten_holes(&eb.stmts, complete),
                        loc: eb.loc.clone(),
                    }),
                    loc: loc.clone(),
                });
            }
            Stmt::Lock {
                mode,
                guard,
                resource,
                body,
                loc,
            } => {
                out.push(Stmt::Lock {
                    mode: *mode,
                    guard: guard.clone(),
                    resource: resource.clone(),
                    body: Block {
                        stmts: flatten_holes(&body.stmts, complete),
                        loc: body.loc.clone(),
                    },
                    loc: loc.clone(),
                });
            }
            Stmt::Match {
                scrutinee,
                arms,
                loc,
            } => {
                out.push(Stmt::Match {
                    scrutinee: scrutinee.clone(),
                    arms: arms
                        .iter()
                        .map(|a| concir_dialects::conc::MatchArm {
                            pattern: a.pattern.clone(),
                            body: Block {
                                stmts: flatten_holes(&a.body.stmts, complete),
                                loc: a.body.loc.clone(),
                            },
                            loc: a.loc.clone(),
                        })
                        .collect(),
                    loc: loc.clone(),
                });
            }
            other => out.push(other.clone()),
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_cfg(
    stmts: &[Stmt],
    mut env: BTreeMap<String, CoreExpr>,
    mut post: BTreeMap<String, CoreExpr>,
    blocks: &mut Vec<CsBlock>,
    inputs: &mut BTreeMap<String, Type>,
    field_types: &BTreeMap<String, Type>,
    complete: &mut bool,
    fallback_loc: &Location,
) -> u32 {
    let mut bindings = Vec::new();
    for (idx, stmt) in stmts.iter().enumerate() {
        match stmt {
            Stmt::Let {
                name,
                init: concir_dialects::conc::LetInit::Expr(e),
                ..
            } => {
                let rhs = subst_expr(e, &env);
                bindings.push((name.clone(), rhs.clone()));
                env.insert(name.clone(), rhs);
            }
            Stmt::Let { .. }
            | Stmt::While { .. }
            | Stmt::CallStmt { .. }
            | Stmt::Await { .. }
            | Stmt::Select { .. }
            | Stmt::Join { .. }
            | Stmt::Scope { .. } => {
                *complete = false;
            }
            Stmt::Lock {
                resource,
                body,
                ..
            } => {
                let rname = resource.join("::");
                let prefix = format!("{rname}.");
                for (k, ty) in field_types {
                    if k.starts_with(&prefix) && !inputs.contains_key(k) {
                        inputs.insert(k.clone(), ty.clone());
                        env.entry(k.clone()).or_insert_with(|| pre_expr(k));
                    }
                }
                let rest = &stmts[idx + 1..];
                let mut combined = body.stmts.clone();
                combined.extend_from_slice(rest);
                return build_cfg(
                    &combined,
                    env,
                    post,
                    blocks,
                    inputs,
                    field_types,
                    complete,
                    fallback_loc,
                );
            }
            Stmt::Unlock { loc, .. } => {
                if stmts[idx + 1..].iter().any(stmt_may_mutate) {
                    *complete = false;
                }
                let id = blocks.len() as u32;
                blocks.push(CsBlock {
                    bindings,
                    terminator: CsTerminator::Exit(CsExit {
                        kind: ExitKind::DropExit,
                        post,
                        loc: loc.clone(),
                    }),
                });
                return id;
            }
            Stmt::WaitWhile { body, loc, .. } => {
                if body.is_some() || stmts[idx + 1..].iter().any(stmt_may_mutate) {
                    *complete = false;
                }
                let id = blocks.len() as u32;
                blocks.push(CsBlock {
                    bindings,
                    terminator: CsTerminator::Exit(CsExit {
                        kind: ExitKind::Normal,
                        post,
                        loc: loc.clone(),
                    }),
                });
                return id;
            }
            Stmt::Assign { target, value, .. } => {
                let key = target.to_string();
                let rhs = subst_expr(value, &env);
                bindings.push((key.clone(), rhs.clone()));
                env.insert(key.clone(), rhs.clone());
                post.insert(key, rhs);
            }
            Stmt::Return { loc, .. } => {
                let id = blocks.len() as u32;
                blocks.push(CsBlock {
                    bindings,
                    terminator: CsTerminator::Exit(CsExit {
                        kind: ExitKind::Normal,
                        post,
                        loc: loc.clone(),
                    }),
                });
                return id;
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                loc,
            } => {
                let cur_id = blocks.len() as u32;
                blocks.push(CsBlock {
                    bindings,
                    terminator: CsTerminator::Goto { target: 0 },
                });
                let rest = &stmts[idx + 1..];
                let mut then_stmts = then_body.stmts.clone();
                then_stmts.extend_from_slice(rest);
                let mut else_stmts = else_body
                    .as_ref()
                    .map(|b| b.stmts.clone())
                    .unwrap_or_default();
                else_stmts.extend_from_slice(rest);

                let cond_expr = subst_expr(cond, &env);
                let then_bb = build_cfg(
                    &then_stmts,
                    env.clone(),
                    post.clone(),
                    blocks,
                    inputs,
                    field_types,
                    complete,
                    loc,
                );
                let else_bb = build_cfg(
                    &else_stmts,
                    env,
                    post,
                    blocks,
                    inputs,
                    field_types,
                    complete,
                    loc,
                );
                blocks[cur_id as usize].terminator = CsTerminator::Branch {
                    cond: cond_expr,
                    then_bb,
                    else_bb,
                };
                return cur_id;
            }
            Stmt::Match {
                scrutinee,
                arms,
                loc,
            } => {
                let rest = &stmts[idx + 1..];
                let scr = subst_expr(scrutinee, &env);
                let mut branch_bb = build_match_chain(
                    &scr,
                    arms,
                    rest,
                    &env,
                    &post,
                    blocks,
                    inputs,
                    field_types,
                    complete,
                    loc,
                    &mut bindings,
                );
                if branch_bb.is_none() {
                    let mut fallback = Vec::new();
                    fallback.extend_from_slice(rest);
                    branch_bb = Some(build_cfg(
                        &fallback,
                        env,
                        post,
                        blocks,
                        inputs,
                        field_types,
                        complete,
                        loc,
                    ));
                }
                return branch_bb.unwrap();
            }
            Stmt::Notify { .. }
            | Stmt::SemOp { .. }
            | Stmt::Send { .. }
            | Stmt::AtomicStore { .. }
            | Stmt::Emit { .. }
            | Stmt::Hole(_) => {}
        }
    }

    let id = blocks.len() as u32;
    blocks.push(CsBlock {
        bindings,
        terminator: CsTerminator::Exit(CsExit {
            kind: ExitKind::Normal,
            post,
            loc: fallback_loc.clone(),
        }),
    });
    id
}

#[allow(clippy::too_many_arguments)]
fn build_match_chain(
    scr: &CoreExpr,
    arms: &[concir_dialects::conc::MatchArm],
    rest: &[Stmt],
    env: &BTreeMap<String, CoreExpr>,
    post: &BTreeMap<String, CoreExpr>,
    blocks: &mut Vec<CsBlock>,
    inputs: &mut BTreeMap<String, Type>,
    field_types: &BTreeMap<String, Type>,
    complete: &mut bool,
    loc: &Location,
    leading_bindings: &mut Vec<(String, CoreExpr)>,
) -> Option<u32> {
    if arms.is_empty() {
        return None;
    }
    let first = &arms[0];
    let mut arm_stmts = first.body.stmts.clone();
    arm_stmts.extend_from_slice(rest);
    if matches!(first.pattern, concir_dialects::conc::MatchPattern::Wildcard) || arms.len() == 1 {
        let b = std::mem::take(leading_bindings);
        if b.is_empty() {
            return Some(build_cfg(
                &arm_stmts,
                env.clone(),
                post.clone(),
                blocks,
                inputs,
                field_types,
                complete,
                loc,
            ));
        }
        let cur_id = blocks.len() as u32;
        blocks.push(CsBlock {
            bindings: b,
            terminator: CsTerminator::Goto { target: 0 },
        });
        let target = build_cfg(
            &arm_stmts,
            env.clone(),
            post.clone(),
            blocks,
            inputs,
            field_types,
            complete,
            loc,
        );
        blocks[cur_id as usize].terminator = CsTerminator::Goto { target };
        return Some(cur_id);
    }
    let cur_id = blocks.len() as u32;
    blocks.push(CsBlock {
        bindings: std::mem::take(leading_bindings),
        terminator: CsTerminator::Goto { target: 0 },
    });
    let rhs = match &first.pattern {
        concir_dialects::conc::MatchPattern::Int(n) => {
            CoreExpr::Lit(concir_core::expr::Literal::Int(*n))
        }
        concir_dialects::conc::MatchPattern::Bool(b) => {
            CoreExpr::Lit(concir_core::expr::Literal::Bool(*b))
        }
        concir_dialects::conc::MatchPattern::Variant(v) => CoreExpr::Ident(v.clone()),
        concir_dialects::conc::MatchPattern::Wildcard => unreachable!(),
    };
    let cond = CoreExpr::Binary {
        op: concir_core::expr::BinaryOp::Eq,
        lhs: Box::new(scr.clone()),
        rhs: Box::new(rhs),
    };
    let then_bb = build_cfg(
        &arm_stmts,
        env.clone(),
        post.clone(),
        blocks,
        inputs,
        field_types,
        complete,
        loc,
    );
    let mut empty = Vec::new();
    let else_bb = build_match_chain(
        scr,
        &arms[1..],
        rest,
        env,
        post,
        blocks,
        inputs,
        field_types,
        complete,
        loc,
        &mut empty,
    )
    .unwrap_or_else(|| {
        build_cfg(
            rest,
            env.clone(),
            post.clone(),
            blocks,
            inputs,
            field_types,
            complete,
            loc,
        )
    });
    blocks[cur_id as usize].terminator = CsTerminator::Branch {
        cond,
        then_bb,
        else_bb,
    };
    Some(cur_id)
}

fn stmt_may_mutate(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Assign { .. }
        | Stmt::CallStmt { .. }
        | Stmt::While { .. }
        | Stmt::Await { .. }
        | Stmt::Select { .. } => true,
        Stmt::Hole(h) => h.modeled_body.as_ref().is_some_and(|b| b.stmts.iter().any(stmt_may_mutate))
            || h.effects
                .iter()
                .any(|e| matches!(e.kind, concir_dialects::conc::HoleEffectKind::Writes)),
        Stmt::If {
            then_body,
            else_body,
            ..
        } => {
            then_body.stmts.iter().any(stmt_may_mutate)
                || else_body
                    .as_ref()
                    .is_some_and(|b| b.stmts.iter().any(stmt_may_mutate))
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| a.body.stmts.iter().any(stmt_may_mutate)),
        Stmt::Lock { body, .. } => body.stmts.iter().any(stmt_may_mutate),
        _ => false,
    }
}

fn pre_expr(key: &str) -> CoreExpr {
    let inner = if let Some((root, field)) = key.split_once('.') {
        CoreExpr::Field {
            base: Box::new(CoreExpr::Ident(root.to_string())),
            field: field.to_string(),
        }
    } else {
        CoreExpr::Ident(key.to_string())
    };
    CoreExpr::Builtin {
        func: BuiltinFn::Pre,
        args: vec![inner],
    }
}

fn subst_expr(expr: &CoreExpr, env: &BTreeMap<String, CoreExpr>) -> CoreExpr {
    match expr {
        CoreExpr::Ident(name) => env.get(name).cloned().unwrap_or_else(|| expr.clone()),
        CoreExpr::Field { base, field } => {
            if let CoreExpr::Ident(root) = base.as_ref() {
                let key = format!("{root}.{field}");
                if let Some(mapped) = env.get(&key) {
                    return mapped.clone();
                }
            }
            CoreExpr::Field {
                base: Box::new(subst_expr(base, env)),
                field: field.clone(),
            }
        }
        CoreExpr::Unary { op, operand } => CoreExpr::Unary {
            op: *op,
            operand: Box::new(subst_expr(operand, env)),
        },
        CoreExpr::Binary { op, lhs, rhs } => CoreExpr::Binary {
            op: *op,
            lhs: Box::new(subst_expr(lhs, env)),
            rhs: Box::new(subst_expr(rhs, env)),
        },
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => CoreExpr::If {
            cond: Box::new(subst_expr(cond, env)),
            then_br: Box::new(subst_expr(then_br, env)),
            else_br: Box::new(subst_expr(else_br, env)),
        },
        // Never substitute inside `pre(...)`.
        CoreExpr::Builtin {
            func: BuiltinFn::Pre,
            ..
        } => expr.clone(),
        CoreExpr::Builtin { func, args } => CoreExpr::Builtin {
            func: *func,
            args: args.iter().map(|a| subst_expr(a, env)).collect(),
        },
        other => other.clone(),
    }
}
