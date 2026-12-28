use super::*;

impl PnBuilder<'_> {
    pub(super) fn lower_task_fn(
        &mut self,
        mir_fn: &MirFn,
        logical: &str,
        start_pid: usize,
        end_pid: usize,
        scope_map: &BTreeMap<String, Vec<(String, usize)>>,
    ) {
        let aliases = resolve_function_aliases(mir_fn, self.meta);
        let mut_borrowed_locals = collect_mut_borrowed_locals(mir_fn);
        let mut bb_entry: BTreeMap<u32, usize> = BTreeMap::new();
        for (&bid, bb) in &mir_fn.blocks {
            if bb.is_cleanup {
                continue;
            }
            let pid = if bid == 0 {
                start_pid
            } else {
                self.new_ctrl(logical, &format!("bb{bid}"), named_loc(mir_fn.name.clone()))
            };
            bb_entry.insert(bid, pid);
        }

        // Precompute symbolic expressions for modeled locals, `compare_exchange`, and `Condvar::wait` results.
        let mut cas_result_locals = BTreeSet::new();
        let mut wait_result_locals = BTreeSet::new();
        let mut local_cond: BTreeMap<u32, CoreExpr> = BTreeMap::new();
        for bb in mir_fn.blocks.values() {
            if bb.is_cleanup {
                continue;
            }
            if let MirTerm::Call {
                dest: Some(d),
                func,
                ..
            } = &bb.terminator
                && let Some(id) = parse_local_id(d)
            {
                if func.contains("compare_exchange") {
                    cas_result_locals.insert(id);
                } else if func.contains("Condvar::wait") {
                    wait_result_locals.insert(id);
                }
            }
        }
        for bb in mir_fn.blocks.values() {
            if bb.is_cleanup {
                continue;
            }
            for st in &bb.stmts {
                if let MirStmt::Assign { lhs, rhs, .. } = st
                    && let Some(dst) = parse_local_id(lhs)
                    && let Some(inner) = rhs
                        .trim()
                        .strip_prefix("discriminant(")
                        .and_then(|x| x.strip_suffix(')'))
                    && let Some(src) = parse_local_id(inner)
                    && cas_result_locals.contains(&src)
                {
                    cas_result_locals.insert(dst);
                }
            }
        }
        let _ = &mut local_cond;
        // Flow-sensitive worklist fixpoint for symbolic `local_cond` expressions.
        let mut preds: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&bid, bb) in &mir_fn.blocks {
            if bb.is_cleanup {
                continue;
            }
            for succ in crate::analyze_facts::normal_succs(&bb.terminator) {
                if mir_fn.blocks.get(&succ).is_some_and(|b| !b.is_cleanup) {
                    preds.entry(succ).or_default().push(bid);
                }
            }
        }
        let mut cond_in: BTreeMap<u32, BTreeMap<u32, CoreExpr>> = BTreeMap::new();
        let mut cond_out: BTreeMap<u32, BTreeMap<u32, CoreExpr>> = BTreeMap::new();
        let mut q: std::collections::VecDeque<u32> = mir_fn
            .blocks
            .iter()
            .filter(|(_, b)| !b.is_cleanup)
            .map(|(&id, _)| id)
            .collect();
        while let Some(bid) = q.pop_front() {
            let new_in = if bid == 0 {
                BTreeMap::new()
            } else if let Some(ps) = preds.get(&bid) {
                let initialized: Vec<&BTreeMap<u32, CoreExpr>> =
                    ps.iter().filter_map(|p| cond_out.get(p)).collect();
                if initialized.is_empty() {
                    BTreeMap::new()
                } else {
                    let mut acc = initialized[0].clone();
                    for m in &initialized[1..] {
                        acc.retain(|k, v| m.get(k) == Some(v));
                    }
                    acc
                }
            } else {
                BTreeMap::new()
            };
            let mut cur_cond = new_in.clone();
            if let Some(bb) = mir_fn.blocks.get(&bid) {
                let mut dummy_inv = BTreeSet::new();
                for st in &bb.stmts {
                    step_local_cond_stmt(
                        st,
                        &aliases,
                        self.meta,
                        &self.modeled_vars,
                        &mut_borrowed_locals,
                        &mut cur_cond,
                        &mut dummy_inv,
                    );
                }
                if let MirTerm::Call { dest: Some(d), .. } = &bb.terminator
                    && let Some(did) = parse_local_id(d)
                {
                    cur_cond.remove(&did);
                }
            }
            let changed =
                cond_in.get(&bid) != Some(&new_in) || cond_out.get(&bid) != Some(&cur_cond);
            cond_in.insert(bid, new_in);
            cond_out.insert(bid, cur_cond);
            if changed && let Some(bb) = mir_fn.blocks.get(&bid) {
                for succ in crate::analyze_facts::normal_succs(&bb.terminator) {
                    if mir_fn.blocks.get(&succ).is_some_and(|b| !b.is_cleanup)
                        && !q.contains(&succ)
                    {
                        q.push_back(succ);
                    }
                }
            }
        }

        // Handle entry functions wrapping `std::thread::scope` (with `scope_wait` place matching PASS-9).
        if let Some(tasks) = scope_map.get(&mir_fn.name) {
            let scope_wait = self.new_ctrl(logical, "scope_wait", named_loc(mir_fn.name.clone()));
            let fork = self.new_tr(
                logical,
                "scope_fork",
                ActionLabel::Tau,
                None,
                Vec::new(),
                named_loc(mir_fn.name.clone()),
            );
            let join = self.new_tr(
                logical,
                "scope_join",
                ActionLabel::Tau,
                None,
                Vec::new(),
                named_loc(mir_fn.name.clone()),
            );
            self.net.add_arc(start_pid, fork, ArcDir::In, 1);
            self.net.add_arc(scope_wait, fork, ArcDir::Out, 1);
            self.net.add_arc(scope_wait, join, ArcDir::In, 1);
            let mut summed: BTreeMap<&str, usize> = BTreeMap::new();
            for (tname, bound) in tasks {
                if self.task_ends.contains_key(tname) {
                    *summed.entry(tname.as_str()).or_insert(0) += *bound;
                }
            }
            for (tname, total_w) in summed {
                let &(s_pid, e_pid) = &self.task_ends[tname];
                self.net.add_arc(s_pid, fork, ArcDir::Out, total_w);
                self.net.add_arc(e_pid, join, ArcDir::In, total_w);
            }
            let after_join = self.new_ctrl(logical, "after_scope", named_loc(mir_fn.name.clone()));
            self.net.add_arc(after_join, join, ArcDir::Out, 1);
            let finish = self.new_tr(
                logical,
                "finish",
                ActionLabel::FnComplete(logical.to_string()),
                None,
                Vec::new(),
                named_loc(mir_fn.name.clone()),
            );
            self.net.add_arc(after_join, finish, ArcDir::In, 1);
            self.net.add_arc(end_pid, finish, ArcDir::Out, 1);
            return;
        }

        // Translate every non-cleanup basic block using statement-level flow-sensitive `cur_cond`.
        for (&bid, bb) in &mir_fn.blocks {
            if bb.is_cleanup {
                continue;
            }
            let mut cur = bb_entry[&bid];
            let mut cur_cond = cond_in.get(&bid).cloned().unwrap_or_default();
            let mut invalidated: BTreeSet<u32> = BTreeSet::new();

            // Emit modeled guarded field writes inside the block.
            for st in &bb.stmts {
                if let MirStmt::Assign { lhs, rhs, loc } = st
                    && let Some((res, field)) = aliases.resolve_guarded_field(lhs, self.meta)
                {
                    let key = format!("{res}.{field}");
                    if self.modeled_vars.contains(&key) {
                        let invalid_hit = crate::analyze_facts::extract_all_locals(rhs)
                            .into_iter()
                            .find(|l| invalidated.contains(l));
                        let resolve_field = |raw: &str| -> Option<CoreExpr> {
                            let (r, f) = aliases.resolve_guarded_field(raw, self.meta)?;
                            let k = format!("{r}.{f}");
                            self.modeled_vars.contains(&k).then_some(CoreExpr::Ident(k))
                        };
                        if let Some(lid) = invalid_hit {
                            self.net.envelope.degradations.push(
                                "concir-mir",
                                concir_core::verdict::ApproximationKind::OverApprox,
                                format!("dropped write RHS for '{key}' after in-block mutation invalidated local _{lid}"),
                                loc.clone(),
                            );
                        } else if let Some(expr) =
                            parse_mir_rvalue_with_fields(rhs, &cur_cond, &resolve_field)
                            && self.expr_is_modeled(&expr)
                        {
                            let nxt = self.new_ctrl(logical, "after_wr", loc.clone());
                            let tid = self.new_tr(
                                logical,
                                "assign",
                                ActionLabel::Tau,
                                None,
                                vec![PnUpdate { target: key, expr }],
                                loc.clone(),
                            );
                            self.net.add_arc(cur, tid, ArcDir::In, 1);
                            self.net.add_arc(nxt, tid, ArcDir::Out, 1);
                            cur = nxt;
                        }
                    }
                }
                step_local_cond_stmt(
                    st,
                    &aliases,
                    self.meta,
                    &self.modeled_vars,
                    &mut_borrowed_locals,
                    &mut cur_cond,
                    &mut invalidated,
                );
            }

            match &bb.terminator {
                MirTerm::Goto { target } => {
                    let target =
                        resolve_const_switch_target(mir_fn, *target, &cur_cond, &mut_borrowed_locals);
                    if let Some(&dst) = bb_entry.get(&target) {
                        self.connect_tau(logical, cur, dst, Location::Unknown);
                    }
                }
                MirTerm::Return { loc } => {
                    let tid = self.new_tr(
                        logical,
                        "finish",
                        ActionLabel::FnComplete(logical.to_string()),
                        None,
                        Vec::new(),
                        loc.clone(),
                    );
                    self.net.add_arc(cur, tid, ArcDir::In, 1);
                    self.net.add_arc(end_pid, tid, ArcDir::Out, 1);
                }
                MirTerm::Drop {
                    place,
                    target: Some(target),
                    loc,
                    ..
                } => {
                    let target =
                        resolve_const_switch_target(mir_fn, *target, &cur_cond, &mut_borrowed_locals);
                    let Some(&dst) = bb_entry.get(&target) else {
                        continue;
                    };
                    if let Some(id) = parse_local_id(place)
                        && let Some(g) = aliases.guard_locals.get(&id)
                        && !g.is_chan_rx
                        && let Some(&(lpid, excl_w)) = self.lock_places.get(&g.resource)
                    {
                        let w = if g.mode == LockMode::RwRead { 1 } else { excl_w };
                        let tid = self.new_tr(
                            logical,
                            "unlock",
                            ActionLabel::Sync {
                                op: "unlock".into(),
                                resource: g.resource.clone(),
                            },
                            None,
                            Vec::new(),
                            loc.clone(),
                        );
                        self.net.add_arc(cur, tid, ArcDir::In, 1);
                        self.net.add_arc(lpid, tid, ArcDir::Out, w);
                        self.net.add_arc(dst, tid, ArcDir::Out, 1);
                    } else {
                        self.connect_tau(logical, cur, dst, loc.clone());
                    }
                }
                MirTerm::SwitchInt {
                    discr,
                    targets,
                    otherwise,
                    loc,
                } => {
                    // Collapse `compare_exchange` match arms silently to avoid spurious OverApprox.
                    let is_cas_match = parse_local_id(discr)
                        .is_some_and(|id| cas_result_locals.contains(&id));
                    if is_cas_match {
                        for &(_, tb) in targets {
                            let tb = resolve_const_switch_target(
                                mir_fn,
                                tb,
                                &cur_cond,
                                &mut_borrowed_locals,
                            );
                            if !matches!(
                                mir_fn.blocks.get(&tb).map(|b| &b.terminator),
                                Some(MirTerm::Unreachable)
                            ) && let Some(&dst) = bb_entry.get(&tb)
                            {
                                self.connect_tau(logical, cur, dst, loc.clone());
                            }
                        }
                        let ow = resolve_const_switch_target(
                            mir_fn,
                            *otherwise,
                            &cur_cond,
                            &mut_borrowed_locals,
                        );
                        if !matches!(
                            mir_fn.blocks.get(&ow).map(|b| &b.terminator),
                            Some(MirTerm::Unreachable)
                        ) && let Some(&dst) = bb_entry.get(&ow)
                        {
                            self.connect_tau(logical, cur, dst, loc.clone());
                        }
                        continue;
                    }
                    let discr_id = parse_local_id(discr);
                    let is_bool = discr_id
                        .and_then(|id| mir_fn.locals.get(&id))
                        .is_some_and(|ty| ty.trim() == "bool");
                    let cond_expr = if let Some(id) = discr_id
                        && invalidated.contains(&id)
                    {
                        self.net.envelope.degradations.push(
                            "concir-mir",
                            concir_core::verdict::ApproximationKind::OverApprox,
                            format!("relaxed branch guard on invalidated local _{id}"),
                            loc.clone(),
                        );
                        None
                    } else {
                        discr_id.and_then(|id| cur_cond.get(&id)).cloned()
                    };
                    let modeled = cond_expr
                        .as_ref()
                        .is_some_and(|e| self.expr_is_modeled(e));
                    for &(val, tb) in targets {
                        let tb =
                            resolve_const_switch_target(mir_fn, tb, &cur_cond, &mut_borrowed_locals);
                        if matches!(
                            mir_fn.blocks.get(&tb).map(|b| &b.terminator),
                            Some(MirTerm::Unreachable)
                        ) {
                            continue;
                        }
                        if let Some(&dst) = bb_entry.get(&tb) {
                            let guard = if modeled {
                                cond_expr.as_ref().and_then(|c| {
                                    if is_bool {
                                        Some(if val == 0 {
                                            CoreExpr::Unary {
                                                op: UnaryOp::Not,
                                                operand: Box::new(c.clone()),
                                            }
                                        } else {
                                            c.clone()
                                        })
                                    } else {
                                        i128::try_from(val).ok().map(|iv| CoreExpr::Binary {
                                            op: BinaryOp::Eq,
                                            lhs: Box::new(c.clone()),
                                            rhs: Box::new(CoreExpr::Lit(Literal::Int(iv))),
                                        })
                                    }
                                })
                            } else {
                                None
                            };
                            let tid = self.new_tr(
                                logical,
                                "br",
                                ActionLabel::Tau,
                                guard,
                                Vec::new(),
                                loc.clone(),
                            );
                            self.net.add_arc(cur, tid, ArcDir::In, 1);
                            self.net.add_arc(dst, tid, ArcDir::Out, 1);
                        }
                    }
                    let ow = resolve_const_switch_target(
                        mir_fn,
                        *otherwise,
                        &cur_cond,
                        &mut_borrowed_locals,
                    );
                    if !matches!(
                        mir_fn.blocks.get(&ow).map(|b| &b.terminator),
                        Some(MirTerm::Unreachable)
                    ) && let Some(&dst) = bb_entry.get(&ow) {
                        let guard = if modeled {
                            cond_expr.as_ref().and_then(|c| {
                                let mut negs = Vec::new();
                                for &(val, _) in targets {
                                    if is_bool {
                                        negs.push(if val == 0 {
                                            c.clone()
                                        } else {
                                            CoreExpr::Unary {
                                                op: UnaryOp::Not,
                                                operand: Box::new(c.clone()),
                                            }
                                        });
                                    } else if let Ok(iv) = i128::try_from(val) {
                                        negs.push(CoreExpr::Binary {
                                            op: BinaryOp::Ne,
                                            lhs: Box::new(c.clone()),
                                            rhs: Box::new(CoreExpr::Lit(Literal::Int(iv))),
                                        });
                                    } else {
                                        return None;
                                    }
                                }
                                let mut it = negs.into_iter();
                                let first = it.next()?;
                                Some(it.fold(first, |acc, next| CoreExpr::Binary {
                                    op: BinaryOp::And,
                                    lhs: Box::new(acc),
                                    rhs: Box::new(next),
                                }))
                            })
                        } else {
                            None
                        };
                        let tid = self.new_tr(
                            logical,
                            "br_ow",
                            ActionLabel::Tau,
                            guard,
                            Vec::new(),
                            loc.clone(),
                        );
                        self.net.add_arc(cur, tid, ArcDir::In, 1);
                        self.net.add_arc(dst, tid, ArcDir::Out, 1);
                    }
                }
                MirTerm::Assert {
                    target, loc, ..
                } => {
                    let target =
                        resolve_const_switch_target(mir_fn, *target, &cur_cond, &mut_borrowed_locals);
                    if let Some(&dst) = bb_entry.get(&target) {
                        self.connect_tau(logical, cur, dst, loc.clone());
                    }
                }
                MirTerm::Call {
                    dest,
                    func,
                    args,
                    target: Some(target),
                    loc,
                    ..
                } => {
                    if let Some(did) = dest.as_deref().and_then(parse_local_id) {
                        cur_cond.remove(&did);
                    }
                    let target =
                        resolve_const_switch_target(mir_fn, *target, &cur_cond, &mut_borrowed_locals);
                    let Some(&dst) = bb_entry.get(&target) else {
                        continue;
                    };
                    self.lower_call(mir_fn, logical, &aliases, &wait_result_locals, cur, dst, dest.as_deref(), func, args, loc);
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_call(
        &mut self,
        mir_fn: &MirFn,
        logical: &str,
        aliases: &FunctionAliases,
        wait_result_locals: &BTreeSet<u32>,
        cur: usize,
        dst: usize,
        dest: Option<&str>,
        func: &str,
        args: &[String],
        loc: &Location,
    ) {
        // Do NOT emit a second `lock` for `Result::unwrap(cv.wait_while(...))`:
        // `cond_reacquire` already re-acquired the mutex.
        let is_wait_unwrap = (func.contains("::unwrap") || func.contains("::expect"))
            && args
                .first()
                .and_then(|a| parse_local_id(a))
                .is_some_and(|id| wait_result_locals.contains(&id));
        if is_wait_unwrap {
            self.connect_tau(logical, cur, dst, loc.clone());
            return;
        }

        // Guard acquisition (`unwrap`/`expect` yielding a non-`ch_rx` guard).
        if let Some(d_id) = dest.and_then(parse_local_id)
            && let Some(g) = aliases.guard_locals.get(&d_id)
            && !g.is_chan_rx
            && !func.contains("Condvar::wait")
            && let Some(&(lpid, excl_w)) = self.lock_places.get(&g.resource)
        {
            let (op, w) = match g.mode {
                LockMode::Mutex => ("lock", excl_w),
                LockMode::RwRead => ("read_lock", 1),
                LockMode::RwWrite => ("write_lock", excl_w),
            };
            let tid = self.new_tr(
                logical,
                op,
                ActionLabel::Sync {
                    op: op.into(),
                    resource: g.resource.clone(),
                },
                None,
                Vec::new(),
                loc.clone(),
            );
            self.net.add_arc(cur, tid, ArcDir::In, 1);
            self.net.add_arc(lpid, tid, ArcDir::In, w);
            self.net.add_arc(dst, tid, ArcDir::Out, 1);
            return;
        }

        // Explicit `mem::drop(guard)`.
        if func.contains("mem::drop")
            && let Some(a0) = args.first().and_then(|a| parse_local_id(a))
            && let Some(g) = aliases.guard_locals.get(&a0)
            && !g.is_chan_rx
            && let Some(&(lpid, excl_w)) = self.lock_places.get(&g.resource)
        {
            let w = if g.mode == LockMode::RwRead { 1 } else { excl_w };
            let tid = self.new_tr(
                logical,
                "unlock",
                ActionLabel::Sync {
                    op: "unlock".into(),
                    resource: g.resource.clone(),
                },
                None,
                Vec::new(),
                loc.clone(),
            );
            self.net.add_arc(cur, tid, ArcDir::In, 1);
            self.net.add_arc(lpid, tid, ArcDir::Out, w);
            self.net.add_arc(dst, tid, ArcDir::Out, 1);
            return;
        }

        // `Condvar::wait_while(cv, guard, closure)` and plain `Condvar::wait`/`wait_timeout*`
        if (func.contains("Condvar::wait_while")
            || func.contains("Condvar::wait_timeout")
            || func.contains("Condvar::wait"))
            && let Some(cv_id) = args.first().and_then(|a| parse_local_id(a))
            && let Some(cv_name) = aliases.cv_locals.get(&cv_id)
            && let Some(g_id) = args.get(1).and_then(|a| parse_local_id(a))
            && let Some(g) = aliases.guard_locals.get(&g_id)
            && let Some(&(lpid, excl_w)) = self.lock_places.get(&g.resource)
        {
            let is_while = func.contains("wait_while");
            let wait_id = self.next_id();
            let wait_pid = self.net.add_place(
                format!("{logical}::wait_{cv_name}_{wait_id}"),
                PlaceRole::Wait,
                Some(logical.to_string()),
                0,
                None,
                loc.clone(),
            );
            let reacq_id = self.next_id();
            let reacq_pid = self.net.add_place(
                format!("{logical}::reacq_{cv_name}_{reacq_id}"),
                PlaceRole::Reacquire,
                Some(logical.to_string()),
                0,
                None,
                loc.clone(),
            );
            self.condvar_waits
                .entry(cv_name.clone())
                .or_default()
                .push((wait_pid, reacq_pid));

            if is_while {
                let pred = self.extract_wait_predicate(
                    mir_fn,
                    args.get(2),
                    &g.resource,
                    g.inner_struct.as_deref(),
                );
                let enter = self.new_tr(
                    logical,
                    "cond_wait",
                    ActionLabel::Sync {
                        op: "wait".into(),
                        resource: cv_name.clone(),
                    },
                    pred.clone(),
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, enter, ArcDir::In, 1);
                self.net.add_arc(lpid, enter, ArcDir::Out, excl_w);
                self.net.add_arc(wait_pid, enter, ArcDir::Out, 1);

                let reacq = self.new_tr(logical, "cond_reacquire", ActionLabel::Tau, None, Vec::new(), loc.clone());
                self.net.add_arc(reacq_pid, reacq, ArcDir::In, 1);
                self.net.add_arc(lpid, reacq, ArcDir::In, excl_w);
                self.net.add_arc(cur, reacq, ArcDir::Out, 1);

                let exit = self.new_tr(
                    logical,
                    "cond_exit",
                    ActionLabel::Tau,
                    pred.map(|p| CoreExpr::Unary {
                        op: UnaryOp::Not,
                        operand: Box::new(p),
                    }),
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, exit, ArcDir::In, 1);
                self.net.add_arc(dst, exit, ArcDir::Out, 1);
            } else {
                let enter = self.new_tr(
                    logical,
                    "cond_wait",
                    ActionLabel::Sync {
                        op: "wait".into(),
                        resource: cv_name.clone(),
                    },
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, enter, ArcDir::In, 1);
                self.net.add_arc(lpid, enter, ArcDir::Out, excl_w);
                self.net.add_arc(wait_pid, enter, ArcDir::Out, 1);

                let reacq = self.new_tr(logical, "cond_reacquire", ActionLabel::Tau, None, Vec::new(), loc.clone());
                self.net.add_arc(reacq_pid, reacq, ArcDir::In, 1);
                self.net.add_arc(lpid, reacq, ArcDir::In, excl_w);
                self.net.add_arc(dst, reacq, ArcDir::Out, 1);
            }
            return;
        }

        // `Condvar::notify_all` / `notify_one`
        if (func.contains("Condvar::notify_all") || func.contains("Condvar::notify_one"))
            && let Some(cv_id) = args.first().and_then(|a| parse_local_id(a))
            && let Some(cv_name) = aliases.cv_locals.get(&cv_id)
        {
            let all = func.contains("notify_all");
            let op = if all { "notify_all" } else { "notify" };
            let tid = self.new_tr(
                logical,
                op,
                ActionLabel::Sync {
                    op: op.into(),
                    resource: cv_name.clone(),
                },
                None,
                Vec::new(),
                loc.clone(),
            );
            self.pending_notifies.push(PendingNotify {
                tid,
                condvar: cv_name.clone(),
                all,
                from_pid: cur,
                to_pid: dst,
                loc: loc.clone(),
            });
            return;
        }

        // `CountingSemaphore::acquire` / `release`
        if (func.contains("CountingSemaphore") && (func.contains("::acquire") || func.contains("::release")))
            && let Some(sid) = args.first().and_then(|a| parse_local_id(a))
            && let Some(sname) = aliases.sem_locals.get(&sid)
            && let Some(&spid) = self.sem_places.get(sname)
        {
            let acquire = func.contains("::acquire");
            let count = args.get(1).and_then(|a| parse_const_usize(a)).unwrap_or(1);
            let op = if acquire { "acquire" } else { "release" };
            let tid = self.new_tr(
                logical,
                op,
                ActionLabel::Sync {
                    op: op.into(),
                    resource: sname.clone(),
                },
                None,
                Vec::new(),
                loc.clone(),
            );
            self.net.add_arc(cur, tid, ArcDir::In, 1);
            self.net.add_arc(
                spid,
                tid,
                if acquire { ArcDir::In } else { ArcDir::Out },
                count,
            );
            self.net.add_arc(dst, tid, ArcDir::Out, 1);
            return;
        }

        // `SyncSender::send` / `Sender::send`
        if (func.contains("SyncSender") || func.contains("Sender"))
            && func.contains("::send")
            && let Some(tid_l) = args.first().and_then(|a| parse_local_id(a))
            && let Some(ch) = aliases.tx_locals.get(&tid_l)
            && let Some(&cpid) = self.chan_places.get(ch)
        {
            let tid = self.new_tr(
                logical,
                "send",
                ActionLabel::Sync {
                    op: "send".into(),
                    resource: ch.clone(),
                },
                None,
                Vec::new(),
                loc.clone(),
            );
            self.net.add_arc(cur, tid, ArcDir::In, 1);
            self.net.add_arc(cpid, tid, ArcDir::Out, 1);
            self.net.add_arc(dst, tid, ArcDir::Out, 1);
            return;
        }

        // `Receiver::recv` (derefed from `<ch>_rx` guard)
        if func.contains("Receiver")
            && func.contains("::recv")
            && let Some(rid) = args.first().and_then(|a| parse_local_id(a))
            && let Some(g) = aliases.deref_locals.get(&rid)
            && g.is_chan_rx
            && let Some(&cpid) = self.chan_places.get(&g.resource)
        {
            let tid = self.new_tr(
                logical,
                "recv",
                ActionLabel::Sync {
                    op: "recv".into(),
                    resource: g.resource.clone(),
                },
                None,
                Vec::new(),
                loc.clone(),
            );
            self.net.add_arc(cur, tid, ArcDir::In, 1);
            self.net.add_arc(cpid, tid, ArcDir::In, 1);
            self.net.add_arc(dst, tid, ArcDir::Out, 1);
            return;
        }

        self.connect_tau(logical, cur, dst, loc.clone());
    }

    fn extract_wait_predicate(
        &self,
        parent: &MirFn,
        closure_arg: Option<&String>,
        lock_name: &str,
        inner_struct: Option<&str>,
    ) -> Option<CoreExpr> {
        let closure = resolve_closure_fn_from_arg(parent, closure_arg, self.mir_fns)
            .and_then(|name| self.mir_fns.iter().find(|f| f.name == name))
            .or_else(|| {
                let prefix = format!("{}::{{closure#", parent.name);
                self.mir_fns.iter().find(|f| f.name.starts_with(&prefix))
            })?;
        let fields = inner_struct.and_then(|s| self.meta.structs.get(s))?;
        let mut env: BTreeMap<u32, CoreExpr> = BTreeMap::new();
        for bb in closure.blocks.values() {
            for st in &bb.stmts {
                if let MirStmt::Assign { lhs, rhs, .. } = st
                    && let Some(dst) = parse_local_id(lhs)
                {
                    if let Some((_, fidx)) = crate::analyze_facts::parse_deref_field(rhs)
                        && let Some(field) = fields.iter().find(|f| f.index == fidx)
                    {
                        let key = format!("{lock_name}.{}", field.name);
                        env.insert(dst, CoreExpr::Ident(key));
                    } else if let Some(e) = parse_mir_rvalue(rhs, &env) {
                        env.insert(dst, e);
                    }
                }
            }
        }
        // Support short-circuit `&&`/`||` CFG predicates (`SwitchInt` on bool returning bool).
        if let Some(expr) = extract_cfg_bool_predicate(closure, 0, &env, &mut BTreeSet::new())
            && is_bool_predicate(&expr)
        {
            return Some(expr);
        }
        env.get(&0).cloned().filter(is_bool_predicate)
    }

    fn expr_is_modeled(&self, expr: &CoreExpr) -> bool {
        for r in expr.referenced_roots() {
            if !self.modeled_vars.contains(&r) {
                return false;
            }
        }
        for (root, field) in expr.field_accesses() {
            if !self.modeled_vars.contains(&format!("{root}.{field}")) {
                return false;
            }
        }
        true
    }

    fn connect_tau(&mut self, scope: &str, from: usize, to: usize, loc: Location) {
        let tid = self.new_tr(scope, "tau", ActionLabel::Tau, None, Vec::new(), loc);
        self.net.add_arc(from, tid, ArcDir::In, 1);
        self.net.add_arc(to, tid, ArcDir::Out, 1);
    }

    pub(super) fn wire_notifies(&mut self) {
        let pending = std::mem::take(&mut self.pending_notifies);
        for item in pending {
            self.net.add_arc(item.from_pid, item.tid, ArcDir::In, 1);
            self.net.add_arc(item.to_pid, item.tid, ArcDir::Out, 1);
            let waits = self
                .condvar_waits
                .get(&item.condvar)
                .cloned()
                .unwrap_or_default();
            if item.all {
                for (wait_pid, reacq_pid) in waits {
                    self.net.add_arc(wait_pid, item.tid, ArcDir::BroadcastIn, 0);
                    self.net.add_arc(reacq_pid, item.tid, ArcDir::BroadcastOut, 0);
                }
            } else if !waits.is_empty() {
                // Wire one wake branch per waiter plus an observable no-waiter inhibit branch (PASS-8 lockstep).
                let (first_w, first_r) = waits[0];
                self.net.add_arc(first_w, item.tid, ArcDir::In, 1);
                self.net.add_arc(first_r, item.tid, ArcDir::Out, 1);
                for &(w_pid, r_pid) in &waits[1..] {
                    let wake_tid = self.new_tr(
                        "condvar",
                        "notify_alt",
                        ActionLabel::Sync {
                            op: "notify".into(),
                            resource: item.condvar.clone(),
                        },
                        None,
                        Vec::new(),
                        item.loc.clone(),
                    );
                    self.net.add_arc(item.from_pid, wake_tid, ArcDir::In, 1);
                    self.net.add_arc(w_pid, wake_tid, ArcDir::In, 1);
                    self.net.add_arc(r_pid, wake_tid, ArcDir::Out, 1);
                    self.net.add_arc(item.to_pid, wake_tid, ArcDir::Out, 1);
                }
                let noop_tid = self.new_tr(
                    "condvar",
                    "notify_empty",
                    ActionLabel::Sync {
                        op: "notify".into(),
                        resource: item.condvar.clone(),
                    },
                    None,
                    Vec::new(),
                    item.loc.clone(),
                );
                self.net.add_arc(item.from_pid, noop_tid, ArcDir::In, 1);
                for &(w_pid, _) in &waits {
                    self.net.add_arc(w_pid, noop_tid, ArcDir::Inhibit, 1);
                }
                self.net.add_arc(item.to_pid, noop_tid, ArcDir::Out, 1);
            }
        }
    }
}

fn is_bool_predicate(e: &CoreExpr) -> bool {
    match e {
        CoreExpr::Ident(_) | CoreExpr::Lit(Literal::Bool(_)) => true,
        CoreExpr::Unary {
            op: UnaryOp::Not,
            operand,
        } => is_bool_predicate(operand),
        CoreExpr::Binary { op, .. } => op.is_comparison() || op.is_logical(),
        _ => false,
    }
}

fn extract_cfg_bool_predicate(
    closure: &MirFn,
    bid: u32,
    env: &BTreeMap<u32, CoreExpr>,
    visited: &mut BTreeSet<u32>,
) -> Option<CoreExpr> {
    if !visited.insert(bid) {
        return None;
    }
    let bb = closure.blocks.get(&bid)?;
    let mut local_env = env.clone();
    for st in &bb.stmts {
        if let MirStmt::Assign { lhs, rhs, .. } = st
            && let Some(dst) = parse_local_id(lhs)
            && let Some(e) = parse_mir_rvalue(rhs, &local_env)
        {
            local_env.insert(dst, e);
        }
    }
    let res = match &bb.terminator {
        MirTerm::Return { .. } => local_env.get(&0).cloned(),
        MirTerm::Goto { target } => extract_cfg_bool_predicate(closure, *target, &local_env, visited),
        MirTerm::SwitchInt {
            discr,
            targets,
            otherwise,
            ..
        } if targets.len() == 1 && targets[0].0 == 0 => {
            let cond = parse_mir_rvalue(discr, &local_env)?;
            let then_e = extract_cfg_bool_predicate(closure, *otherwise, &local_env, visited)?;
            let else_e = extract_cfg_bool_predicate(closure, targets[0].1, &local_env, visited)?;
            match (then_e, else_e) {
                (t, CoreExpr::Lit(Literal::Bool(false))) => Some(CoreExpr::Binary {
                    op: BinaryOp::And,
                    lhs: Box::new(cond),
                    rhs: Box::new(t),
                }),
                (CoreExpr::Lit(Literal::Bool(true)), f) => Some(CoreExpr::Binary {
                    op: BinaryOp::Or,
                    lhs: Box::new(cond),
                    rhs: Box::new(f),
                }),
                _ => None,
            }
        }
        _ => None,
    };
    visited.remove(&bid);
    res
}

fn collect_mut_borrowed_locals(mir_fn: &MirFn) -> BTreeSet<u32> {
    let mut borrowed = BTreeSet::new();
    for bb in mir_fn.blocks.values() {
        if bb.is_cleanup {
            continue;
        }
        for st in &bb.stmts {
            if let MirStmt::Assign { rhs, .. } = st
                && let Some(id) = parse_mut_borrowed_local(rhs)
            {
                borrowed.insert(id);
            }
        }
    }
    borrowed
}

fn parse_mut_borrowed_local(rhs: &str) -> Option<u32> {
    let rest = rhs
        .trim()
        .strip_prefix("&raw mut ")
        .or_else(|| rhs.trim().strip_prefix("&mut "))?
        .trim();
    let rest = rest.trim_start_matches('(').trim();
    let after_underscore = rest.strip_prefix('_')?;
    let digits: String = after_underscore
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    let tail = &after_underscore[digits.len()..];
    if tail.is_empty() || tail.starts_with('.') || tail.starts_with(')') || tail.starts_with(':') {
        digits.parse::<u32>().ok()
    } else {
        None
    }
}

fn step_local_cond_stmt(
    st: &MirStmt,
    aliases: &FunctionAliases,
    meta: &SourceMeta,
    modeled_vars: &BTreeSet<String>,
    mut_borrowed_locals: &BTreeSet<u32>,
    cur_cond: &mut BTreeMap<u32, CoreExpr>,
    invalidated: &mut BTreeSet<u32>,
) {
    let MirStmt::Assign { lhs, rhs, .. } = st else {
        return;
    };
    if let Some((res, field)) = aliases.resolve_guarded_field(lhs, meta) {
        let key = format!("{res}.{field}");
        let stale_ids: Vec<u32> = cur_cond
            .iter()
            .filter_map(|(&id, expr)| expr.referenced_roots().contains(&key).then_some(id))
            .collect();
        for id in stale_ids {
            cur_cond.remove(&id);
            invalidated.insert(id);
        }
        return;
    }
    let Some(dst) = parse_local_id(lhs) else {
        return;
    };
    cur_cond.remove(&dst);
    invalidated.remove(&dst);
    if mut_borrowed_locals.contains(&dst) {
        return;
    }
    if let Some((res, field)) = aliases.resolve_guarded_field(rhs, meta) {
        let key = format!("{res}.{field}");
        if modeled_vars.contains(&key) {
            cur_cond.insert(dst, CoreExpr::Ident(key));
        }
    } else if let Some((op, rest)) = rhs
        .trim()
        .strip_prefix("AddWithOverflow(")
        .map(|r| (BinaryOp::Add, r))
        .or_else(|| {
            rhs.trim()
                .strip_prefix("SubWithOverflow(")
                .map(|r| (BinaryOp::Sub, r))
        })
        .or_else(|| {
            rhs.trim()
                .strip_prefix("MulWithOverflow(")
                .map(|r| (BinaryOp::Mul, r))
        })
        && let Some(inner) = rest.strip_suffix(')')
        && let Some((a_s, b_s)) = inner.split_once(',')
        && let (Some(a), Some(b)) = (
            parse_mir_rvalue(a_s, cur_cond),
            parse_mir_rvalue(b_s, cur_cond),
        )
    {
        cur_cond.insert(
            dst,
            CoreExpr::Binary {
                op,
                lhs: Box::new(a),
                rhs: Box::new(b),
            },
        );
    } else if let Some(e) = parse_mir_rvalue(rhs, cur_cond) {
        cur_cond.insert(dst, e);
    }
}

/// Follow statement-free `Goto` / constant-boolean-or-int `SwitchInt` blocks
/// (e.g., Rust MIR drop-flag checks after a conditional move of a lock guard).
/// Returns `start_bb` unchanged unless a constant `SwitchInt` actually resolves.
fn resolve_const_switch_target(
    mir_fn: &MirFn,
    start_bb: u32,
    cur_cond: &BTreeMap<u32, CoreExpr>,
    mut_borrowed_locals: &BTreeSet<u32>,
) -> u32 {
    let mut resolved = start_bb;
    let mut probe = start_bb;
    let mut visited = BTreeSet::new();
    while visited.insert(probe) {
        let Some(bb) = mir_fn.blocks.get(&probe) else {
            break;
        };
        if bb.is_cleanup || !bb.stmts.iter().all(|s| matches!(s, MirStmt::Other { .. })) {
            break;
        }
        match &bb.terminator {
            MirTerm::Goto { target } => {
                probe = *target;
            }
            MirTerm::SwitchInt {
                discr,
                targets,
                otherwise,
                ..
            } => {
                let Some(id) = parse_local_id(discr) else {
                    break;
                };
                if mut_borrowed_locals.contains(&id) {
                    break;
                }
                let const_val = match cur_cond.get(&id) {
                    Some(CoreExpr::Lit(Literal::Bool(b))) => Some(u128::from(*b)),
                    Some(CoreExpr::Lit(Literal::Int(n))) => u128::try_from(*n).ok(),
                    _ => None,
                };
                let Some(v) = const_val else {
                    break;
                };
                let next = targets
                    .iter()
                    .find(|(tv, _)| *tv == v)
                    .map(|(_, tb)| *tb)
                    .unwrap_or(*otherwise);
                resolved = next;
                probe = next;
            }
            _ => break,
        }
    }
    resolved
}

pub(super) fn outer_arm_spawn_info(
    outer: &MirFn,
    start: u32,
    mir_fns: &[MirFn],
) -> Option<(bool, Option<String>)> {
    let mut seen = BTreeSet::new();
    let mut cur = start;
    while seen.insert(cur) {
        let bb = outer.blocks.get(&cur)?;
        match &bb.terminator {
            MirTerm::Call {
                func, args, target, ..
            } => {
                if func.contains("Scope::") && func.contains("spawn") {
                    let cname = resolve_closure_fn_from_arg(outer, args.get(1), mir_fns);
                    return Some((true, cname));
                }
                cur = (*target)?;
            }
            MirTerm::Goto { target } => cur = *target,
            MirTerm::Drop { target, .. } => cur = (*target)?,
            MirTerm::Assert { target, .. } => cur = *target,
            _ => return Some((false, None)),
        }
    }
    Some((false, None))
}

pub(super) fn parse_const_usize(s: &str) -> Option<usize> {
    let c = s.trim().strip_prefix("const ")?.trim();
    c.split('_').next().unwrap_or(c).parse::<usize>().ok()
}

pub(super) fn extract_named_const(rhs: &str, key: &str) -> Option<i64> {
    let pos = rhs.find(key)?;
    let after = rhs[pos + key.len()..].trim();
    let c = after.strip_prefix("const ").unwrap_or(after);
    c.split(|ch: char| ch == '_' || ch == ',' || ch == '}' || ch.is_whitespace())
        .next()?
        .parse::<i64>()
        .ok()
}
