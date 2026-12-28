//! Extract `InitState` constructors and path-sensitive `CriticalSection` SSA CFGs
//! (covering `Normal`, `EarlyReturnErr`, `DropExit`, `UnwindExit`, and `Init`) from MIR.

use std::collections::{BTreeMap, BTreeSet};

use concir_core::expr::{BinaryOp, BuiltinFn, CoreExpr, Literal, UnaryOp};
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_dialects::conc::LockMode;
use concir_dialects::cs::{
    CriticalSection, CsBlock, CsExit, CsModule, CsTerminator, ExitKind, InitState, MirFacts,
};

use crate::analyze_facts::{
    extract_inner_struct, is_constructor_fn, resolve_function_aliases, FunctionAliases,
};
use crate::mir_parser::{parse_local_id, MirFn, MirStmt, MirTerm};
use crate::source_meta::SourceMeta;

pub fn extract_cs_from_mir(mir_fns: &[MirFn], meta: &SourceMeta, facts: MirFacts) -> CsModule {
    let mut initializations = Vec::new();
    let mut sections = Vec::new();

    for mir_fn in mir_fns {
        if mir_fn.name.contains("CountingSemaphore") {
            continue;
        }
        if is_constructor_fn(&mir_fn.name) {
            extract_init_states(mir_fn, meta, &mut initializations);
            continue;
        }
        let aliases = resolve_function_aliases(mir_fn, meta);
        extract_sections_in_fn(mir_fn, &aliases, meta, &mut sections);
    }

    CsModule {
        sections,
        initializations,
        facts,
    }
}

fn extract_init_states(mir_fn: &MirFn, meta: &SourceMeta, out: &mut Vec<InitState>) {
    // Map local -> struct literal fields (`_2 = Guarded_a { balance: const 5_i64 }`) + completeness.
    let mut struct_inits: BTreeMap<u32, (String, BTreeMap<String, CoreExpr>, bool, Location)> =
        BTreeMap::new();
    // Map Mutex/RwLock local -> (inner_struct_name, values, complete, loc).
    let mut lock_inits: BTreeMap<u32, (String, BTreeMap<String, CoreExpr>, bool, Location)> =
        BTreeMap::new();
    let mut local_env: BTreeMap<u32, CoreExpr> = BTreeMap::new();
    let mut shared_emitted = false;

    for bb in mir_fn.blocks.values() {
        if bb.is_cleanup {
            continue;
        }
        for stmt in &bb.stmts {
            if let MirStmt::Assign { lhs, rhs, loc } = stmt
                && let Some(dst) = parse_local_id(lhs)
            {
                if let Some(src) = parse_local_id(rhs) {
                    if let Some(v) = struct_inits.get(&src).cloned() {
                        struct_inits.insert(dst, v);
                    }
                    if let Some(v) = lock_inits.get(&src).cloned() {
                        lock_inits.insert(dst, v);
                    }
                }
                if let Some((sname, fields)) = parse_struct_aggregate(rhs) {
                    if sname == "Shared" {
                        shared_emitted = true;
                        for (field_name, field_expr) in fields {
                            if let Some(src_id) = extract_single_local_from_expr(&field_expr)
                                && let Some((_, vals, complete, iloc)) = lock_inits.remove(&src_id)
                            {
                                let mut qualified = BTreeMap::new();
                                for (k, v) in vals {
                                    qualified.insert(format!("{field_name}.{k}"), v);
                                }
                                out.push(InitState {
                                    function: mir_fn.name.clone(),
                                    lock: field_name,
                                    values: qualified,
                                    complete,
                                    loc: iloc,
                                });
                            }
                        }
                    } else {
                        let mut expr_map = BTreeMap::new();
                        for (k, v) in &fields {
                            if let Some(e) = parse_mir_rvalue(v, &local_env) {
                                expr_map.insert(k.clone(), e);
                            }
                        }
                        let complete = if let Some(sfields) = meta.structs.get(&sname) {
                            sfields
                                .iter()
                                .filter(|f| mir_type_to_cir(&f.ty).is_some())
                                .all(|f| expr_map.contains_key(&f.name))
                        } else {
                            fields.len() == expr_map.len()
                        };
                        struct_inits.insert(dst, (sname, expr_map, complete, loc.clone()));
                    }
                } else if let Some(e) = parse_mir_rvalue(rhs, &local_env) {
                    local_env.insert(dst, e);
                }
            }
        }
        if let MirTerm::Call {
            dest: Some(dest_s),
            func,
            args,
            loc,
            ..
        } = &bb.terminator
            && let Some(dst) = parse_local_id(dest_s)
        {
            if (func.contains("Mutex") || func.contains("RwLock"))
                && func.contains("::new")
                && let Some(arg0) = args.first().and_then(|a| parse_local_id(a))
                && let Some((sname, vals, complete, _)) = struct_inits.get(&arg0).cloned()
            {
                lock_inits.insert(dst, (sname, vals, complete, loc.clone()));
            } else if func.contains("Arc")
                && func.contains("::new")
                && let Some(arg0) = args.first().and_then(|a| parse_local_id(a))
            {
                if let Some(v) = struct_inits.get(&arg0).cloned() {
                    struct_inits.insert(dst, v);
                }
                if let Some(v) = lock_inits.get(&arg0).cloned() {
                    lock_inits.insert(dst, v);
                }
            }
        }
    }

    // Fallback for standalone Track A constructors returning `Mutex<T>` / `RwLock<T>` directly.
    if !shared_emitted {
        for (_, (sname, vals, complete, loc)) in lock_inits {
            let lock_name = sname
                .strip_prefix("Guarded_")
                .unwrap_or(&sname)
                .to_ascii_lowercase();
            let mut qualified = BTreeMap::new();
            for (k, v) in vals {
                qualified.insert(format!("{lock_name}.{k}"), v);
            }
            out.push(InitState {
                function: mir_fn.name.clone(),
                lock: lock_name,
                values: qualified,
                complete,
                loc,
            });
        }
    }
}

