//! Parser for `verify` blocks, obligation rules, fairness specs, and CTL/LTL formulas.

use concir_core::loc::Location;
use concir_dialects::spec::{
    ActionPattern, FairnessSpec, TemporalFormula, VerifyBlock, VerifyRule, VerifyRuleKind,
};

use crate::lexer::TokenKind;

use super::{ParseResult, Parser};

impl Parser {
    pub(crate) fn parse_verify_block(&mut self, req: Location) -> ParseResult<VerifyBlock> {
        let start = self.expect_kw("verify")?;
        let name = if matches!(self.cur().kind, TokenKind::Ident(_)) {
            Some(self.expect_ident("verify block name")?.0)
        } else {
            None
        };
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut rules = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            rules.push(self.parse_verify_rule()?);
            self.eat(&TokenKind::Semi);
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(VerifyBlock {
            name,
            rules,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    fn parse_scope_list(&mut self) -> ParseResult<Vec<String>> {
        if self.eat(&TokenKind::LParen) {
            let mut scope = Vec::new();
            while !self.check(&TokenKind::RParen) && !self.is_eof() {
                scope.push(self.parse_path()?.0.join("::"));
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "')'")?;
            Ok(scope)
        } else {
            Ok(vec![self.parse_path()?.0.join("::")])
        }
    }

    fn parse_verify_rule(&mut self) -> ParseResult<VerifyRule> {
        let req = self.parse_req_tags()?;
        let (kw, start) = self.expect_ident("verify rule keyword")?;
        let (id, kind) = match kw.as_str() {
            "deadlock_free" => (None, VerifyRuleKind::DeadlockFree),
            "invariant" => {
                let (id, _) = self.expect_ident("invariant name")?;
                let scope = if self.eat_kw("on") {
                    self.parse_scope_list()?
                } else {
                    Vec::new()
                };
                self.expect(&TokenKind::Colon, "':'")?;
                let expr = self.parse_expr(true)?;
                (Some(id), VerifyRuleKind::Invariant { scope, expr })
            }
            "conserves" => {
                let (id, _) = self.expect_ident("conservation rule name")?;
                self.expect_kw("on")?;
                let scope = self.parse_scope_list()?;
                self.expect(&TokenKind::Colon, "':'")?;
                let expr = self.parse_expr(true)?;
                (Some(id), VerifyRuleKind::Conserves { scope, expr })
            }
            "bounds" => {
                let (id, _) = self.expect_ident("bounds rule name")?;
                self.expect_kw("on")?;
                let scope = self.parse_scope_list()?;
                self.expect(&TokenKind::Colon, "':'")?;
                let expr = self.parse_expr(true)?;
                (Some(id), VerifyRuleKind::Bounds { scope, expr })
            }
            "monotonic" => {
                let (id, _) = self.expect_ident("monotonic rule name")?;
                self.expect_kw("on")?;
                let scope = self.parse_scope_list()?;
                self.expect(&TokenKind::Colon, "':'")?;
                let expr = self.parse_expr(true)?;
                (Some(id), VerifyRuleKind::Monotonic { scope, expr })
            }
            "precedence" => {
                let (id, _) = self.expect_ident("precedence rule name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let effect = self.parse_expr(true)?;
                self.expect_kw("after")?;
                let cause = self.parse_expr(true)?;
                (Some(id), VerifyRuleKind::Precedence { effect, cause })
            }
            "response" => {
                let (id, _) = self.expect_ident("response rule name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let cause = self.parse_expr(true)?;
                self.expect(&TokenKind::TildeArrow, "'~>'")?;
                let effect = self.parse_expr(true)?;
                let fairness = if self.eat_kw("fair") {
                    Some(self.parse_fairness()?)
                } else {
                    None
                };
                (
                    Some(id),
                    VerifyRuleKind::Response {
                        cause,
                        effect,
                        fairness,
                    },
                )
            }
            "before_completion" => {
                let (id, _) = self.expect_ident("before_completion rule name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let witness = self.parse_expr(true)?;
                self.expect_kw("before")?;
                let completion = self.parse_expr(true)?;
                let per_invocation = if self.eat_kw("per_invocation") {
                    Some(self.parse_path()?.0)
                } else {
                    None
                };
                (
                    Some(id),
                    VerifyRuleKind::BeforeCompletion {
                        witness,
                        completion,
                        per_invocation,
                    },
                )
            }
            "order" => {
                let (id, _) = self.expect_ident("order rule name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let mut steps = vec![self.parse_action_pattern()?];
                while self.eat(&TokenKind::Arrow) {
                    steps.push(self.parse_action_pattern()?);
                }
                (Some(id), VerifyRuleKind::Order { steps })
            }
            "reachable" => {
                let mut goals = vec![self.parse_expr(true)?];
                while self.eat(&TokenKind::Comma) {
                    goals.push(self.parse_expr(true)?);
                }
                (None, VerifyRuleKind::Reachable { goals })
            }
            "completes" => {
                let mut targets = vec![self.parse_path()?.0];
                while self.eat(&TokenKind::Comma) {
                    targets.push(self.parse_path()?.0);
                }
                (None, VerifyRuleKind::Completes { targets })
            }
            "ctl" => {
                let (id, _) = self.expect_ident("ctl formula name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let formula = self.parse_temporal()?;
                (Some(id), VerifyRuleKind::Ctl { formula })
            }
            "ltl" => {
                let (id, _) = self.expect_ident("ltl formula name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let formula = self.parse_temporal()?;
                let mut fairness = Vec::new();
                while self.eat_kw("fair") {
                    fairness.push(self.parse_fairness()?);
                }
                (Some(id), VerifyRuleKind::Ltl { formula, fairness })
            }
            other => {
                return Err(Box::new(
                    self.error_here(format!("unknown verify rule '{other}'"))
                        .with_hint(
                            "expected `deadlock_free`, `invariant`, `conserves`, `bounds`, `monotonic`, `precedence`, `response`, `before_completion`, `order`, `reachable`, `completes`, `ctl`, or `ltl`",
                        ),
                ));
            }
        };
        Ok(VerifyRule {
            id,
            kind,
            non_vacuous: true,
            loc: self.loc_with_req(req, start),
        })
    }

    fn parse_action_pattern(&mut self) -> ParseResult<ActionPattern> {
        let (op, _) = self.expect_ident("action op name")?;
        let target = if self.eat(&TokenKind::LParen) {
            let (segs, _) = self.parse_path()?;
            self.expect(&TokenKind::RParen, "')'")?;
            Some(segs.join("::"))
        } else {
            None
        };
        Ok(ActionPattern { op, target })
    }

    fn parse_fairness(&mut self) -> ParseResult<FairnessSpec> {
        if self.eat_kw("weak") {
            self.expect(&TokenKind::LParen, "'('")?;
            let expr = self.parse_expr(true)?;
            self.expect(&TokenKind::RParen, "')'")?;
            Ok(FairnessSpec::Weak(expr))
        } else if self.eat_kw("strong") {
            self.expect(&TokenKind::LParen, "'('")?;
            let enabled = self.parse_expr(true)?;
            self.expect(&TokenKind::Comma, "','")?;
            let taken = self.parse_expr(true)?;
            self.expect(&TokenKind::RParen, "')'")?;
            Ok(FairnessSpec::Strong { enabled, taken })
        } else {
            Err(self.error_here("expected `weak(expr)` or `strong(enabled, taken)` after `fair`"))
        }
    }

    fn parse_temporal(&mut self) -> ParseResult<TemporalFormula> {
        self.parse_temporal_implies(true)
    }

    fn parse_temporal_implies(&mut self, allow_bare_until: bool) -> ParseResult<TemporalFormula> {
        let lhs = self.parse_temporal_or(allow_bare_until)?;
        if self.eat(&TokenKind::Arrow) {
            let rhs = self.parse_temporal_implies(allow_bare_until)?;
            return Ok(TemporalFormula::Implies {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            });
        }
        Ok(lhs)
    }

    fn parse_temporal_or(&mut self, allow_bare_until: bool) -> ParseResult<TemporalFormula> {
        let mut args = vec![self.parse_temporal_and(allow_bare_until)?];
        while self.eat(&TokenKind::OrOr) {
            args.push(self.parse_temporal_and(allow_bare_until)?);
        }
        if args.len() == 1 {
            Ok(args.pop().expect("len 1"))
        } else {
            Ok(TemporalFormula::Or(args))
        }
    }

    fn parse_temporal_and(&mut self, allow_bare_until: bool) -> ParseResult<TemporalFormula> {
        let mut args = vec![self.parse_temporal_until(allow_bare_until)?];
        while self.eat(&TokenKind::AndAnd) {
            args.push(self.parse_temporal_until(allow_bare_until)?);
        }
        if args.len() == 1 {
            Ok(args.pop().expect("len 1"))
        } else {
            Ok(TemporalFormula::And(args))
        }
    }

    fn parse_temporal_until(&mut self, allow_bare_until: bool) -> ParseResult<TemporalFormula> {
        let lhs = self.parse_temporal_unary()?;
        if allow_bare_until && self.eat_kw("U") {
            let rhs = self.parse_temporal_unary()?;
            Ok(TemporalFormula::U {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        } else if allow_bare_until && self.eat_kw("W") {
            let rhs = self.parse_temporal_unary()?;
            Ok(TemporalFormula::W {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        } else {
            Ok(lhs)
        }
    }

    fn parse_temporal_unary(&mut self) -> ParseResult<TemporalFormula> {
        if self.eat(&TokenKind::Bang) {
            return Ok(TemporalFormula::Not(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("AG") {
            return Ok(TemporalFormula::AG(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("AF") {
            return Ok(TemporalFormula::AF(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("AX") {
            return Ok(TemporalFormula::AX(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("EG") {
            return Ok(TemporalFormula::EG(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("EF") {
            return Ok(TemporalFormula::EF(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("EX") {
            return Ok(TemporalFormula::EX(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("G") {
            return Ok(TemporalFormula::G(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("F") {
            return Ok(TemporalFormula::F(Box::new(self.parse_temporal_unary()?)));
        }
        if self.eat_kw("X") {
            return Ok(TemporalFormula::X(Box::new(self.parse_temporal_unary()?)));
        }
        if self.check_kw("A") && matches!(self.peek(1).kind, TokenKind::LBracket) {
            self.bump();
            self.bump();
            let lhs = self.parse_temporal_implies(false)?;
            self.expect_kw("U")?;
            let rhs = self.parse_temporal_implies(true)?;
            self.expect(&TokenKind::RBracket, "']'")?;
            return Ok(TemporalFormula::AU {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            });
        }
        if self.check_kw("E") && matches!(self.peek(1).kind, TokenKind::LBracket) {
            self.bump();
            self.bump();
            let lhs = self.parse_temporal_implies(false)?;
            self.expect_kw("U")?;
            let rhs = self.parse_temporal_implies(true)?;
            self.expect(&TokenKind::RBracket, "']'")?;
            return Ok(TemporalFormula::EU {
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            });
        }
        if self.check(&TokenKind::LParen) {
            let save = self.pos;
            self.bump();
            if let Ok(inner) = self.parse_temporal()
                && self.eat(&TokenKind::RParen)
                && !matches!(
                    self.cur().kind,
                    TokenKind::EqEq
                        | TokenKind::NotEq
                        | TokenKind::Lt
                        | TokenKind::Le
                        | TokenKind::Gt
                        | TokenKind::Ge
                        | TokenKind::Plus
                        | TokenKind::Minus
                        | TokenKind::Star
                        | TokenKind::Slash
                        | TokenKind::Percent
                        | TokenKind::Dot
                )
            {
                return Ok(inner);
            }
            self.pos = save;
            return Ok(TemporalFormula::Atom(self.parse_cmp(false)?));
        }
        Ok(TemporalFormula::Atom(self.parse_cmp(false)?))
    }
}
