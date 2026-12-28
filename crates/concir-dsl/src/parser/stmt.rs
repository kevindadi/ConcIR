//! Statement, block, `@hole`, `match`, and `select` parsing for `.cir`.

use concir_core::expr::CoreExpr;
use concir_core::loc::Location;
use concir_core::verdict::Diagnostic;
use concir_dialects::conc::{
    AwaitTarget, Block, HoleEffect, HoleEffectKind, HoleSpec, LetInit, LockMode, MatchArm,
    MatchPattern, MemoryOrder, SelectArm, Stmt,
};

use crate::lexer::TokenKind;

use super::{ParseResult, Parser};

impl Parser {
    pub(crate) fn parse_block(&mut self) -> ParseResult<Block> {
        let start = self.expect(&TokenKind::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            stmts.push(self.parse_stmt()?);
            self.eat(&TokenKind::Semi);
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Block {
            stmts,
            loc: Location::DslSpan(start.merge(end)),
        })
    }

    fn parse_stmt(&mut self) -> ParseResult<Stmt> {
        let req = self.parse_req_tags()?;
        if matches!(&self.cur().kind, TokenKind::Attr(a) if a == "hole") {
            return Ok(Stmt::Hole(self.parse_hole(req)?));
        }
        if self.check_kw("lock") || self.check_kw("read") || self.check_kw("write") {
            let (kw, start) = self.expect_ident("lock mode")?;
            let mode = match kw.as_str() {
                "lock" => LockMode::Mutex,
                "read" => LockMode::RwRead,
                _ => LockMode::RwWrite,
            };
            let guard = if matches!(self.cur().kind, TokenKind::Ident(_))
                && matches!(self.peek(1).kind, TokenKind::Eq)
            {
                let (g, _) = self.expect_ident("guard name")?;
                self.expect(&TokenKind::Eq, "'='")?;
                Some(g)
            } else {
                None
            };
            let (resource, _) = self.parse_path()?;
            let body = self.parse_block()?;
            let end = body.loc.primary_dsl_span().unwrap_or(start);
            return Ok(Stmt::Lock {
                mode,
                guard,
                resource,
                body,
                loc: self.loc_with_req(req, start.merge(end)),
            });
        }
        if self.eat_kw("unlock") {
            let (guard, span) = self.expect_ident("guard name")?;
            return Ok(Stmt::Unlock {
                guard,
                loc: self.loc_with_req(req, span),
            });
        }
        if self.eat_kw("wait") {
            let (condvar, start) = self.expect_ident("condvar name")?;
            self.expect_kw("while")?;
            let cond = self.parse_expr(false)?;
            let body = if self.check(&TokenKind::LBrace) {
                Some(self.parse_block()?)
            } else {
                None
            };
            return Ok(Stmt::WaitWhile {
                condvar,
                cond,
                body,
                loc: self.loc_with_req(req, start),
            });
        }
        if self.check_kw("notify") || self.check_kw("notify_all") {
            let (kw, start) = self.expect_ident("notify")?;
            let (condvar, end) = self.expect_ident("condvar name")?;
            return Ok(Stmt::Notify {
                condvar,
                all: kw == "notify_all",
                loc: self.loc_with_req(req, start.merge(end)),
            });
        }
        if self.check_kw("acquire") || self.check_kw("release") {
            let (kw, start) = self.expect_ident("semaphore op")?;
            let (resource, mut end) = self.expect_ident("semaphore name")?;
            let count = if self.eat(&TokenKind::LParen) {
                let (c, _) = self.expect_int("permit count")?;
                end = self.expect(&TokenKind::RParen, "')'")?;
                Some(u32::try_from(c).map_err(|_| self.error_here("permit count must be >= 0"))?)
            } else {
                None
            };
            return Ok(Stmt::SemOp {
                resource,
                acquire: kw == "acquire",
                count,
                loc: self.loc_with_req(req, start.merge(end)),
            });
        }
        if self.eat_kw("send") {
            let (channel, start) = self.expect_ident("channel name")?;
            self.expect(&TokenKind::LParen, "'('")?;
            let value = self.parse_expr(true)?;
            let end = self.expect(&TokenKind::RParen, "')'")?;
            return Ok(Stmt::Send {
                channel,
                value,
                loc: self.loc_with_req(req, start.merge(end)),
            });
        }
        if self.eat_kw("let") {
            let is_mut = self.eat_kw("mut");
            let (name, start) = self.expect_ident("binding name")?;
            let ty = if self.eat(&TokenKind::Colon) {
                Some(self.parse_type_expr()?.0)
            } else {
                None
            };
            self.expect(&TokenKind::Eq, "'='")?;
            let init = self.parse_let_init()?;
            return Ok(Stmt::Let {
                is_mut,
                name,
                ty,
                init,
                loc: self.loc_with_req(req, start),
            });
        }
        if self.check_kw("if") {
            return self.parse_if_stmt(req);
        }
        if self.eat_kw("while") {
            let start = self.cur_span();
            let cond = self.parse_expr(false)?;
            let body = self.parse_block()?;
            return Ok(Stmt::While {
                cond,
                body,
                loc: self.loc_with_req(req, start),
            });
        }
        if self.eat_kw("match") {
            return self.parse_match_stmt(req);
        }
        if self.eat_kw("select") {
            return self.parse_select_stmt(req);
        }
        if self.eat_kw("scope") {
            let start = self.expect(&TokenKind::LBrace, "'{'")?;
            let mut tasks = Vec::new();
            while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                tasks.push(self.expect_ident("task name")?.0);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let end = self.expect(&TokenKind::RBrace, "'}'")?;
            return Ok(Stmt::Scope {
                tasks,
                loc: self.loc_with_req(req, start.merge(end)),
            });
        }
        if self.eat_kw("join") {
            let (handle, span) = self.expect_ident("task handle")?;
            return Ok(Stmt::Join {
                handle,
                loc: self.loc_with_req(req, span),
            });
        }
        if self.eat_kw("await") {
            let (segs, span) = self.parse_path()?;
            let target = if self.eat(&TokenKind::LParen) {
                let args = self.parse_call_args()?;
                AwaitTarget::Call { func: segs, args }
            } else {
                AwaitTarget::Handle(segs.join("::"))
            };
            return Ok(Stmt::Await {
                target,
                loc: self.loc_with_req(req, span),
            });
        }
        if self.eat_kw("emit") {
            let (milestone, span) = self.expect_ident("milestone name")?;
            return Ok(Stmt::Emit {
                milestone,
                loc: self.loc_with_req(req, span),
            });
        }
        if self.check_kw("return") {
            let span = self.bump().span;
            let same_line = self.cur().span.line == span.end_line;
            let has_value = same_line
                && !matches!(
                    self.cur().kind,
                    TokenKind::RBrace | TokenKind::Semi | TokenKind::Eof
                )
                && (!self.is_stmt_start() || self.check_kw("if"));
            let value = if has_value {
                Some(self.parse_expr(true)?)
            } else {
                None
            };
            return Ok(Stmt::Return {
                value,
                loc: self.loc_with_req(req, span),
            });
        }

        // Assignment, atomic store, or call statement.
        let (segs, start) = self.parse_path()?;
        let mut lhs = if segs.len() == 1 {
            CoreExpr::Ident(segs[0].clone())
        } else {
            CoreExpr::Path(segs)
        };
        while self.eat(&TokenKind::Dot) {
            let (field, _) = self.expect_ident("field or method name")?;
            lhs = CoreExpr::Field {
                base: Box::new(lhs),
                field,
            };
        }
        if self.eat(&TokenKind::LParen) {
            let mut args = self.parse_call_args()?;
            if let CoreExpr::Field { base, field } = &lhs
                && field == "store"
                && (args.len() == 1 || args.len() == 2)
                && let Some(resource) = base.as_dotted_or_path_name()
            {
                let ordering = if args.len() == 2 {
                    Some(parse_ordering_expr(&args.pop().expect("len 2"))?)
                } else {
                    None
                };
                let value = args.pop().expect("len >= 1");
                return Ok(Stmt::AtomicStore {
                    resource,
                    value,
                    ordering,
                    loc: self.loc_with_req(req, start),
                });
            }
            let func = match lhs {
                CoreExpr::Ident(n) => vec![n],
                CoreExpr::Path(segs) => segs,
                other => {
                    return Err(
                        self.error_here(format!("cannot call non-function target '{other}'"))
                    );
                }
            };
            return Ok(Stmt::CallStmt {
                func,
                args,
                loc: self.loc_with_req(req, start),
            });
        }
        self.expect(&TokenKind::Eq, "'='")?;
        let value = self.parse_expr(true)?;
        Ok(Stmt::Assign {
            target: lhs,
            value,
            loc: self.loc_with_req(req, start),
        })
    }

