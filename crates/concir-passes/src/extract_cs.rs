//! Path-sensitive design-time critical-section SSA (`cs` dialect) extractor from `conc`.
//!
//! Preserves `if`/`else` branch conditions in `CsTerminator::Branch`, substitutes symbolic
//! pre-state variables (`pre(lock.field)`), and emits maximal nested critical sections so
//! `concir-smt` can prove `conserves`, `bounds`, `monotonic`, and `invariant` before codegen.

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
                    if f.ty.is_modeled_default() {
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
        collect_sections(
            &task.name,
            &task.body,
            &mut active_locks,
            &field_types,
            &mut sections,
        );
    }

    for func in &design.functions {
        if let FnBody::Block(block) = &func.body {
            let mut active_locks = func.requires_locks.clone();
            collect_sections(
                &func.name,
                block,
                &mut active_locks,
                &field_types,
                &mut sections,
            );
        }
    }

    CsModule {
        sections,
        initializations,
        facts: Default::default(),
    }
}

fn collect_sections(
    fn_name: &str,
    block: &Block,
    active_locks: &mut Vec<String>,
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
                    // Skip redundant partial outer section when body is solely a nested lock.
                    let only_nested_lock = body.stmts.len() == 1
                        && matches!(&body.stmts[0], Stmt::Lock { mode, .. } if *mode != LockMode::RwRead);
                    if only_nested_lock {
                        collect_sections(fn_name, body, active_locks, field_types, out);
                    } else {
                        let mut inputs = BTreeMap::new();
                        let mut env = BTreeMap::new();
                        for (k, ty) in field_types {
                            if active_locks
                                .iter()
                                .any(|lk| k.starts_with(&format!("{lk}.")))
                            {
                                inputs.insert(k.clone(), ty.clone());
                                env.insert(k.clone(), pre_expr(k));
                            }
                        }
                        let mut blocks = Vec::new();
                        let flat_stmts = flatten_holes(&body.stmts);
                        build_cfg(&flat_stmts, env, BTreeMap::new(), &mut blocks, loc);
                        out.push(CriticalSection {
                            function: fn_name.to_string(),
                            locks: active_locks.clone(),
                            inputs,
                            blocks,
                            complete: true,
                            loc: loc.clone(),
                        });
                    }
                    active_locks.pop();
                } else {
                    collect_sections(fn_name, body, active_locks, field_types, out);
                }
            }
            Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_sections(fn_name, then_body, active_locks, field_types, out);
                if let Some(eb) = else_body {
                    collect_sections(fn_name, eb, active_locks, field_types, out);
                }
            }
            Stmt::While { body, .. } => {
                collect_sections(fn_name, body, active_locks, field_types, out);
            }
            _ => {}
        }
    }
}

fn flatten_holes(stmts: &[Stmt]) -> Vec<Stmt> {
    let mut out = Vec::new();
    for st in stmts {
        match st {
            Stmt::Hole(h) => {
                if let Some(body) = &h.modeled_body {
                    out.extend(flatten_holes(&body.stmts));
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
                        stmts: flatten_holes(&then_body.stmts),
                        loc: then_body.loc.clone(),
                    },
                    else_body: else_body.as_ref().map(|eb| Block {
                        stmts: flatten_holes(&eb.stmts),
                        loc: eb.loc.clone(),
                    }),
                    loc: loc.clone(),
                });
            }
            other => out.push(other.clone()),
        }
    }
    out
}

fn build_cfg(
    stmts: &[Stmt],
    mut env: BTreeMap<String, CoreExpr>,
    mut post: BTreeMap<String, CoreExpr>,
    blocks: &mut Vec<CsBlock>,
    fallback_loc: &Location,
) -> u32 {
    let mut bindings = Vec::new();
    for (idx, stmt) in stmts.iter().enumerate() {
        match stmt {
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
                let then_bb = build_cfg(&then_stmts, env.clone(), post.clone(), blocks, loc);
                let else_bb = build_cfg(&else_stmts, env, post, blocks, loc);
                blocks[cur_id as usize].terminator = CsTerminator::Branch {
                    cond: cond_expr,
                    then_bb,
                    else_bb,
                };
                return cur_id;
            }
            _ => {}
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
