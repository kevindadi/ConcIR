use super::*;

impl Printer {
    pub(super) fn print_block_body(&mut self, block: &Block, level: usize) {
        for stmt in &block.stmts {
            self.print_stmt(stmt, level);
        }
    }

    fn print_stmt(&mut self, stmt: &Stmt, level: usize) {
        match stmt {
            Stmt::Hole(h) => {
                self.req_prefix(&h.loc, level);
                self.ind(level);
                self.print_hole_inline(h, level);
                self.out.push('\n');
            }
            Stmt::Lock {
                mode,
                guard,
                resource,
                body,
                loc,
            } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let kw = match mode {
                    LockMode::Mutex => "lock",
                    LockMode::RwRead => "read",
                    LockMode::RwWrite => "write",
                };
                if let Some(g) = guard {
                    let _ = writeln!(self.out, "{kw} {g} = {} {{", resource.join("::"));
                } else {
                    let _ = writeln!(self.out, "{kw} {} {{", resource.join("::"));
                }
                self.print_block_body(body, level + 1);
                self.ind(level);
                self.out.push_str("}\n");
            }
            Stmt::Unlock { guard, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "unlock {guard}");
            }
            Stmt::WaitWhile {
                condvar,
                cond,
                body,
                loc,
            } => {
                self.req_prefix(loc, level);
                self.ind(level);
                if let Some(b) = body {
                    let _ = writeln!(self.out, "wait {condvar} while {} {{", fmt_header_expr(cond));
                    self.print_block_body(b, level + 1);
                    self.ind(level);
                    self.out.push_str("}\n");
                } else {
                    let _ = writeln!(self.out, "wait {condvar} while {}", fmt_header_expr(cond));
                }
            }
            Stmt::Notify { condvar, all, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let kw = if *all { "notify_all" } else { "notify" };
                let _ = writeln!(self.out, "{kw} {condvar}");
            }
            Stmt::SemOp {
                resource,
                acquire,
                count,
                loc,
            } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let kw = if *acquire { "acquire" } else { "release" };
                if let Some(c) = count {
                    let _ = writeln!(self.out, "{kw} {resource}({c})");
                } else {
                    let _ = writeln!(self.out, "{kw} {resource}");
                }
            }
            Stmt::Send {
                channel,
                value,
                loc,
            } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "send {channel}({value})");
            }
            Stmt::AtomicStore {
                resource,
                value,
                ordering,
                loc,
            } => {
                self.req_prefix(loc, level);
                self.ind(level);
                if let Some(ord) = ordering {
                    let _ = writeln!(self.out, "{resource}.store({value}, {})", fmt_ordering(*ord));
                } else {
                    let _ = writeln!(self.out, "{resource}.store({value})");
                }
            }
            Stmt::Let {
                is_mut,
                name,
                ty,
                init,
                loc,
            } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let mut_kw = if *is_mut { "mut " } else { "" };
                let _ = write!(self.out, "let {mut_kw}{name}");
                if let Some(t) = ty {
                    let _ = write!(self.out, ": {t}");
                }
                self.out.push_str(" = ");
                match init {
                    LetInit::Expr(e) => {
                        let _ = writeln!(self.out, "{e}");
                    }
                    LetInit::Recv { channel } => {
                        let _ = writeln!(self.out, "recv {channel}");
                    }
                    LetInit::Spawn { func, args } => {
                        let parts: Vec<String> = args.iter().map(ToString::to_string).collect();
                        let _ = writeln!(self.out, "spawn {}({})", func.join("::"), parts.join(", "));
                    }
                    LetInit::Call { func, args } => {
                        let parts: Vec<String> = args.iter().map(ToString::to_string).collect();
                        let _ = writeln!(self.out, "{}({})", func.join("::"), parts.join(", "));
                    }
                    LetInit::AtomicLoad { resource, ordering } => {
                        if let Some(ord) = ordering {
                            let _ = writeln!(self.out, "{resource}.load({})", fmt_ordering(*ord));
                        } else {
                            let _ = writeln!(self.out, "{resource}.load()");
                        }
                    }
                    LetInit::AtomicCas {
                        resource,
                        expected,
                        desired,
                        ordering,
                    } => {
                        if let Some(ord) = ordering {
                            let _ = writeln!(
                                self.out,
                                "{resource}.cas({expected}, {desired}, {})",
                                fmt_ordering(*ord)
                            );
                        } else {
                            let _ = writeln!(self.out, "{resource}.cas({expected}, {desired})");
                        }
                    }
                }
            }
            Stmt::Assign { target, value, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "{target} = {value}");
            }
            Stmt::CallStmt { func, args, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let parts: Vec<String> = args.iter().map(ToString::to_string).collect();
                let _ = writeln!(self.out, "{}({})", func.join("::"), parts.join(", "));
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                loc,
            } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "if {} {{", fmt_header_expr(cond));
                self.print_block_body(then_body, level + 1);
                self.ind(level);
                if let Some(eb) = else_body {
                    self.out.push_str("} else {\n");
                    self.print_block_body(eb, level + 1);
                    self.ind(level);
                }
                self.out.push_str("}\n");
            }
            Stmt::While { cond, body, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "while {} {{", fmt_header_expr(cond));
                self.print_block_body(body, level + 1);
                self.ind(level);
                self.out.push_str("}\n");
            }
            Stmt::Match {
                scrutinee,
                arms,
                loc,
            } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "match {} {{", fmt_header_expr(scrutinee));
                for arm in arms {
                    self.ind(level + 1);
                    let pat = match &arm.pattern {
                        MatchPattern::Wildcard => "_".to_string(),
                        MatchPattern::Variant(v) => v.clone(),
                        MatchPattern::Int(n) => n.to_string(),
                        MatchPattern::Bool(b) => b.to_string(),
                    };
                    let _ = writeln!(self.out, "{pat} => {{");
                    self.print_block_body(&arm.body, level + 2);
                    self.ind(level + 1);
                    self.out.push_str("}\n");
                }
                self.ind(level);
                self.out.push_str("}\n");
            }
            Stmt::Select { arms, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                self.out.push_str("select {\n");
                for arm in arms {
                    self.ind(level + 1);
                    let body = match arm {
                        SelectArm::Recv {
                            channel,
                            binding,
                            body,
                            ..
                        } => {
                            let _ = writeln!(self.out, "recv {channel} -> {binding} => {{");
                            body
                        }
                        SelectArm::Wait {
                            condvar,
                            cond,
                            body,
                            ..
                        } => {
                            let _ = writeln!(
                                self.out,
                                "wait {condvar} while {} => {{",
                                fmt_header_expr(cond)
                            );
                            body
                        }
                        SelectArm::Acquire {
                            semaphore,
                            count,
                            body,
                            ..
                        } => {
                            if let Some(c) = count {
                                let _ = writeln!(self.out, "acquire {semaphore}({c}) => {{");
                            } else {
                                let _ = writeln!(self.out, "acquire {semaphore} => {{");
                            }
                            body
                        }
                        SelectArm::Default { body, .. } => {
                            self.out.push_str("default => {\n");
                            body
                        }
                    };
                    self.print_block_body(body, level + 2);
                    self.ind(level + 1);
                    self.out.push_str("}\n");
                }
                self.ind(level);
                self.out.push_str("}\n");
            }
            Stmt::Scope { tasks, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "scope {{ {} }}", tasks.join(", "));
            }
            Stmt::Join { handle, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "join {handle}");
            }
            Stmt::Await { target, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                match target {
                    AwaitTarget::Handle(h) => {
                        let _ = writeln!(self.out, "await {h}");
                    }
                    AwaitTarget::Call { func, args } => {
                        let parts: Vec<String> = args.iter().map(ToString::to_string).collect();
                        let _ = writeln!(self.out, "await {}({})", func.join("::"), parts.join(", "));
                    }
                }
            }
            Stmt::Emit { milestone, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                let _ = writeln!(self.out, "emit {milestone}");
            }
            Stmt::Return { value, loc } => {
                self.req_prefix(loc, level);
                self.ind(level);
                if let Some(v) = value {
                    let _ = writeln!(self.out, "return {v}");
                } else {
                    self.out.push_str("return\n");
                }
            }
        }
    }

    pub(super) fn print_hole_inline(&mut self, h: &HoleSpec, level: usize) {
        let _ = write!(self.out, "@hole {}({:?})", h.id, h.desc);
        if !h.effects.is_empty() {
            let effs: Vec<String> = h
                .effects
                .iter()
                .map(|e| {
                    let k = match e.kind {
                        HoleEffectKind::Reads => "reads",
                        HoleEffectKind::Writes => "writes",
                    };
                    format!("{k}({})", e.target)
                })
                .collect();
            let _ = write!(self.out, " [{}]", effs.join(", "));
        }
        if let Some(body) = &h.modeled_body {
            self.out.push_str(" {\n");
            self.print_block_body(body, level + 1);
            self.ind(level);
            self.out.push('}');
        }
        if let Some(ms) = &h.emit {
            let _ = write!(self.out, " emit {ms}");
        }
    }

    pub(super) fn print_verify(&mut self, vb: &VerifyBlock, level: usize) {
        self.req_prefix(&vb.loc, level);
        self.ind(level);
        if let Some(name) = &vb.name {
            let _ = writeln!(self.out, "verify {name} {{");
        } else {
            self.out.push_str("verify {\n");
        }
        for rule in &vb.rules {
            self.print_verify_rule(rule, level + 1);
        }
        self.ind(level);
        self.out.push_str("}\n");
    }

    fn print_verify_rule(&mut self, rule: &VerifyRule, level: usize) {
        self.req_prefix(&rule.loc, level);
        self.ind(level);
        match &rule.kind {
            VerifyRuleKind::DeadlockFree => self.out.push_str("deadlock_free\n"),
            VerifyRuleKind::Invariant { scope, expr } => {
                let id = rule.id.as_deref().unwrap_or("inv");
                if scope.is_empty() {
                    let _ = writeln!(self.out, "invariant {id}: {expr}");
                } else {
                    let _ = writeln!(self.out, "invariant {id} on {}: {expr}", fmt_scope(scope));
                }
            }
            VerifyRuleKind::Conserves { scope, expr } => {
                let id = rule.id.as_deref().unwrap_or("conserve");
                let _ = writeln!(self.out, "conserves {id} on {}: {expr}", fmt_scope(scope));
            }
            VerifyRuleKind::Bounds { scope, expr } => {
                let id = rule.id.as_deref().unwrap_or("bounds");
                let _ = writeln!(self.out, "bounds {id} on {}: {expr}", fmt_scope(scope));
            }
            VerifyRuleKind::Monotonic { scope, expr } => {
                let id = rule.id.as_deref().unwrap_or("mono");
                let _ = writeln!(self.out, "monotonic {id} on {}: {expr}", fmt_scope(scope));
            }
            VerifyRuleKind::Precedence { effect, cause } => {
                let id = rule.id.as_deref().unwrap_or("prec");
                let _ = writeln!(self.out, "precedence {id}: {effect} after {cause}");
            }
            VerifyRuleKind::Response {
                cause,
                effect,
                fairness,
            } => {
                let id = rule.id.as_deref().unwrap_or("resp");
                let _ = write!(self.out, "response {id}: {cause} ~> {effect}");
                if let Some(f) = fairness {
                    let _ = write!(self.out, " fair {}", fmt_fairness(f));
                }
                self.out.push('\n');
            }
            VerifyRuleKind::BeforeCompletion {
                witness,
                completion,
                per_invocation,
            } => {
                let id = rule.id.as_deref().unwrap_or("bc");
                let _ = write!(self.out, "before_completion {id}: {witness} before {completion}");
                if let Some(path) = per_invocation {
                    let _ = write!(self.out, " per_invocation {}", path.join("::"));
                }
                self.out.push('\n');
            }
            VerifyRuleKind::Order { steps } => {
                let id = rule.id.as_deref().unwrap_or("ord");
                let parts: Vec<String> = steps
                    .iter()
                    .map(|p| match &p.target {
                        Some(t) => format!("{}({t})", p.op),
                        None => p.op.clone(),
                    })
                    .collect();
                let _ = writeln!(self.out, "order {id}: {}", parts.join(" -> "));
            }
            VerifyRuleKind::Reachable { goals } => {
                let parts: Vec<String> = goals.iter().map(ToString::to_string).collect();
                let _ = writeln!(self.out, "reachable {}", parts.join(", "));
            }
            VerifyRuleKind::Completes { targets } => {
                let parts: Vec<String> = targets.iter().map(|t| t.join("::")).collect();
                let _ = writeln!(self.out, "completes {}", parts.join(", "));
            }
            VerifyRuleKind::Ctl { formula } => {
                let id = rule.id.as_deref().unwrap_or("ctl");
                let _ = writeln!(self.out, "ctl {id}: {}", fmt_temporal(formula));
            }
            VerifyRuleKind::Ltl { formula, fairness } => {
                let id = rule.id.as_deref().unwrap_or("ltl");
                let _ = write!(self.out, "ltl {id}: {}", fmt_temporal(formula));
                for f in fairness {
                    let _ = write!(self.out, " fair {}", fmt_fairness(f));
                }
                self.out.push('\n');
            }
        }
    }
}

