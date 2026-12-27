use super::*;

impl ConcLowerer {
    pub(super) fn lower_block(
        &mut self,
        scope: &str,
        block: &Block,
        mut cur: usize,
        fn_end: usize,
        locks: &mut Vec<ActiveLock>,
    ) -> usize {
        for stmt in &block.stmts {
            cur = self.lower_stmt(scope, stmt, cur, fn_end, locks);
        }
        cur
    }

    fn lower_stmt(
        &mut self,
        scope: &str,
        stmt: &Stmt,
        cur: usize,
        fn_end: usize,
        locks: &mut Vec<ActiveLock>,
    ) -> usize {
        match stmt {
            Stmt::Lock {
                mode,
                guard,
                resource,
                body,
                loc,
            } => {
                let rname = resource.join("::");
                let Some(&(lpid, excl_w)) = self.lock_places.get(&rname) else {
                    return cur;
                };
                let weight = match mode {
                    LockMode::Mutex | LockMode::RwWrite => excl_w,
                    LockMode::RwRead => 1,
                };
                let op_name = match mode {
                    LockMode::Mutex => "lock",
                    LockMode::RwRead => "read_lock",
                    LockMode::RwWrite => "write_lock",
                };
                let after_acq = self.new_ctrl(scope, "in_lock", loc.clone());
                let acq = self.new_tr(
                    scope,
                    op_name,
                    ActionLabel::Sync {
                        op: op_name.to_string(),
                        resource: rname.clone(),
                    },
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, acq, ArcDir::In, 1);
                self.net.add_arc(lpid, acq, ArcDir::In, weight);
                self.net.add_arc(after_acq, acq, ArcDir::Out, 1);

                locks.push(ActiveLock {
                    resource: rname.clone(),
                    place: lpid,
                    weight,
                    guard: guard.clone(),
                });
                let before_rel = self.lower_block(scope, body, after_acq, fn_end, locks);
                // Pop if still held (wasn't explicitly `unlock`ed inside body).
                if let Some(pos) = locks
                    .iter()
                    .rposition(|l| l.resource == rname && l.guard == *guard)
                {
                    let released = locks.remove(pos);
                    let after_rel = self.new_ctrl(scope, "after_lock", loc.clone());
                    let rel = self.new_tr(
                        scope,
                        "unlock",
                        ActionLabel::Sync {
                            op: "unlock".into(),
                            resource: released.resource,
                        },
                        None,
                        Vec::new(),
                        loc.clone(),
                    );
                    self.net.add_arc(before_rel, rel, ArcDir::In, 1);
                    self.net.add_arc(released.place, rel, ArcDir::Out, released.weight);
                    self.net.add_arc(after_rel, rel, ArcDir::Out, 1);
                    after_rel
                } else {
                    before_rel
                }
            }
            Stmt::Unlock { guard, loc } => {
                if let Some(pos) = locks
                    .iter()
                    .rposition(|l| l.guard.as_deref() == Some(guard.as_str()))
                {
                    let released = locks.remove(pos);
                    let next = self.new_ctrl(scope, "after_unlock", loc.clone());
                    let rel = self.new_tr(
                        scope,
                        "unlock",
                        ActionLabel::Sync {
                            op: "unlock".into(),
                            resource: released.resource,
                        },
                        None,
                        Vec::new(),
                        loc.clone(),
                    );
                    self.net.add_arc(cur, rel, ArcDir::In, 1);
                    self.net.add_arc(released.place, rel, ArcDir::Out, released.weight);
                    self.net.add_arc(next, rel, ArcDir::Out, 1);
                    next
                } else {
                    cur
                }
            }
            Stmt::WaitWhile {
                condvar,
                cond,
                body,
                loc,
            } => {
                let Some(lock_name) = self.condvar_locks.get(condvar).cloned() else {
                    return cur;
                };
                let Some(&(lpid, excl_w)) = self.lock_places.get(&lock_name) else {
                    return cur;
                };
                let header = cur;
                let wait_id = self.next_id();
                let wait_pid = self.net.add_place(
                    format!("{scope}::wait_{condvar}_{wait_id}"),
                    PlaceRole::Wait,
                    Some(scope.to_string()),
                    0,
                    None,
                    loc.clone(),
                );
                let reacq_id = self.next_id();
                let reacquire_pid = self.net.add_place(
                    format!("{scope}::reacq_{condvar}_{reacq_id}"),
                    PlaceRole::Reacquire,
                    Some(scope.to_string()),
                    0,
                    None,
                    loc.clone(),
                );
                self.condvar_waits
                    .entry(condvar.clone())
                    .or_default()
                    .push((wait_pid, reacquire_pid));

                let after_loop = self.new_ctrl(scope, "after_wait", loc.clone());
                let wait_entry = if let Some(b) = body {
                    self.lower_block(scope, b, header, fn_end, locks)
                } else {
                    header
                };
                let enter_wait = self.new_tr(
                    scope,
                    "cond_wait",
                    ActionLabel::Sync {
                        op: "wait".into(),
                        resource: condvar.clone(),
                    },
                    Some(cond.clone()),
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(wait_entry, enter_wait, ArcDir::In, 1);
                self.net.add_arc(lpid, enter_wait, ArcDir::Out, excl_w);
                self.net.add_arc(wait_pid, enter_wait, ArcDir::Out, 1);

                let reacq = self.new_tr(
                    scope,
                    "cond_reacquire",
                    ActionLabel::Tau,
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(reacquire_pid, reacq, ArcDir::In, 1);
                self.net.add_arc(lpid, reacq, ArcDir::In, excl_w);
                self.net.add_arc(header, reacq, ArcDir::Out, 1);

                let exit_wait = self.new_tr(
                    scope,
                    "cond_exit",
                    ActionLabel::Tau,
                    Some(CoreExpr::Unary {
                        op: UnaryOp::Not,
                        operand: Box::new(cond.clone()),
                    }),
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(header, exit_wait, ArcDir::In, 1);
                self.net.add_arc(after_loop, exit_wait, ArcDir::Out, 1);
                after_loop
            }
            Stmt::Notify { condvar, all, loc } => {
                let next = self.new_ctrl(scope, "after_notify", loc.clone());
                let tid = self.new_tr(
                    scope,
                    if *all { "notify_all" } else { "notify" },
                    ActionLabel::Sync {
                        op: if *all { "notify_all" } else { "notify" }.into(),
                        resource: condvar.clone(),
                    },
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.pending_notifies.push(PendingNotify {
                    tid,
                    condvar: condvar.clone(),
                    all: *all,
                    from_pid: cur,
                    to_pid: next,
                    loc: loc.clone(),
                });
                next
            }
            Stmt::SemOp {
                resource,
                acquire,
                count,
                loc,
            } => {
                let Some(&spid) = self.sem_places.get(resource) else {
                    return cur;
                };
                let w = count.unwrap_or(1) as usize;
                let next = self.new_ctrl(scope, "after_sem", loc.clone());
                let op_name = if *acquire { "acquire" } else { "release" };
                let tid = self.new_tr(
                    scope,
                    op_name,
                    ActionLabel::Sync {
                        op: op_name.into(),
                        resource: resource.clone(),
                    },
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, tid, ArcDir::In, 1);
                self.net.add_arc(
                    spid,
                    tid,
                    if *acquire { ArcDir::In } else { ArcDir::Out },
                    w,
                );
                self.net.add_arc(next, tid, ArcDir::Out, 1);
                next
            }
            Stmt::Send { channel, loc, .. } => {
                let Some(&cpid) = self.chan_places.get(channel) else {
                    return cur;
                };
                let next = self.new_ctrl(scope, "after_send", loc.clone());
                let tid = self.new_tr(
                    scope,
                    "send",
                    ActionLabel::Sync {
                        op: "send".into(),
                        resource: channel.clone(),
                    },
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, tid, ArcDir::In, 1);
                self.net.add_arc(cpid, tid, ArcDir::Out, 1);
                self.net.add_arc(next, tid, ArcDir::Out, 1);
                next
            }
            Stmt::Let {
                init: LetInit::Recv { channel },
                loc,
                ..
            } => {
                let Some(&cpid) = self.chan_places.get(channel) else {
                    return cur;
                };
                let next = self.new_ctrl(scope, "after_recv", loc.clone());
                let tid = self.new_tr(
                    scope,
                    "recv",
                    ActionLabel::Sync {
                        op: "recv".into(),
                        resource: channel.clone(),
                    },
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, tid, ArcDir::In, 1);
                self.net.add_arc(cpid, tid, ArcDir::In, 1);
                self.net.add_arc(next, tid, ArcDir::Out, 1);
                next
            }
            Stmt::Assign { target, value, loc } => {
                let key = target.to_string();
                if self.modeled_vars.contains(&key) && self.expr_is_modeled(value) {
                    let next = self.new_ctrl(scope, "after_assign", loc.clone());
                    let tid = self.new_tr(
                        scope,
                        "assign",
                        ActionLabel::Tau,
                        None,
                        vec![PnUpdate {
                            target: key,
                            expr: value.clone(),
                        }],
                        loc.clone(),
                    );
                    self.net.add_arc(cur, tid, ArcDir::In, 1);
                    self.net.add_arc(next, tid, ArcDir::Out, 1);
                    next
                } else {
                    cur
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                loc,
            } => {
                let modeled = self.expr_is_modeled(cond);
                if !modeled {
                    self.net.envelope.degradations.push(
                        "lower_design_to_pn",
                        ApproximationKind::OverApprox,
                        format!("unmodeled branch condition '{cond}' lowered nondeterministically"),
                        loc.clone(),
                    );
                }
                let then_start = self.new_ctrl(scope, "if_then", loc.clone());
                let after_if = self.new_ctrl(scope, "after_if", loc.clone());
                let t_branch = self.new_tr(
                    scope,
                    "br_then",
                    ActionLabel::Tau,
                    modeled.then(|| cond.clone()),
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, t_branch, ArcDir::In, 1);
                self.net.add_arc(then_start, t_branch, ArcDir::Out, 1);
                let then_end = self.lower_block(scope, then_body, then_start, fn_end, locks);
                let join_t = self.new_tr(scope, "if_join_t", ActionLabel::Tau, None, Vec::new(), loc.clone());
                self.net.add_arc(then_end, join_t, ArcDir::In, 1);
                self.net.add_arc(after_if, join_t, ArcDir::Out, 1);

                let else_guard = modeled.then(|| CoreExpr::Unary {
                    op: UnaryOp::Not,
                    operand: Box::new(cond.clone()),
                });
                if let Some(eb) = else_body {
                    let else_start = self.new_ctrl(scope, "if_else", loc.clone());
                    let e_branch = self.new_tr(
                        scope,
                        "br_else",
                        ActionLabel::Tau,
                        else_guard,
                        Vec::new(),
                        loc.clone(),
                    );
                    self.net.add_arc(cur, e_branch, ArcDir::In, 1);
                    self.net.add_arc(else_start, e_branch, ArcDir::Out, 1);
                    let else_end = self.lower_block(scope, eb, else_start, fn_end, locks);
                    let join_e = self.new_tr(scope, "if_join_e", ActionLabel::Tau, None, Vec::new(), loc.clone());
                    self.net.add_arc(else_end, join_e, ArcDir::In, 1);
                    self.net.add_arc(after_if, join_e, ArcDir::Out, 1);
                } else {
                    let e_skip = self.new_tr(
                        scope,
                        "br_skip",
                        ActionLabel::Tau,
                        else_guard,
                        Vec::new(),
                        loc.clone(),
                    );
                    self.net.add_arc(cur, e_skip, ArcDir::In, 1);
                    self.net.add_arc(after_if, e_skip, ArcDir::Out, 1);
                }
                after_if
            }
            Stmt::While { cond, body, loc } => {
                let modeled = self.expr_is_modeled(cond);
                let body_start = self.new_ctrl(scope, "while_body", loc.clone());
                let after = self.new_ctrl(scope, "after_while", loc.clone());
                let enter = self.new_tr(
                    scope,
                    "while_enter",
                    ActionLabel::Tau,
                    modeled.then(|| cond.clone()),
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, enter, ArcDir::In, 1);
                self.net.add_arc(body_start, enter, ArcDir::Out, 1);
                let body_end = self.lower_block(scope, body, body_start, fn_end, locks);
                let back = self.new_tr(scope, "while_back", ActionLabel::Tau, None, Vec::new(), loc.clone());
                self.net.add_arc(body_end, back, ArcDir::In, 1);
                self.net.add_arc(cur, back, ArcDir::Out, 1);
                let exit = self.new_tr(
                    scope,
                    "while_exit",
                    ActionLabel::Tau,
                    modeled.then(|| CoreExpr::Unary {
                        op: UnaryOp::Not,
                        operand: Box::new(cond.clone()),
                    }),
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, exit, ArcDir::In, 1);
                self.net.add_arc(after, exit, ArcDir::Out, 1);
                after
            }
            Stmt::Hole(hole) => self.lower_hole(scope, hole, cur, fn_end, locks),
            Stmt::Emit { milestone, loc } => {
                let next = self.new_ctrl(scope, "after_emit", loc.clone());
                let tid = self.new_tr(
                    scope,
                    &format!("emit_{milestone}"),
                    ActionLabel::Milestone(milestone.clone()),
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(cur, tid, ArcDir::In, 1);
                self.net.add_arc(next, tid, ArcDir::Out, 1);
                next
            }
            Stmt::Scope { tasks, loc } => {
                let after = self.new_ctrl(scope, "after_scope", loc.clone());
                let fork = self.new_tr(scope, "scope_fork", ActionLabel::Tau, None, Vec::new(), loc.clone());
                let join = self.new_tr(scope, "scope_join", ActionLabel::Tau, None, Vec::new(), loc.clone());
                self.net.add_arc(cur, fork, ArcDir::In, 1);
                for tname in tasks {
                    if let Some(&(s_pid, e_pid)) = self.task_ends.get(tname) {
                        let w = self.task_bounds.get(tname).copied().unwrap_or(1);
                        self.net.add_arc(s_pid, fork, ArcDir::Out, w);
                        self.net.add_arc(e_pid, join, ArcDir::In, w);
                    }
                }
                self.net.add_arc(after, join, ArcDir::Out, 1);
                after
            }
            Stmt::Select { arms, loc } => {
                let after = self.new_ctrl(scope, "after_select", loc.clone());
                for arm in arms {
                    let (arm_start, arm_body, arm_loc) = match arm {
                        SelectArm::Recv { channel, body, loc, .. } => {
                            let s = self.new_ctrl(scope, "sel_recv", loc.clone());
                            let tid = self.new_tr(
                                scope,
                                "sel_recv",
                                ActionLabel::Sync {
                                    op: "recv".into(),
                                    resource: channel.clone(),
                                },
                                None,
                                Vec::new(),
                                loc.clone(),
                            );
                            self.net.add_arc(cur, tid, ArcDir::In, 1);
                            if let Some(&cpid) = self.chan_places.get(channel) {
                                self.net.add_arc(cpid, tid, ArcDir::In, 1);
                            }
                            self.net.add_arc(s, tid, ArcDir::Out, 1);
                            (s, body, loc)
                        }
                        SelectArm::Acquire { semaphore, count, body, loc } => {
                            let s = self.new_ctrl(scope, "sel_acq", loc.clone());
                            let tid = self.new_tr(
                                scope,
                                "sel_acq",
                                ActionLabel::Sync {
                                    op: "acquire".into(),
                                    resource: semaphore.clone(),
                                },
                                None,
                                Vec::new(),
                                loc.clone(),
                            );
                            self.net.add_arc(cur, tid, ArcDir::In, 1);
                            if let Some(&spid) = self.sem_places.get(semaphore) {
                                self.net.add_arc(spid, tid, ArcDir::In, count.unwrap_or(1) as usize);
                            }
                            self.net.add_arc(s, tid, ArcDir::Out, 1);
                            (s, body, loc)
                        }
                        SelectArm::Default { body, loc } | SelectArm::Wait { body, loc, .. } => {
                            let s = self.new_ctrl(scope, "sel_def", loc.clone());
                            let tid = self.new_tr(scope, "sel_def", ActionLabel::Tau, None, Vec::new(), loc.clone());
                            self.net.add_arc(cur, tid, ArcDir::In, 1);
                            self.net.add_arc(s, tid, ArcDir::Out, 1);
                            (s, body, loc)
                        }
                    };
                    let arm_end = self.lower_block(scope, arm_body, arm_start, fn_end, locks);
                    let join = self.new_tr(scope, "sel_join", ActionLabel::Tau, None, Vec::new(), arm_loc.clone());
                    self.net.add_arc(arm_end, join, ArcDir::In, 1);
                    self.net.add_arc(after, join, ArcDir::Out, 1);
                }
                after
            }
            Stmt::Return { loc, .. } => {
                // Release all active lexical locks in LIFO order before jumping to function end.
                let mut ret_cur = cur;
                let active: Vec<ActiveLock> = locks.iter().rev().cloned().collect();
                for l in active {
                    let next = self.new_ctrl(scope, "ret_unlock", loc.clone());
                    let rel = self.new_tr(
                        scope,
                        "unlock",
                        ActionLabel::Sync {
                            op: "unlock".into(),
                            resource: l.resource,
                        },
                        None,
                        Vec::new(),
                        loc.clone(),
                    );
                    self.net.add_arc(ret_cur, rel, ArcDir::In, 1);
                    self.net.add_arc(l.place, rel, ArcDir::Out, l.weight);
                    self.net.add_arc(next, rel, ArcDir::Out, 1);
                    ret_cur = next;
                }
                let ret_tr = self.new_tr(
                    scope,
                    "return",
                    ActionLabel::FnComplete(scope.to_string()),
                    None,
                    Vec::new(),
                    loc.clone(),
                );
                self.net.add_arc(ret_cur, ret_tr, ArcDir::In, 1);
                self.net.add_arc(fn_end, ret_tr, ArcDir::Out, 1);
                self.new_ctrl(scope, "unreachable_after_ret", loc.clone())
            }
            _ => cur,
        }
    }

    fn lower_hole(
        &mut self,
        scope: &str,
        hole: &HoleSpec,
        cur: usize,
        fn_end: usize,
        locks: &mut Vec<ActiveLock>,
    ) -> usize {
        let mut after_body = cur;
        if let Some(body) = &hole.modeled_body {
            // Fast path: if all statements in the hole are modeled assignments, fire atomically.
            let pure_assigns = body.stmts.iter().all(|s| matches!(s, Stmt::Assign { .. }));
            if pure_assigns && !body.stmts.is_empty() {
                let updates: Vec<PnUpdate> = body
                    .stmts
                    .iter()
                    .filter_map(|s| match s {
                        Stmt::Assign { target, value, .. } => {
                            let key = target.to_string();
                            (self.modeled_vars.contains(&key) && self.expr_is_modeled(value))
                                .then_some(PnUpdate {
                                    target: key,
                                    expr: value.clone(),
                                })
                        }
                        _ => None,
                    })
                    .collect();
                let next = self.new_ctrl(scope, &format!("after_{}", hole.id), hole.loc.clone());
                let label = hole
                    .emit
                    .as_ref()
                    .map(|m| ActionLabel::Milestone(m.clone()))
                    .unwrap_or(ActionLabel::Tau);
                let tid = self.new_tr(scope, &hole.id, label, None, updates, hole.loc.clone());
                self.net.add_arc(cur, tid, ArcDir::In, 1);
                self.net.add_arc(next, tid, ArcDir::Out, 1);
                return next;
            }
            after_body = self.lower_block(scope, body, cur, fn_end, locks);
        }
        if let Some(ms) = &hole.emit {
            let next = self.new_ctrl(scope, &format!("after_{}", hole.id), hole.loc.clone());
            let tid = self.new_tr(
                scope,
                &format!("{}_emit_{ms}", hole.id),
                ActionLabel::Milestone(ms.clone()),
                None,
                Vec::new(),
                hole.loc.clone(),
            );
            self.net.add_arc(after_body, tid, ArcDir::In, 1);
            self.net.add_arc(next, tid, ArcDir::Out, 1);
            next
        } else {
            after_body
        }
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
                // Single-waiter wake branch + no-waiter inhibit branch.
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

pub(super) fn default_expr(ty: &Type) -> CoreExpr {
    match ty {
        Type::Bool => CoreExpr::Lit(Literal::Bool(false)),
        Type::BoundedInt { lo, .. } => CoreExpr::Lit(Literal::Int(i128::from(*lo))),
        Type::Int => CoreExpr::Lit(Literal::Int(0)),
        Type::Enum { variants } => CoreExpr::Ident(
            variants
                .first()
                .cloned()
                .unwrap_or_else(|| "Unknown".to_string()),
        ),
        _ => CoreExpr::Lit(Literal::Int(0)),
    }
}
