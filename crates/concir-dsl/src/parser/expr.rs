//! Expression parsing inside `.cir` (`CoreExpr` with header-safe `allow_struct_lit`).

use concir_core::expr::{BinaryOp, BuiltinFn, CoreExpr, Literal, UnaryOp};

use crate::lexer::TokenKind;

use super::{ParseResult, Parser};

impl Parser {
    pub(crate) fn parse_expr(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        self.parse_or(allow_struct_lit)
    }

    fn parse_or(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        let mut lhs = self.parse_and(allow_struct_lit)?;
        while self.eat(&TokenKind::OrOr) {
            let rhs = self.parse_and(allow_struct_lit)?;
            lhs = CoreExpr::Binary {
                op: BinaryOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        let mut lhs = self.parse_cmp(allow_struct_lit)?;
        while self.eat(&TokenKind::AndAnd) {
            let rhs = self.parse_cmp(allow_struct_lit)?;
            lhs = CoreExpr::Binary {
                op: BinaryOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    pub(super) fn parse_cmp(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        let lhs = self.parse_add(allow_struct_lit)?;
        let op = match self.cur().kind {
            TokenKind::EqEq => BinaryOp::Eq,
            TokenKind::NotEq => BinaryOp::Ne,
            TokenKind::Lt => BinaryOp::Lt,
            TokenKind::Le => BinaryOp::Le,
            TokenKind::Gt => BinaryOp::Gt,
            TokenKind::Ge => BinaryOp::Ge,
            _ => return Ok(lhs),
        };
        self.bump();
        let rhs = self.parse_add(allow_struct_lit)?;
        if matches!(
            self.cur().kind,
            TokenKind::EqEq
                | TokenKind::NotEq
                | TokenKind::Lt
                | TokenKind::Le
                | TokenKind::Gt
                | TokenKind::Ge
        ) {
            return Err(Box::new(
                self.error_here("chained comparisons are not allowed")
                    .with_hint("split into `a <= x && x <= b`"),
            ));
        }
        Ok(CoreExpr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        })
    }

    fn parse_add(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        let mut lhs = self.parse_mul(allow_struct_lit)?;
        loop {
            let op = match self.cur().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_mul(allow_struct_lit)?;
            lhs = CoreExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        let mut lhs = self.parse_unary(allow_struct_lit)?;
        loop {
            let op = match self.cur().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Mod,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_unary(allow_struct_lit)?;
            lhs = CoreExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        if self.eat(&TokenKind::Bang) {
            let operand = self.parse_unary(allow_struct_lit)?;
            return Ok(CoreExpr::Unary {
                op: UnaryOp::Not,
                operand: Box::new(operand),
            });
        }
        if self.eat(&TokenKind::Minus) {
            let operand = self.parse_unary(allow_struct_lit)?;
            return Ok(CoreExpr::Unary {
                op: UnaryOp::Neg,
                operand: Box::new(operand),
            });
        }
        self.parse_postfix(allow_struct_lit)
    }

    fn parse_postfix(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        let mut expr = self.parse_primary(allow_struct_lit)?;
        while self.eat(&TokenKind::Dot) {
            let (field, _) = self.expect_ident("field name")?;
            expr = CoreExpr::Field {
                base: Box::new(expr),
                field,
            };
        }
        Ok(expr)
    }

    fn parse_primary(&mut self, allow_struct_lit: bool) -> ParseResult<CoreExpr> {
        if self.eat(&TokenKind::LParen) {
            let inner = self.parse_expr(true)?;
            self.expect(&TokenKind::RParen, "')'")?;
            return Ok(inner);
        }
        if allow_struct_lit && self.check(&TokenKind::LBrace) {
            return self.parse_struct_lit();
        }
        if self.eat_kw("if") {
            let cond = self.parse_expr(false)?;
            self.expect(&TokenKind::LBrace, "'{'")?;
            let then_br = self.parse_expr(true)?;
            self.expect(&TokenKind::RBrace, "'}'")?;
            self.expect_kw("else")?;
            self.expect(&TokenKind::LBrace, "'{'")?;
            let else_br = self.parse_expr(true)?;
            self.expect(&TokenKind::RBrace, "'}'")?;
            return Ok(CoreExpr::If {
                cond: Box::new(cond),
                then_br: Box::new(then_br),
                else_br: Box::new(else_br),
            });
        }
        if self.eat_kw("true") {
            return Ok(CoreExpr::Lit(Literal::Bool(true)));
        }
        if self.eat_kw("false") {
            return Ok(CoreExpr::Lit(Literal::Bool(false)));
        }
        match self.cur().kind.clone() {
            TokenKind::Int(n) => {
                self.bump();
                Ok(CoreExpr::Lit(Literal::Int(n)))
            }
            TokenKind::Str(s) => {
                self.bump();
                Ok(CoreExpr::Lit(Literal::Str(s)))
            }
            TokenKind::Ident(_) => {
                let (segs, _) = self.parse_path()?;
                if segs.len() > 1 {
                    return Ok(CoreExpr::Path(segs));
                }
                let name = segs.into_iter().next().expect("non-empty path");
                if self.eat(&TokenKind::LParen) {
                    let args = self.parse_call_args()?;
                    return self.build_expr_call(&name, args);
                }
                Ok(CoreExpr::Ident(name))
            }
            other => Err(self.error_here(format!("expected expression, found {other:?}"))),
        }
    }

    pub(crate) fn parse_call_args(&mut self) -> ParseResult<Vec<CoreExpr>> {
        let mut args = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.is_eof() {
            args.push(self.parse_expr(true)?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        Ok(args)
    }

    fn build_expr_call(
        &self,
        name: &str,
        mut args: Vec<CoreExpr>,
    ) -> ParseResult<CoreExpr> {
        let make_bin = |op: BinaryOp, a: &mut Vec<CoreExpr>| -> ParseResult<CoreExpr> {
            if a.len() != 2 {
                return Err(self.error_here(format!("'{name}' expects exactly 2 arguments")));
            }
            let rhs = a.pop().expect("len checked");
            let lhs = a.pop().expect("len checked");
            Ok(CoreExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        };
        let make_builtin = |func: BuiltinFn, a: Vec<CoreExpr>| -> ParseResult<CoreExpr> {
            if a.len() != 1 {
                return Err(self.error_here(format!("'{name}' expects exactly 1 argument")));
            }
            Ok(CoreExpr::Builtin { func, args: a })
        };
        match name {
            "checked_add" => make_bin(BinaryOp::CheckedAdd, &mut args),
            "checked_sub" => make_bin(BinaryOp::CheckedSub, &mut args),
            "saturating_add" => make_bin(BinaryOp::SaturatingAdd, &mut args),
            "saturating_sub" => make_bin(BinaryOp::SaturatingSub, &mut args),
            "pre" => make_builtin(BuiltinFn::Pre, args),
            "done" => make_builtin(BuiltinFn::Done, args),
            "held" => make_builtin(BuiltinFn::Held, args),
            "emitted" => make_builtin(BuiltinFn::Emitted, args),
            "len" => make_builtin(BuiltinFn::Len, args),
            other => Err(self.error_here(format!("unknown expression function '{other}'"))),
        }
    }

    fn parse_struct_lit(&mut self) -> ParseResult<CoreExpr> {
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut fields = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let (name, _) = self.expect_ident("struct field name")?;
            self.expect(&TokenKind::Colon, "':'")?;
            let val = self.parse_expr(true)?;
            fields.push((name, val));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(CoreExpr::StructLit { fields })
    }
}
