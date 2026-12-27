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
        for _ in 0..2 {
            for bb in mir_fn.blocks.values() {
                if bb.is_cleanup {
                    continue;
                }
                for st in &bb.stmts {
                    if let MirStmt::Assign { lhs, rhs, .. } = st
                        && let Some(dst) = parse_local_id(lhs)
                    {
                        if let Some((res, field)) = aliases.resolve_guarded_field(rhs, self.meta) {
                            let key = format!("{res}.{field}");
                            if self.modeled_vars.contains(&key) {
                                local_cond.insert(dst, CoreExpr::Ident(key));
                            }
                        } else if let Some(inner) = rhs
                            .trim()
                            .strip_prefix("discriminant(")
                            .and_then(|x| x.strip_suffix(')'))
                            && let Some(src) = parse_local_id(inner)
                            && cas_result_locals.contains(&src)
                        {
                            cas_result_locals.insert(dst);
                        } else if let Some((is_add, rest)) = rhs
                            .trim()
                            .strip_prefix("AddWithOverflow(")
                            .map(|r| (true, r))
                            .or_else(|| {
                                rhs.trim()
                                    .strip_prefix("SubWithOverflow(")
                                    .map(|r| (false, r))
                            })
                            && let Some(inner) = rest.strip_suffix(')')
                            && let Some((a_s, b_s)) = inner.split_once(',')
                            && let (Some(a), Some(b)) = (
                                parse_mir_rvalue(a_s, &local_cond),
                                parse_mir_rvalue(b_s, &local_cond),
                            )
                        {
                            local_cond.insert(
                                dst,
                                CoreExpr::Binary {
                                    op: if is_add { BinaryOp::Add } else { BinaryOp::Sub },
                                    lhs: Box::new(a),
                                    rhs: Box::new(b),
                                },
                            );
                        } else if let Some(e) = parse_mir_rvalue(rhs, &local_cond) {
                            local_cond.insert(dst, e);
                        }
                    }
                }
            }
        }

        // Handle entry functions wrapping `std::thread::scope`.
        if let Some(tasks) = scope_map.get(&mir_fn.name) {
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
            for (tname, bound) in tasks {
                if let Some(&(s_pid, e_pid)) = self.task_ends.get(tname) {
                    self.net.add_arc(s_pid, fork, ArcDir::Out, *bound);
                    self.net.add_arc(e_pid, join, ArcDir::In, *bound);
                }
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

        // Translate every non-cleanup basic block.
        for (&bid, bb) in &mir_fn.blocks {
            if bb.is_cleanup {
                continue;
            }
            let mut cur = bb_entry[&bid];

            // Emit modeled guarded field writes inside the block.
            for st in &bb.stmts {
                if let MirStmt::Assign { lhs, rhs, loc } = st
                    && let Some((res, field)) = aliases.resolve_guarded_field(lhs, self.meta)
                {
                    let key = format!("{res}.{field}");
                    if self.modeled_vars.contains(&key)
                        && let Some(expr) = parse_mir_rvalue(rhs, &local_cond)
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

            match &bb.terminator {
                MirTerm::Goto { target } => {
                    if let Some(&dst) = bb_entry.get(target) {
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
                    let Some(&dst) = bb_entry.get(target) else {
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
                            if !matches!(
                                mir_fn.blocks.get(&tb).map(|b| &b.terminator),
                                Some(MirTerm::Unreachable)
                            ) && let Some(&dst) = bb_entry.get(&tb)
                            {
                                self.connect_tau(logical, cur, dst, loc.clone());
                            }
                        }
                        if !matches!(
                            mir_fn.blocks.get(otherwise).map(|b| &b.terminator),
                            Some(MirTerm::Unreachable)
                        ) && let Some(&dst) = bb_entry.get(otherwise)
                        {
                            self.connect_tau(logical, cur, dst, loc.clone());
                        }
                        continue;
                    }
                    let cond_expr = parse_local_id(discr).and_then(|id| local_cond.get(&id)).cloned();
                    let modeled = cond_expr
                        .as_ref()
                        .is_some_and(|e| self.expr_is_modeled(e));
                    for &(val, tb) in targets {
                        if matches!(
                            mir_fn.blocks.get(&tb).map(|b| &b.terminator),
                            Some(MirTerm::Unreachable)
                        ) {
                            continue;
                        }
                        if let Some(&dst) = bb_entry.get(&tb) {
                            let guard = if modeled {
                                cond_expr.as_ref().map(|c| {
                                    if val == 0 {
                                        CoreExpr::Unary {
                                            op: UnaryOp::Not,
                                            operand: Box::new(c.clone()),
                                        }
                                    } else {
                                        c.clone()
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
                    if !matches!(
                        mir_fn.blocks.get(otherwise).map(|b| &b.terminator),
                        Some(MirTerm::Unreachable)
                    ) && let Some(&dst) = bb_entry.get(otherwise) {
                        let guard = if modeled {
                            cond_expr.clone()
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
                    if let Some(&dst) = bb_entry.get(target) {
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
                    let Some(&dst) = bb_entry.get(target) else {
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

        // `Condvar::wait_while(cv, guard, closure)`
        if func.contains("Condvar::wait_while")
            && let Some(cv_id) = args.first().and_then(|a| parse_local_id(a))
            && let Some(cv_name) = aliases.cv_locals.get(&cv_id)
            && let Some(g_id) = args.get(1).and_then(|a| parse_local_id(a))
            && let Some(g) = aliases.guard_locals.get(&g_id)
            && let Some(&(lpid, excl_w)) = self.lock_places.get(&g.resource)
        {
            let pred = self.extract_wait_predicate(mir_fn, &g.resource, g.inner_struct.as_deref());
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

        // `SyncSender::send`
        if func.contains("SyncSender")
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
        lock_name: &str,
        inner_struct: Option<&str>,
    ) -> Option<CoreExpr> {
        let prefix = format!("{}::{{closure#", parent.name);
        let closure = self.mir_fns.iter().find(|f| f.name.starts_with(&prefix))?;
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
        env.get(&0).cloned().filter(|e| {
            matches!(
                e,
                CoreExpr::Binary {
                    op: BinaryOp::Eq
                        | BinaryOp::Ne
                        | BinaryOp::Lt
                        | BinaryOp::Le
                        | BinaryOp::Gt
                        | BinaryOp::Ge,
                    ..
                }
            )
        })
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
            } else if let Some((first_w, first_r)) = waits.first() {
                self.net.add_arc(*first_w, item.tid, ArcDir::In, 1);
                self.net.add_arc(*first_r, item.tid, ArcDir::Out, 1);
                let noop_tid = self.new_tr(
                    "condvar",
                    "notify_empty",
                    ActionLabel::Tau,
                    None,
                    Vec::new(),
                    item.loc.clone(),
                );
                self.net.add_arc(item.from_pid, noop_tid, ArcDir::In, 1);
                self.net.add_arc(*first_w, noop_tid, ArcDir::Inhibit, 1);
                self.net.add_arc(item.to_pid, noop_tid, ArcDir::Out, 1);
            }
        }
    }
}

pub(super) fn outer_arm_spawns(outer: &MirFn, start: u32) -> bool {
    let mut seen = BTreeSet::new();
    let mut cur = start;
    while seen.insert(cur) {
        let Some(bb) = outer.blocks.get(&cur) else {
            return false;
        };
        match &bb.terminator {
            MirTerm::Call { func, target, .. } => {
                if func.contains("Scope::") && func.contains("spawn") {
                    return true;
                }
                match target {
                    Some(t) => cur = *t,
                    None => return false,
                }
            }
            MirTerm::Goto { target } => cur = *target,
            _ => return false,
        }
    }
    false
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