fn fmt_scope(scope: &[String]) -> String {
    if scope.len() == 1 {
        scope[0].clone()
    } else {
        format!("({})", scope.join(", "))
    }
}

fn fmt_ordering(ord: MemoryOrder) -> &'static str {
    match ord {
        MemoryOrder::Relaxed => "Relaxed",
        MemoryOrder::Acquire => "Acquire",
        MemoryOrder::Release => "Release",
        MemoryOrder::AcqRel => "AcqRel",
        MemoryOrder::SeqCst => "SeqCst",
    }
}

fn fmt_fairness(f: &FairnessSpec) -> String {
    match f {
        FairnessSpec::Weak(e) => format!("weak({e})"),
        FairnessSpec::Strong { enabled, taken } => format!("strong({enabled}, {taken})"),
    }
}

pub(super) fn fmt_header_expr(expr: &concir_core::expr::CoreExpr) -> String {
    if contains_struct_lit(expr) {
        format!("({expr})")
    } else {
        expr.to_string()
    }
}

fn contains_struct_lit(expr: &concir_core::expr::CoreExpr) -> bool {
    use concir_core::expr::CoreExpr;
    match expr {
        CoreExpr::StructLit { .. } => true,
        CoreExpr::Lit(_) | CoreExpr::Ident(_) | CoreExpr::Path(_) => false,
        CoreExpr::Field { base, .. } => contains_struct_lit(base),
        CoreExpr::Unary { operand, .. } => contains_struct_lit(operand),
        CoreExpr::Binary { lhs, rhs, .. } => {
            contains_struct_lit(lhs) || contains_struct_lit(rhs)
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            contains_struct_lit(cond)
                || contains_struct_lit(then_br)
                || contains_struct_lit(else_br)
        }
        CoreExpr::Builtin { args, .. } => args.iter().any(contains_struct_lit),
    }
}