fn extract_sections_in_fn(
    mir_fn: &MirFn,
    aliases: &FunctionAliases,
    meta: &SourceMeta,
    out: &mut Vec<CriticalSection>,
) {
    // Identify every `unwrap`/`expect` that yields a non-`ch_rx` write-capable guard.
    let mut acq_blocks: Vec<(u32, u32, String, Location)> = Vec::new();
    for (&bid, bb) in &mir_fn.blocks {
        if bb.is_cleanup {
            continue;
        }
        if let MirTerm::Call {
            dest: Some(dest_s),
            target: Some(next_bb),
            loc,
            ..
        } = &bb.terminator
            && let Some(dst) = parse_local_id(dest_s)
            && let Some(g) = aliases.guard_locals.get(&dst)
            && !g.is_chan_rx
            && g.mode != LockMode::RwRead
        {
            acq_blocks.push((bid, *next_bb, g.resource.clone(), loc.clone()));
        }
    }
    acq_blocks.sort_by_key(|(b, _, _, _)| *b);

    let mut skip_entries = BTreeSet::new();
    // If lock B is acquired immediately after lock A with no field writes or branches in between,
    // treat A+B as one maximal nested critical section starting at A.
    for i in 0..acq_blocks.len() {
        let (_, entry_bb, ref res_a, ref loc_a) = acq_blocks[i];
        if skip_entries.contains(&entry_bb) {
            continue;
        }
        let mut locks = vec![res_a.clone()];
        let start_bb = entry_bb;

        // Absorb immediately nested write-lock acquisitions without skipping earlier code.
        let mut cur = start_bb;
        let mut guard_hops = 0;
        while guard_hops < 8 {
            guard_hops += 1;
            let Some(bb) = mir_fn.blocks.get(&cur) else {
                break;
            };
            let has_write = bb.stmts.iter().any(|st| {
                matches!(st, MirStmt::Assign { lhs, .. } if aliases.resolve_guarded_field(lhs, meta).is_some())
            });
            if has_write {
                break;
            }
            if let Some((_, next_entry, next_res, _)) =
                acq_blocks.iter().find(|(b, _, _, _)| *b == cur)
            {
                if !locks.contains(next_res) {
                    locks.push(next_res.clone());
                }
                skip_entries.insert(*next_entry);
                cur = *next_entry;
                continue;
            }
            if let MirTerm::Call {
                func,
                target: Some(t),
                ..
            } = &bb.terminator
            {
                if is_lock_absorption_plumbing(func) {
                    cur = *t;
                    continue;
                }
                break;
            }
            break;
        }

        let mut inputs = BTreeMap::new();
        for res in &locks {
            for g in aliases.guard_locals.values() {
                if g.resource == *res
                    && let Some(sname) = &g.inner_struct
                    && let Some(fields) = meta.structs.get(sname)
                {
                    for f in fields {
                        if let Some(ty) = mir_type_to_cir(&f.ty) {
                            inputs.insert(format!("{res}.{}", f.name), ty);
                        }
                    }
                }
            }
        }
        if inputs.is_empty() {
            continue;
        }

        let mut builder = CsBuilder {
            mir_fn,
            aliases,
            meta,
            locks: locks.clone(),
            inputs: inputs.clone(),
            blocks: Vec::new(),
            complete: true,
            sym_seq: 0,
        };
        let mut local_env: BTreeMap<u32, CoreExpr> = BTreeMap::new();
        for (id, ty) in &mir_fn.params {
            if mir_type_to_cir(ty).is_some() {
                let pname = mir_fn
                    .debug_names
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| format!("_arg_{id}"));
                local_env.insert(*id, CoreExpr::Ident(pname));
            }
        }
        let mut field_post: BTreeMap<String, CoreExpr> = BTreeMap::new();
        let mut overflow_conds: BTreeMap<u32, CoreExpr> = BTreeMap::new();
        let mut err_discrs: BTreeSet<u32> = BTreeSet::new();
        let mut visited = BTreeSet::new();

        builder.walk(
            start_bb,
            &mut local_env,
            &mut field_post,
            &mut overflow_conds,
            &mut err_discrs,
            &mut visited,
            loc_a,
        );

        let fn_name = meta
            .rust_to_logical_fn
            .get(&mir_fn.name)
            .cloned()
            .unwrap_or_else(|| mir_fn.name.clone());

        out.push(CriticalSection {
            function: fn_name,
            locks,
            inputs,
            blocks: builder.blocks,
            complete: builder.complete,
            loc: loc_a.clone(),
        });
    }
}