    fn is_stmt_start(&self) -> bool {
        if matches!(&self.cur().kind, TokenKind::Attr(a) if a == "req" || a == "hole") {
            return true;
        }
        matches!(
            &self.cur().kind,
            TokenKind::Ident(s)
                if matches!(
                    s.as_str(),
                    "lock"
                        | "read"
                        | "write"
                        | "unlock"
                        | "wait"
                        | "notify"
                        | "notify_all"
                        | "acquire"
                        | "release"
                        | "send"
                        | "let"
                        | "if"
                        | "while"
                        | "match"
                        | "select"
                        | "scope"
                        | "join"
                        | "await"
                        | "emit"
                        | "return"
                )
        )
    }

    fn parse_let_init(&mut self) -> ParseResult<LetInit> {
        if self.eat_kw("recv") {
            let (channel, _) = self.expect_ident("channel name")?;
            return Ok(LetInit::Recv { channel });
        }
        if self.eat_kw("spawn") {
            let (func, _) = self.parse_path()?;
            let args = if self.eat(&TokenKind::LParen) {
                self.parse_call_args()?
            } else {
                Vec::new()
            };
            return Ok(LetInit::Spawn { func, args });
        }
        // Scan ahead past `Ident (:: Ident)*` to support qualified calls and atomic ops.
        let path_end = if matches!(self.cur().kind, TokenKind::Ident(_)) {
            let mut off = 1usize;
            while matches!(self.peek(off).kind, TokenKind::ColonColon)
                && matches!(self.peek(off + 1).kind, TokenKind::Ident(_))
            {
                off += 2;
            }
            Some(off)
        } else {
            None
        };
        if let Some(off) = path_end
            && matches!(self.peek(off).kind, TokenKind::LParen)
        {
            let is_builtin = off == 1
                && matches!(
                    &self.cur().kind,
                    TokenKind::Ident(name)
                        if matches!(
                            name.as_str(),
                            "pre"
                                | "done"
                                | "held"
                                | "emitted"
                                | "len"
                                | "checked_add"
                                | "checked_sub"
                                | "saturating_add"
                                | "saturating_sub"
                        )
                );
            if !is_builtin {
                let (func, _) = self.parse_path()?;
                self.expect(&TokenKind::LParen, "'('")?;
                let args = self.parse_call_args()?;
                return Ok(LetInit::Call { func, args });
            }
        }
        if let Some(off) = path_end
            && matches!(self.peek(off).kind, TokenKind::Dot)
            && matches!(&self.peek(off + 1).kind, TokenKind::Ident(m) if m == "load" || m == "cas")
            && matches!(self.peek(off + 2).kind, TokenKind::LParen)
        {
            let (segs, _) = self.parse_path()?;
            let resource = segs.join("::");
            self.bump(); // '.'
            let (method, _) = self.expect_ident("atomic method")?;
            self.expect(&TokenKind::LParen, "'('")?;
            let mut args = self.parse_call_args()?;
            if method == "load" {
                if args.len() > 1 {
                    return Err(self.error_here("atomic.load expects 0 or 1 arguments"));
                }
                let ordering = if let Some(last) = args.pop() {
                    Some(parse_ordering_expr(&last)?)
                } else {
                    None
                };
                return Ok(LetInit::AtomicLoad { resource, ordering });
            }
            if args.len() != 2 && args.len() != 3 {
                return Err(self.error_here("atomic.cas expects 2 or 3 arguments"));
            }
            let ordering = if args.len() == 3 {
                Some(parse_ordering_expr(&args.pop().expect("len 3"))?)
            } else {
                None
            };
            let desired = args.pop().expect("len >= 2");
            let expected = args.pop().expect("len >= 1");
            return Ok(LetInit::AtomicCas {
                resource,
                expected,
                desired,
                ordering,
            });
        }
        Ok(LetInit::Expr(self.parse_expr(true)?))
    }