fn fmt_temporal(f: &TemporalFormula) -> String {
    match f {
        TemporalFormula::Atom(e) => fmt_header_expr(e),
        TemporalFormula::Not(x) => format!("!({})", fmt_temporal(x)),
        TemporalFormula::And(xs) => xs
            .iter()
            .map(|x| format!("({})", fmt_temporal(x)))
            .collect::<Vec<_>>()
            .join(" && "),
        TemporalFormula::Or(xs) => xs
            .iter()
            .map(|x| format!("({})", fmt_temporal(x)))
            .collect::<Vec<_>>()
            .join(" || "),
        TemporalFormula::Implies { lhs, rhs } => {
            format!("({}) -> ({})", fmt_temporal(lhs), fmt_temporal(rhs))
        }
        TemporalFormula::AG(x) => format!("AG ({})", fmt_temporal(x)),
        TemporalFormula::AF(x) => format!("AF ({})", fmt_temporal(x)),
        TemporalFormula::AX(x) => format!("AX ({})", fmt_temporal(x)),
        TemporalFormula::EG(x) => format!("EG ({})", fmt_temporal(x)),
        TemporalFormula::EF(x) => format!("EF ({})", fmt_temporal(x)),
        TemporalFormula::EX(x) => format!("EX ({})", fmt_temporal(x)),
        TemporalFormula::AU { lhs, rhs } => {
            format!("A[{} U {}]", fmt_temporal(lhs), fmt_temporal(rhs))
        }
        TemporalFormula::EU { lhs, rhs } => {
            format!("E[{} U {}]", fmt_temporal(lhs), fmt_temporal(rhs))
        }
        TemporalFormula::G(x) => format!("G ({})", fmt_temporal(x)),
        TemporalFormula::F(x) => format!("F ({})", fmt_temporal(x)),
        TemporalFormula::X(x) => format!("X ({})", fmt_temporal(x)),
        TemporalFormula::U { lhs, rhs } => {
            format!("({}) U ({})", fmt_temporal(lhs), fmt_temporal(rhs))
        }
        TemporalFormula::W { lhs, rhs } => {
            format!("({}) W ({})", fmt_temporal(lhs), fmt_temporal(rhs))
        }
    }
}