fn is_lock_absorption_plumbing(func: &str) -> bool {
    if func.contains("mem::drop")
        || func.contains("Condvar::wait")
        || func.contains("FromResidual")
    {
        return false;
    }
    func.contains("Deref>::deref")
        || func.contains("DerefMut>::deref_mut")
        || func.contains("::unwrap")
        || func.contains("::expect")
        || func.contains("Try>::branch")
        || func.contains("PoisonError::into_inner")
        || func.contains("Mutex") && (func.contains("::lock") || func.contains("::try_lock"))
        || func.contains("RwLock")
            && (func.contains("::read")
                || func.contains("::write")
                || func.contains("::try_read")
                || func.contains("::try_write"))
}

struct CsBuilder<'a> {
    mir_fn: &'a MirFn,
    aliases: &'a FunctionAliases,
    meta: &'a SourceMeta,
    locks: Vec<String>,
    inputs: BTreeMap<String, Type>,
    blocks: Vec<CsBlock>,
    complete: bool,
    sym_seq: usize,
}

impl CsBuilder<'_> {
    fn fresh_sym(&mut self, prefix: &str) -> String {
        let id = self.sym_seq;
        self.sym_seq += 1;
        format!("{prefix}_{id}")
    }
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        bid: u32,
        env: &mut BTreeMap<u32, CoreExpr>,
        post: &mut BTreeMap<String, CoreExpr>,
        overflow_conds: &mut BTreeMap<u32, CoreExpr>,
        err_discrs: &mut BTreeSet<u32>,
        visited: &mut BTreeSet<u32>,
        fallback_loc: &Location,
    ) -> u32 {
        let Some(bb) = self.mir_fn.blocks.get(&bid) else {
            return self.emit_exit(ExitKind::Normal, post.clone(), fallback_loc.clone());
        };
        if !visited.insert(bid) {
            return self.emit_exit(ExitKind::Normal, post.clone(), fallback_loc.clone());
        }

        let mut bindings = Vec::new();
        for stmt in &bb.stmts {
            if let MirStmt::Assign { lhs, rhs, .. } = stmt {
                let aliases = self.aliases;
                let meta = self.meta;
                let resolve_field = |raw: &str| -> Option<CoreExpr> {
                    let (res, field) = aliases.resolve_guarded_field(raw, meta)?;
                    let key = format!("{res}.{field}");
                    Some(post.get(&key).cloned().unwrap_or_else(|| pre_expr(&key)))
                };
                // Guarded field write: `((*_r).idx) = rhs`
                if let Some((res, field)) = self.aliases.resolve_guarded_field(lhs, self.meta) {
                    let key = format!("{res}.{field}");
                    if let Some(expr) = parse_mir_rvalue_with_fields(rhs, env, &resolve_field) {
                        bindings.push((key.clone(), expr.clone()));
                        post.insert(key, expr);
                    } else if self.inputs.contains_key(&key) {
                        self.complete = false;
                    }
                    continue;
                }
                let Some(dst) = parse_local_id(lhs) else {
                    continue;
                };
                // Guarded field read: `_4 = copy ((*_5).0: i64)`
                if let Some((res, field)) = self.aliases.resolve_guarded_field(rhs, self.meta) {
                    let key = format!("{res}.{field}");
                    let val = post.get(&key).cloned().unwrap_or_else(|| pre_expr(&key));
                    env.insert(dst, val);
                    continue;
                }
                // `AddWithOverflow`/`SubWithOverflow`/`MulWithOverflow` -> remember value & exact bounds.
                if let Some((op, a, b)) = parse_overflow_op(rhs, env, &resolve_field) {
                    let res_expr = CoreExpr::Binary {
                        op,
                        lhs: Box::new(a),
                        rhs: Box::new(b),
                    };
                    let (lo, hi) = overflow_bounds_for_local(self.mir_fn, dst);
                    let no_ovf = CoreExpr::Binary {
                        op: BinaryOp::And,
                        lhs: Box::new(CoreExpr::Binary {
                            op: BinaryOp::Ge,
                            lhs: Box::new(res_expr.clone()),
                            rhs: Box::new(CoreExpr::Lit(Literal::Int(i128::from(lo)))),
                        }),
                        rhs: Box::new(CoreExpr::Binary {
                            op: BinaryOp::Le,
                            lhs: Box::new(res_expr.clone()),
                            rhs: Box::new(CoreExpr::Lit(Literal::Int(i128::from(hi)))),
                        }),
                    };
                    env.insert(dst, res_expr);
                    overflow_conds.insert(dst, no_ovf);
                    continue;
                }
                // `discriminant(_10)` where `_10` came from `Try::branch`.
                if let Some(inner) = rhs
                    .trim()
                    .strip_prefix("discriminant(")
                    .and_then(|s| s.strip_suffix(')'))
                    && let Some(src) = parse_local_id(inner)
                    && err_discrs.contains(&src)
                {
                    err_discrs.insert(dst);
                    continue;
                }
                if let Some(expr) = parse_mir_rvalue_with_fields(rhs, env, &resolve_field) {
                    env.insert(dst, expr);
                }
            }
        }

        let res_id = match &bb.terminator {
            MirTerm::Goto { target } => {
                let next = self.walk(*target, env, post, overflow_conds, err_discrs, visited, fallback_loc);
                self.push_block(bindings, CsTerminator::Goto { target: next })
            }
            MirTerm::Drop {
                place,
                target,
                loc,
                ..
            } => {
                let drops_held_guard = parse_local_id(place)
                    .and_then(|id| self.aliases.guard_locals.get(&id))
                    .is_some_and(|g| !g.is_chan_rx && self.locks.contains(&g.resource));
                if drops_held_guard || target.is_none() {
                    let kind = if bb.is_cleanup {
                        ExitKind::UnwindExit
                    } else {
                        ExitKind::Normal
                    };
                    self.push_block(
                        bindings,
                        CsTerminator::Exit(CsExit {
                            kind,
                            post: post.clone(),
                            loc: loc.clone(),
                        }),
                    )
                } else {
                    let next = self.walk(
                        target.unwrap(),
                        env,
                        post,
                        overflow_conds,
                        err_discrs,
                        visited,
                        loc,
                    );
                    self.push_block(bindings, CsTerminator::Goto { target: next })
                }
            }
            MirTerm::Return { loc } => self.push_block(
                bindings,
                CsTerminator::Exit(CsExit {
                    kind: ExitKind::Normal,
                    post: post.clone(),
                    loc: loc.clone(),
                }),
            ),
            MirTerm::Assert {
                cond,
                expected,
                target,
                loc,
                ..
            } => {
                // Constant failing assertion always unwinds immediately.
                if (*expected && cond == "const false") || (!*expected && cond == "const true") {
                    self.push_block(
                        bindings,
                        CsTerminator::Exit(CsExit {
                            kind: ExitKind::UnwindExit,
                            post: post.clone(),
                            loc: loc.clone(),
                        }),
                    )
                } else {
                    let ok_cond = {
                        let aliases = self.aliases;
                        let meta = self.meta;
                        let post_ref = &*post;
                        let resolve_field = |raw: &str| -> Option<CoreExpr> {
                            let (res, field) = aliases.resolve_guarded_field(raw, meta)?;
                            let key = format!("{res}.{field}");
                            Some(post_ref.get(&key).cloned().unwrap_or_else(|| pre_expr(&key)))
                        };
                        parse_assert_cond(cond, *expected, env, overflow_conds, &resolve_field)
                    };
                    let cur_id = self.push_block(bindings, CsTerminator::Goto { target: 0 });
                    let then_bb = self.walk(
                        *target,
                        &mut env.clone(),
                        &mut post.clone(),
                        &mut overflow_conds.clone(),
                        &mut err_discrs.clone(),
                        &mut visited.clone(),
                        loc,
                    );
                    let unwind_bb = self.emit_exit(ExitKind::UnwindExit, post.clone(), loc.clone());
                    let branch_cond =
                        ok_cond.unwrap_or_else(|| CoreExpr::Ident(self.fresh_sym("__assert_ok")));
                    self.blocks[cur_id as usize].terminator = CsTerminator::Branch {
                        cond: branch_cond,
                        then_bb,
                        else_bb: unwind_bb,
                    };
                    cur_id
                }
            }
            MirTerm::SwitchInt {
                discr,
                targets,
                otherwise,
                loc,
            } => {
                // Handle `Try::branch` (`ControlFlow`): 0 = Continue (Ok), 1 = Break (Err).
                if let Some(did) = parse_local_id(discr)
                    && err_discrs.contains(&did)
                {
                    let ok_target = targets.iter().find(|(v, _)| *v == 0).map(|(_, b)| *b);
                    let cur_id = self.push_block(bindings, CsTerminator::Goto { target: 0 });
                    let err_bb =
                        self.emit_exit(ExitKind::EarlyReturnErr, post.clone(), loc.clone());
                    if let Some(ok_b) = ok_target {
                        let ok_bb = self.walk(
                            ok_b,
                            &mut env.clone(),
                            &mut post.clone(),
                            &mut overflow_conds.clone(),
                            &mut err_discrs.clone(),
                            &mut visited.clone(),
                            loc,
                        );
                        let sym_cond = CoreExpr::Ident(self.fresh_sym("__try_ok"));
                        self.blocks[cur_id as usize].terminator = CsTerminator::Branch {
                            cond: sym_cond,
                            then_bb: ok_bb,
                            else_bb: err_bb,
                        };
                    } else {
                        self.blocks[cur_id as usize].terminator =
                            CsTerminator::Goto { target: err_bb };
                    }
                    cur_id
                } else {
                    let is_bool = parse_local_id(discr)
                        .and_then(|id| self.mir_fn.locals.get(&id))
                        .is_some_and(|ty| ty.trim() == "bool");
                    let cond_expr = {
                        let aliases = self.aliases;
                        let meta = self.meta;
                        let post_ref = &*post;
                        let resolve_field = |raw: &str| -> Option<CoreExpr> {
                            let (res, field) = aliases.resolve_guarded_field(raw, meta)?;
                            let key = format!("{res}.{field}");
                            Some(post_ref.get(&key).cloned().unwrap_or_else(|| pre_expr(&key)))
                        };
                        parse_mir_rvalue_with_fields(discr, env, &resolve_field)
                    };
                    let cur_id = self.push_block(bindings, CsTerminator::Goto { target: 0 });
                    let live_arms: Vec<(u128, u32)> = targets
                        .iter()
                        .copied()
                        .filter(|(_, tb)| {
                            !matches!(
                                self.mir_fn.blocks.get(tb).map(|b| &b.terminator),
                                Some(MirTerm::Unreachable)
                            )
                        })
                        .collect();
                    let ow_live = !matches!(
                        self.mir_fn.blocks.get(otherwise).map(|b| &b.terminator),
                        Some(MirTerm::Unreachable)
                    );

                    let first_next = if is_bool
                        && let Some(ref c) = cond_expr
                        && live_arms.len() == 1
                        && live_arms[0].0 == 0
                        && ow_live
                    {
                        let then_bb = self.walk(
                            *otherwise,
                            &mut env.clone(),
                            &mut post.clone(),
                            &mut overflow_conds.clone(),
                            &mut err_discrs.clone(),
                            &mut visited.clone(),
                            loc,
                        );
                        let else_bb = self.walk(
                            live_arms[0].1,
                            &mut env.clone(),
                            &mut post.clone(),
                            &mut overflow_conds.clone(),
                            &mut err_discrs.clone(),
                            &mut visited.clone(),
                            loc,
                        );
                        self.blocks[cur_id as usize].terminator = CsTerminator::Branch {
                            cond: c.clone(),
                            then_bb,
                            else_bb,
                        };
                        return {
                            visited.remove(&bid);
                            cur_id
                        };
                    } else {
                        let mut acc = if ow_live || live_arms.is_empty() {
                            self.walk(
                                *otherwise,
                                &mut env.clone(),
                                &mut post.clone(),
                                &mut overflow_conds.clone(),
                                &mut err_discrs.clone(),
                                &mut visited.clone(),
                                loc,
                            )
                        } else {
                            let (_, last_b) = live_arms[live_arms.len() - 1];
                            self.walk(
                                last_b,
                                &mut env.clone(),
                                &mut post.clone(),
                                &mut overflow_conds.clone(),
                                &mut err_discrs.clone(),
                                &mut visited.clone(),
                                loc,
                            )
                        };
                        let stop = if ow_live || live_arms.is_empty() {
                            live_arms.len()
                        } else {
                            live_arms.len() - 1
                        };
                        for &(val, tb) in live_arms[..stop].iter().rev() {
                            let arm_bb = self.walk(
                                tb,
                                &mut env.clone(),
                                &mut post.clone(),
                                &mut overflow_conds.clone(),
                                &mut err_discrs.clone(),
                                &mut visited.clone(),
                                loc,
                            );
                            let br_cond = match (&cond_expr, is_bool) {
                                (Some(c), true) if val == 0 => CoreExpr::Unary {
                                    op: UnaryOp::Not,
                                    operand: Box::new(c.clone()),
                                },
                                (Some(c), true) => c.clone(),
                                (Some(c), false) => match i128::try_from(val) {
                                    Ok(iv) => CoreExpr::Binary {
                                        op: BinaryOp::Eq,
                                        lhs: Box::new(c.clone()),
                                        rhs: Box::new(CoreExpr::Lit(Literal::Int(iv))),
                                    },
                                    Err(_) => CoreExpr::Ident(self.fresh_sym("__branch_ok")),
                                },
                                (None, _) => CoreExpr::Ident(self.fresh_sym("__branch_ok")),
                            };
                            acc = self.push_block(
                                Vec::new(),
                                CsTerminator::Branch {
                                    cond: br_cond,
                                    then_bb: arm_bb,
                                    else_bb: acc,
                                },
                            );
                        }
                        acc
                    };
                    self.blocks[cur_id as usize].terminator =
                        CsTerminator::Goto { target: first_next };
                    cur_id
                }
            }
            MirTerm::Call {
                dest,
                func,
                args,
                target,
                loc,
                ..
            } => {
                // Explicit `std::mem::drop(guard)` -> `DropExit`.
                if func.contains("mem::drop")
                    && let Some(a0) = args.first().and_then(|a| parse_local_id(a))
                    && let Some(g) = self.aliases.guard_locals.get(&a0)
                    && self.locks.contains(&g.resource)
                {
                    return self.push_block(
                        bindings,
                        CsTerminator::Exit(CsExit {
                            kind: ExitKind::DropExit,
                            post: post.clone(),
                            loc: loc.clone(),
                        }),
                    );
                }
                if func.contains("FromResidual") {
                    return self.push_block(
                        bindings,
                        CsTerminator::Exit(CsExit {
                            kind: ExitKind::EarlyReturnErr,
                            post: post.clone(),
                            loc: loc.clone(),
                        }),
                    );
                }
                if func.contains("Try>::branch")
                    && let Some(d) = dest.as_deref().and_then(parse_local_id)
                {
                    err_discrs.insert(d);
                }
                if func.contains("Condvar::wait") {
                    return self.push_block(
                        bindings,
                        CsTerminator::Exit(CsExit {
                            kind: ExitKind::Normal,
                            post: post.clone(),
                            loc: loc.clone(),
                        }),
                    );
                }
                if let Some(d) = dest.as_deref().and_then(parse_local_id)
                    && let Some(checked_expr) = {
                        let aliases = self.aliases;
                        let meta = self.meta;
                        let post_ref = &*post;
                        let resolve_field = |raw: &str| -> Option<CoreExpr> {
                            let (res, field) = aliases.resolve_guarded_field(raw, meta)?;
                            let key = format!("{res}.{field}");
                            Some(post_ref.get(&key).cloned().unwrap_or_else(|| pre_expr(&key)))
                        };
                        parse_checked_call(func, args, env, &resolve_field)
                    }
                {
                    env.insert(d, checked_expr);
                }
                if let Some(t) = target {
                    let next = self.walk(*t, env, post, overflow_conds, err_discrs, visited, loc);
                    self.push_block(bindings, CsTerminator::Goto { target: next })
                } else {
                    self.push_block(
                        bindings,
                        CsTerminator::Exit(CsExit {
                            kind: ExitKind::UnwindExit,
                            post: post.clone(),
                            loc: loc.clone(),
                        }),
                    )
                }
            }
            MirTerm::Resume | MirTerm::Unreachable => self.push_block(
                bindings,
                CsTerminator::Exit(CsExit {
                    kind: ExitKind::UnwindExit,
                    post: post.clone(),
                    loc: fallback_loc.clone(),
                }),
            ),
        };

        visited.remove(&bid);
        res_id
    }

    fn push_block(&mut self, bindings: Vec<(String, CoreExpr)>, terminator: CsTerminator) -> u32 {
        let id = self.blocks.len() as u32;
        self.blocks.push(CsBlock {
            bindings,
            terminator,
        });
        id
    }

    fn emit_exit(&mut self, kind: ExitKind, post: BTreeMap<String, CoreExpr>, loc: Location) -> u32 {
        self.push_block(Vec::new(), CsTerminator::Exit(CsExit { kind, post, loc }))
    }
}


mod rvalue;
pub use rvalue::*;
