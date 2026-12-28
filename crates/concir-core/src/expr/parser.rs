//! Standalone recursive-descent parser for [`CoreExpr`].

use super::{BinaryOp, BuiltinFn, CoreExpr, Literal, UnaryOp};

/// Parse a standalone [`CoreExpr`] string with full precedence and minimal error messages.
pub fn parse_expr(input: &str) -> Result<CoreExpr, String> {
    let mut parser = ExprParser::new(input);
    let expr = parser.parse_or()?;
    parser.skip_ws();
    if parser.peek().is_some() {
        return Err(format!("trailing input in expression: '{}'", parser.rest()));
    }
    Ok(expr)
}

struct ExprParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> ExprParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn eat_str(&mut self, token: &str) -> bool {
        self.skip_ws();
        if self.src[self.pos..].starts_with(token) {
            self.pos += token.len();
            true
        } else {
            false
        }
    }

    fn eat_keyword(&mut self, kw: &str) -> bool {
        self.skip_ws();
        let rest = &self.src[self.pos..];
        if !rest.starts_with(kw) {
            return false;
        }
        let after = rest[kw.len()..].chars().next();
        if matches!(after, Some(c) if c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
        self.pos += kw.len();
        true
    }

    fn parse_or(&mut self) -> Result<CoreExpr, String> {
        let mut lhs = self.parse_and()?;
        while self.eat_str("||") {
            let rhs = self.parse_and()?;
            lhs = CoreExpr::Binary {
                op: BinaryOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<CoreExpr, String> {
        let mut lhs = self.parse_cmp()?;
        while self.eat_str("&&") {
            let rhs = self.parse_cmp()?;
            lhs = CoreExpr::Binary {
                op: BinaryOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<CoreExpr, String> {
        let lhs = self.parse_add()?;
        let Some(op) = self.try_cmp_op() else {
            return Ok(lhs);
        };
        let rhs = self.parse_add()?;
        if self.peek_cmp_op().is_some() {
            return Err("chained comparison operators are not allowed; use '&&'".to_string());
        }
        Ok(CoreExpr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        })
    }

    fn peek_cmp_op(&mut self) -> Option<BinaryOp> {
        self.skip_ws();
        let rest = &self.src[self.pos..];
        if rest.starts_with("==") {
            Some(BinaryOp::Eq)
        } else if rest.starts_with("!=") {
            Some(BinaryOp::Ne)
        } else if rest.starts_with("<=") {
            Some(BinaryOp::Le)
        } else if rest.starts_with(">=") {
            Some(BinaryOp::Ge)
        } else if rest.starts_with('<') {
            Some(BinaryOp::Lt)
        } else if rest.starts_with('>') {
            Some(BinaryOp::Gt)
        } else {
            None
        }
    }

    fn try_cmp_op(&mut self) -> Option<BinaryOp> {
        self.skip_ws();
        let op = if self.eat_str("==") {
            BinaryOp::Eq
        } else if self.eat_str("!=") {
            BinaryOp::Ne
        } else if self.eat_str("<=") {
            BinaryOp::Le
        } else if self.eat_str(">=") {
            BinaryOp::Ge
        } else if self.eat_str("<") {
            BinaryOp::Lt
        } else if self.eat_str(">") {
            BinaryOp::Gt
        } else {
            return None;
        };
        Some(op)
    }

    fn parse_add(&mut self) -> Result<CoreExpr, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            self.skip_ws();
            let op = if self.eat_str("+") {
                BinaryOp::Add
            } else if self.eat_str("-") {
                BinaryOp::Sub
            } else {
                break;
            };
            let rhs = self.parse_mul()?;
            lhs = CoreExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<CoreExpr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            let op = if self.eat_str("*") {
                BinaryOp::Mul
            } else if self.eat_str("/") {
                BinaryOp::Div
            } else if self.eat_str("%") {
                BinaryOp::Mod
            } else {
                break;
            };
            let rhs = self.parse_unary()?;
            lhs = CoreExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<CoreExpr, String> {
        self.skip_ws();
        if self.src[self.pos..].starts_with('!') && !self.src[self.pos..].starts_with("!=") {
            self.bump();
            let operand = self.parse_unary()?;
            return Ok(CoreExpr::Unary {
                op: UnaryOp::Not,
                operand: Box::new(operand),
            });
        }
        if self.eat_str("-") {
            self.skip_ws();
            if matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
                let save = self.pos;
                let digits_start = self.pos;
                while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '_') {
                    self.bump();
                }
                let cleaned: String = self.src[digits_start..self.pos]
                    .chars()
                    .filter(|c| *c != '_')
                    .collect();
                if cleaned == "170141183460469231731687303715884105728" {
                    let mut expr = CoreExpr::Lit(Literal::Int(i128::MIN));
                    loop {
                        self.skip_ws();
                        if self.src[self.pos..].starts_with('.')
                            && !self.src[self.pos..].starts_with("..")
                        {
                            self.bump();
                            let field = self.parse_ident()?;
                            expr = CoreExpr::Field {
                                base: Box::new(expr),
                                field,
                            };
                        } else {
                            break;
                        }
                    }
                    return Ok(expr);
                }
                self.pos = save;
            }
            let operand = self.parse_unary()?;
            return Ok(CoreExpr::Unary {
                op: UnaryOp::Neg,
                operand: Box::new(operand),
            });
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<CoreExpr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            self.skip_ws();
            if self.src[self.pos..].starts_with('.') && !self.src[self.pos..].starts_with("..") {
                self.bump();
                let field = self.parse_ident()?;
                expr = CoreExpr::Field {
                    base: Box::new(expr),
                    field,
                };
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<CoreExpr, String> {
        self.skip_ws();
        if self.eat_str("(") {
            let inner = self.parse_or()?;
            if !self.eat_str(")") {
                return Err("expected ')'".to_string());
            }
            return Ok(inner);
        }
        if self.eat_str("{") {
            return self.parse_struct_lit();
        }
        if self.eat_keyword("if") {
            return self.parse_if_expr();
        }
        if self.eat_keyword("true") {
            return Ok(CoreExpr::Lit(Literal::Bool(true)));
        }
        if self.eat_keyword("false") {
            return Ok(CoreExpr::Lit(Literal::Bool(false)));
        }
        if let Some(ch) = self.peek() {
            if ch == '"' {
                return self.parse_string_lit().map(|s| CoreExpr::Lit(Literal::Str(s)));
            }
            if ch.is_ascii_digit() {
                return self.parse_int_lit().map(|n| CoreExpr::Lit(Literal::Int(n)));
            }
            if ch.is_ascii_alphabetic() || ch == '_' {
                return self.parse_ident_or_call();
            }
        }
        Err(format!("expected expression near '{}'", self.rest()))
    }

    fn parse_if_expr(&mut self) -> Result<CoreExpr, String> {
        let cond = self.parse_or()?;
        if !self.eat_str("{") {
            return Err("expected '{' after if condition".to_string());
        }
        let then_br = self.parse_or()?;
        if !self.eat_str("}") {
            return Err("expected '}' after then branch".to_string());
        }
        if !self.eat_keyword("else") {
            return Err("expected 'else' in conditional expression".to_string());
        }
        if !self.eat_str("{") {
            return Err("expected '{' after else".to_string());
        }
        let else_br = self.parse_or()?;
        if !self.eat_str("}") {
            return Err("expected '}' after else branch".to_string());
        }
        Ok(CoreExpr::If {
            cond: Box::new(cond),
            then_br: Box::new(then_br),
            else_br: Box::new(else_br),
        })
    }

    fn parse_struct_lit(&mut self) -> Result<CoreExpr, String> {
        let mut fields = Vec::new();
        self.skip_ws();
        if self.eat_str("}") {
            return Ok(CoreExpr::StructLit { fields });
        }
        loop {
            let name = self.parse_ident()?;
            if !self.eat_str(":") {
                return Err("struct literal requires named fields '{field: expr}'".to_string());
            }
            let val = self.parse_or()?;
            fields.push((name, val));
            if self.eat_str(",") {
                self.skip_ws();
                if self.eat_str("}") {
                    break;
                }
                continue;
            }
            if self.eat_str("}") {
                break;
            }
            return Err("expected ',' or '}' in struct literal".to_string());
        }
        Ok(CoreExpr::StructLit { fields })
    }

    fn parse_ident_or_call(&mut self) -> Result<CoreExpr, String> {
        let first = self.parse_ident()?;
        if self.eat_str("::") {
            let mut segs = vec![first, self.parse_ident()?];
            while self.eat_str("::") {
                segs.push(self.parse_ident()?);
            }
            return Ok(CoreExpr::Path(segs));
        }
        if self.eat_str("(") {
            let mut args = Vec::new();
            self.skip_ws();
            if !self.eat_str(")") {
                loop {
                    args.push(self.parse_or()?);
                    if self.eat_str(",") {
                        self.skip_ws();
                        if self.eat_str(")") {
                            break;
                        }
                        continue;
                    }
                    if self.eat_str(")") {
                        break;
                    }
                    return Err("expected ',' or ')' in call arguments".to_string());
                }
            }
            return match first.as_str() {
                "checked_add" => make_binary_fn(BinaryOp::CheckedAdd, args),
                "checked_sub" => make_binary_fn(BinaryOp::CheckedSub, args),
                "saturating_add" => make_binary_fn(BinaryOp::SaturatingAdd, args),
                "saturating_sub" => make_binary_fn(BinaryOp::SaturatingSub, args),
                "pre" => make_builtin(BuiltinFn::Pre, args, 1),
                "done" => make_builtin(BuiltinFn::Done, args, 1),
                "held" => make_builtin(BuiltinFn::Held, args, 1),
                "emitted" => make_builtin(BuiltinFn::Emitted, args, 1),
                "len" => make_builtin(BuiltinFn::Len, args, 1),
                other => Err(format!("unknown expression function '{other}'")),
            };
        }
        Ok(CoreExpr::Ident(first))
    }

    fn parse_ident(&mut self) -> Result<String, String> {
        self.skip_ws();
        let start = self.pos;
        match self.peek() {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                self.bump();
            }
            _ => {
                return Err(format!("expected identifier near '{}'", self.rest()));
            }
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == '_') {
            self.bump();
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn parse_int_lit(&mut self) -> Result<i128, String> {
        self.skip_ws();
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '_') {
            self.bump();
        }
        let cleaned: String = self.src[start..self.pos]
            .chars()
            .filter(|c| *c != '_')
            .collect();
        cleaned
            .parse::<i128>()
            .map_err(|e| format!("invalid integer literal '{cleaned}': {e}"))
    }

    fn parse_string_lit(&mut self) -> Result<String, String> {
        self.bump(); // '"'
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let esc = self
                        .bump()
                        .ok_or_else(|| "unterminated escape sequence in string".to_string())?;
                    match esc {
                        '"' => out.push('"'),
                        '\'' => out.push('\''),
                        '\\' => out.push('\\'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '0' => out.push('\0'),
                        'u' => {
                            if self.bump() != Some('{') {
                                return Err("expected '{' after '\\u'".to_string());
                            }
                            let mut hex = String::new();
                            loop {
                                match self.bump() {
                                    Some('}') => break,
                                    Some(h) if h.is_ascii_hexdigit() && hex.len() < 6 => {
                                        hex.push(h);
                                    }
                                    Some(h) => {
                                        return Err(format!(
                                            "invalid char '{h}' in \\u{{...}} escape"
                                        ));
                                    }
                                    None => {
                                        return Err("unterminated \\u{...} escape".to_string());
                                    }
                                }
                            }
                            if hex.is_empty() {
                                return Err("empty \\u{} escape".to_string());
                            }
                            let code = u32::from_str_radix(&hex, 16)
                                .map_err(|e| format!("invalid \\u{{{hex}}}: {e}"))?;
                            let ch = char::from_u32(code)
                                .ok_or_else(|| format!("invalid Unicode scalar \\u{{{hex}}}"))?;
                            out.push(ch);
                        }
                        other => return Err(format!("unsupported escape '\\{other}'")),
                    }
                }
                c => out.push(c),
            }
        }
        Err("unterminated string literal".to_string())
    }
}

fn make_binary_fn(op: BinaryOp, mut args: Vec<CoreExpr>) -> Result<CoreExpr, String> {
    if args.len() != 2 {
        return Err(format!("'{}' expects exactly 2 arguments", op.symbol()));
    }
    let rhs = args.pop().expect("len checked");
    let lhs = args.pop().expect("len checked");
    Ok(CoreExpr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
    })
}

fn make_builtin(func: BuiltinFn, args: Vec<CoreExpr>, arity: usize) -> Result<CoreExpr, String> {
    if args.len() != arity {
        return Err(format!(
            "'{}' expects exactly {arity} argument(s)",
            func.name()
        ));
    }
    Ok(CoreExpr::Builtin { func, args })
}