    pub(crate) fn parse_hole(&mut self, req: Location) -> ParseResult<HoleSpec> {
        let start = match self.cur().kind.clone() {
            TokenKind::Attr(a) if a == "hole" => self.bump().span,
            _ => return Err(self.error_here("expected '@hole'")),
        };
        let (id, _) = self.expect_ident("hole id")?;
        self.expect(&TokenKind::LParen, "'('")?;
        let (desc, _) = self.expect_str("hole description string")?;
        let mut end = self.expect(&TokenKind::RParen, "')'")?;

        let mut effects = Vec::new();
        if self.eat(&TokenKind::LBracket) {
            while !self.check(&TokenKind::RBracket) && !self.is_eof() {
                let (ekind, _) = self.expect_ident("effect kind (reads/writes)")?;
                let kind = match ekind.as_str() {
                    "reads" => HoleEffectKind::Reads,
                    "writes" => HoleEffectKind::Writes,
                    other => {
                        return Err(self.error_here(format!(
                            "unknown hole effect '{other}', expected 'reads' or 'writes'"
                        )));
                    }
                };
                self.expect(&TokenKind::LParen, "'('")?;
                let target = self.parse_expr(true)?;
                self.expect(&TokenKind::RParen, "')'")?;
                effects.push(HoleEffect { kind, target });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            end = self.expect(&TokenKind::RBracket, "']'")?;
        }

        let modeled_body = if self.check(&TokenKind::LBrace) {
            let b = self.parse_block()?;
            end = b.loc.primary_dsl_span().unwrap_or(end);
            Some(b)
        } else {
            None
        };

        let emit = if self.check_kw("emit") && self.cur().span.line == end.end_line {
            self.bump();
            let (ms, ms_span) = self.expect_ident("milestone name")?;
            end = ms_span;
            Some(ms)
        } else {
            None
        };

        Ok(HoleSpec {
            id,
            desc,
            effects,
            modeled_body,
            emit,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    fn parse_if_stmt(&mut self, req: Location) -> ParseResult<Stmt> {
        let start = self.expect_kw("if")?;
        let cond = self.parse_expr(false)?;
        let then_body = self.parse_block()?;
        let else_body = if self.eat_kw("else") {
            if self.check_kw("if") {
                let nested = self.parse_if_stmt(Location::Unknown)?;
                let loc = match &nested {
                    Stmt::If { loc, .. } => loc.clone(),
                    _ => Location::Unknown,
                };
                Some(Block {
                    stmts: vec![nested],
                    loc,
                })
            } else {
                Some(self.parse_block()?)
            }
        } else {
            None
        };
        Ok(Stmt::If {
            cond,
            then_body,
            else_body,
            loc: self.loc_with_req(req, start),
        })
    }

    fn parse_match_stmt(&mut self, req: Location) -> ParseResult<Stmt> {
        let start = self.cur_span();
        let scrutinee = self.parse_expr(false)?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut arms = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let arm_start = self.cur_span();
            let pattern = if self.eat_kw("_") {
                MatchPattern::Wildcard
            } else if self.eat_kw("true") {
                MatchPattern::Bool(true)
            } else if self.eat_kw("false") {
                MatchPattern::Bool(false)
            } else if matches!(self.cur().kind, TokenKind::Int(_) | TokenKind::Minus) {
                MatchPattern::Int(self.expect_int("match int pattern")?.0)
            } else {
                MatchPattern::Variant(self.expect_ident("match variant pattern")?.0)
            };
            self.expect(&TokenKind::FatArrow, "'=>'")?;
            let body = if self.check(&TokenKind::LBrace) {
                self.parse_block()?
            } else {
                let s = self.parse_stmt()?;
                Block {
                    stmts: vec![s],
                    loc: Location::DslSpan(arm_start),
                }
            };
            arms.push(MatchArm {
                pattern,
                body,
                loc: Location::DslSpan(arm_start),
            });
            self.eat(&TokenKind::Comma);
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Stmt::Match {
            scrutinee,
            arms,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    fn parse_select_stmt(&mut self, req: Location) -> ParseResult<Stmt> {
        let start = self.cur_span();
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut arms = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let arm_start = self.cur_span();
            if self.eat_kw("recv") {
                let (channel, _) = self.expect_ident("channel name")?;
                self.expect(&TokenKind::Arrow, "'->'")?;
                let (binding, _) = self.expect_ident("binding name")?;
                self.expect(&TokenKind::FatArrow, "'=>'")?;
                let body = self.parse_arm_body(arm_start)?;
                arms.push(SelectArm::Recv {
                    channel,
                    binding,
                    body,
                    loc: Location::DslSpan(arm_start),
                });
            } else if self.eat_kw("wait") {
                let (condvar, _) = self.expect_ident("condvar name")?;
                self.expect_kw("while")?;
                let cond = self.parse_expr(false)?;
                self.expect(&TokenKind::FatArrow, "'=>'")?;
                let body = self.parse_arm_body(arm_start)?;
                arms.push(SelectArm::Wait {
                    condvar,
                    cond,
                    body,
                    loc: Location::DslSpan(arm_start),
                });
            } else if self.eat_kw("acquire") {
                let (semaphore, _) = self.expect_ident("semaphore name")?;
                let count = if self.eat(&TokenKind::LParen) {
                    let (c, _) = self.expect_int("permit count")?;
                    self.expect(&TokenKind::RParen, "')'")?;
                    Some(u32::try_from(c).map_err(|_| self.error_here("permit count must be >= 0"))?)
                } else {
                    None
                };
                self.expect(&TokenKind::FatArrow, "'=>'")?;
                let body = self.parse_arm_body(arm_start)?;
                arms.push(SelectArm::Acquire {
                    semaphore,
                    count,
                    body,
                    loc: Location::DslSpan(arm_start),
                });
            } else if self.eat_kw("default") {
                self.expect(&TokenKind::FatArrow, "'=>'")?;
                let body = self.parse_arm_body(arm_start)?;
                arms.push(SelectArm::Default {
                    body,
                    loc: Location::DslSpan(arm_start),
                });
            } else {
                return Err(self
                    .error_here("expected select arm (`recv`, `wait`, `acquire`, or `default`)"));
            }
            self.eat(&TokenKind::Comma);
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(Stmt::Select {
            arms,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    fn parse_arm_body(&mut self, fallback: concir_core::loc::Span) -> ParseResult<Block> {
        if self.check(&TokenKind::LBrace) {
            self.parse_block()
        } else {
            let s = self.parse_stmt()?;
            Ok(Block {
                stmts: vec![s],
                loc: Location::DslSpan(fallback),
            })
        }
    }
}

fn parse_ordering_expr(expr: &CoreExpr) -> ParseResult<MemoryOrder> {
    let Some(name) = expr.as_dotted_or_path_name() else {
        return Err(Box::new(Diagnostic::error(
            "P002",
            "atomic memory ordering must be an identifier (Relaxed/Acquire/Release/AcqRel/SeqCst)",
            Location::Unknown,
        )));
    };
    match name.as_str() {
        "Relaxed" | "relaxed" => Ok(MemoryOrder::Relaxed),
        "Acquire" | "acquire" => Ok(MemoryOrder::Acquire),
        "Release" | "release" => Ok(MemoryOrder::Release),
        "AcqRel" | "acq_rel" => Ok(MemoryOrder::AcqRel),
        "SeqCst" | "seq_cst" => Ok(MemoryOrder::SeqCst),
        other => Err(Box::new(Diagnostic::error(
            "P002",
            format!("unknown memory ordering '{other}'"),
            Location::Unknown,
        ))),
    }
}
