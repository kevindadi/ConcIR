//! Single unified expression language (`CoreExpr`) across `req`, `conc`, `spec`, `cs`, and `pn`.

mod eval;
mod parser;
mod print;
mod typecheck;

pub use eval::{eval_expr, EvalError, Value, ValueEnv};
pub use parser::parse_expr;
pub use typecheck::{typecheck_expr, TypeEnv};

use serde::{Deserialize, Serialize};

/// Literal values in [`CoreExpr`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Literal {
    Bool(bool),
    Int(#[serde(with = "crate::arena::serde_i128")] i128),
    Str(String),
}

/// Unary prefix operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnaryOp {
    Neg,
    Not,
}

/// Binary operators (covering protocol expressions AND SMT safe arithmetic).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    CheckedAdd,
    CheckedSub,
    SaturatingAdd,
    SaturatingSub,
}

impl BinaryOp {
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge
        )
    }

    pub fn is_logical(self) -> bool {
        matches!(self, Self::Or | Self::And)
    }

    pub fn is_arithmetic(self) -> bool {
        matches!(
            self,
            Self::Add
                | Self::Sub
                | Self::Mul
                | Self::Div
                | Self::Mod
                | Self::CheckedAdd
                | Self::CheckedSub
                | Self::SaturatingAdd
                | Self::SaturatingSub
        )
    }

    pub fn is_fn_syntax(self) -> bool {
        matches!(
            self,
            Self::CheckedAdd | Self::CheckedSub | Self::SaturatingAdd | Self::SaturatingSub
        )
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Or => "||",
            Self::And => "&&",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Mod => "%",
            Self::CheckedAdd => "checked_add",
            Self::CheckedSub => "checked_sub",
            Self::SaturatingAdd => "saturating_add",
            Self::SaturatingSub => "saturating_sub",
        }
    }
}

/// Builtin verification and observation predicates usable in [`CoreExpr`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinFn {
    Pre,
    Done,
    Held,
    Emitted,
    Len,
}

impl BuiltinFn {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pre => "pre",
            Self::Done => "done",
            Self::Held => "held",
            Self::Emitted => "emitted",
            Self::Len => "len",
        }
    }
}

/// Unified expression AST shared by all ConcIR v2 dialects.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CoreExpr {
    Lit(Literal),
    Ident(String),
    Path(Vec<String>),
    Field {
        base: Box<CoreExpr>,
        field: String,
    },
    StructLit {
        fields: Vec<(String, CoreExpr)>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<CoreExpr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<CoreExpr>,
        rhs: Box<CoreExpr>,
    },
    If {
        cond: Box<CoreExpr>,
        then_br: Box<CoreExpr>,
        else_br: Box<CoreExpr>,
    },
    Builtin {
        func: BuiltinFn,
        args: Vec<CoreExpr>,
    },
}

impl CoreExpr {
    /// Collect all root identifiers referenced by this expression (for automatic `reads` inference).
    pub fn referenced_roots(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.collect_roots(&mut out);
        out
    }

    fn collect_roots(&self, out: &mut Vec<String>) {
        match self {
            CoreExpr::Lit(_) => {}
            CoreExpr::Ident(name) => {
                if !out.contains(name) {
                    out.push(name.clone());
                }
            }
            CoreExpr::Path(segs) => {
                if let Some(first) = segs.first()
                    && !out.contains(first)
                {
                    out.push(first.clone());
                }
            }
            CoreExpr::Field { base, .. } => base.collect_roots(out),
            CoreExpr::StructLit { fields } => {
                for (_, val) in fields {
                    val.collect_roots(out);
                }
            }
            CoreExpr::Unary { operand, .. } => operand.collect_roots(out),
            CoreExpr::Binary { lhs, rhs, .. } => {
                lhs.collect_roots(out);
                rhs.collect_roots(out);
            }
            CoreExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                cond.collect_roots(out);
                then_br.collect_roots(out);
                else_br.collect_roots(out);
            }
            CoreExpr::Builtin { func, args } => match func {
                BuiltinFn::Pre | BuiltinFn::Len => {
                    for arg in args {
                        arg.collect_roots(out);
                    }
                }
                BuiltinFn::Done | BuiltinFn::Held | BuiltinFn::Emitted => {}
            },
        }
    }

    /// Collect all `(root, field)` member accesses (e.g. `mtx.balance` -> `("mtx", "balance")`).
    pub fn field_accesses(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        self.collect_field_accesses(&mut out);
        out
    }

    fn collect_field_accesses(&self, out: &mut Vec<(String, String)>) {
        match self {
            CoreExpr::Field { base, field } => {
                if let CoreExpr::Ident(root) = base.as_ref() {
                    let pair = (root.clone(), field.clone());
                    if !out.contains(&pair) {
                        out.push(pair);
                    }
                }
                base.collect_field_accesses(out);
            }
            CoreExpr::StructLit { fields } => {
                for (_, v) in fields {
                    v.collect_field_accesses(out);
                }
            }
            CoreExpr::Unary { operand, .. } => operand.collect_field_accesses(out),
            CoreExpr::Binary { lhs, rhs, .. } => {
                lhs.collect_field_accesses(out);
                rhs.collect_field_accesses(out);
            }
            CoreExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                cond.collect_field_accesses(out);
                then_br.collect_field_accesses(out);
                else_br.collect_field_accesses(out);
            }
            CoreExpr::Builtin { args, .. } => {
                for arg in args {
                    arg.collect_field_accesses(out);
                }
            }
            CoreExpr::Lit(_) | CoreExpr::Ident(_) | CoreExpr::Path(_) => {}
        }
    }

    /// True if this expression contains any `pre(...)` subexpression.
    pub fn contains_pre(&self) -> bool {
        match self {
            CoreExpr::Builtin {
                func: BuiltinFn::Pre,
                ..
            } => true,
            CoreExpr::Builtin { args, .. } => args.iter().any(CoreExpr::contains_pre),
            CoreExpr::Field { base, .. } => base.contains_pre(),
            CoreExpr::StructLit { fields } => fields.iter().any(|(_, v)| v.contains_pre()),
            CoreExpr::Unary { operand, .. } => operand.contains_pre(),
            CoreExpr::Binary { lhs, rhs, .. } => lhs.contains_pre() || rhs.contains_pre(),
            CoreExpr::If {
                cond,
                then_br,
                else_br,
            } => cond.contains_pre() || then_br.contains_pre() || else_br.contains_pre(),
            CoreExpr::Lit(_) | CoreExpr::Ident(_) | CoreExpr::Path(_) => false,
        }
    }

    /// Render a path/ident expression as `a::b` when applicable.
    pub fn as_dotted_or_path_name(&self) -> Option<String> {
        match self {
            CoreExpr::Ident(name) => Some(name.clone()),
            CoreExpr::Path(segs) => Some(segs.join("::")),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ty::Type;
    use std::collections::BTreeMap;

    struct MapEnv {
        vars: BTreeMap<String, Type>,
        vals: BTreeMap<String, Value>,
        pre_vals: BTreeMap<String, Value>,
    }

    impl TypeEnv for MapEnv {
        fn lookup_var(&self, name: &str) -> Option<Type> {
            self.vars.get(name).cloned()
        }
    }

    impl ValueEnv for MapEnv {
        fn get_var(&self, name: &str) -> Option<Value> {
            self.vals.get(name).cloned()
        }
        fn get_pre(&self, name: &str) -> Option<Value> {
            self.pre_vals.get(name).cloned()
        }
        fn is_done(&self, name: &str) -> Option<bool> {
            Some(name == "worker")
        }
        fn is_held(&self, name: &str) -> Option<bool> {
            Some(name == "mtx")
        }
        fn is_emitted(&self, name: &str) -> Option<bool> {
            Some(name == "done_evt")
        }
        fn channel_len(&self, name: &str) -> Option<i128> {
            (name == "jobs").then_some(2)
        }
    }

    #[test]
    fn expr_parse_print_roundtrip() {
        let samples = [
            "ready",
            "!ready && a + b * 2 >= 10 || held(mtx)",
            "a - (b - c)",
            "a + (b + c)",
            "if ready { a + 1 } else { b - 1 }",
            "acct_a.balance + acct_b.balance == pre(acct_a.balance) + pre(acct_b.balance)",
            "checked_add(x, 1) <= saturating_sub(y, 2)",
            "done(worker) && emitted(transfer_ab) && len(jobs) < 4",
            "{ size: 10, ready: true }",
            "core::state == Running",
        ];
        for src in samples {
            let parsed = parse_expr(src).unwrap_or_else(|e| panic!("failed parsing `{src}`: {e}"));
            let printed = parsed.to_string();
            let reparsed = parse_expr(&printed)
                .unwrap_or_else(|e| panic!("failed reparsing `{printed}` (from `{src}`): {e}"));
            assert_eq!(parsed, reparsed, "AST mismatch for `{src}` -> `{printed}`");
        }
    }

    #[test]
    fn expr_rejects_chained_comparison() {
        assert!(parse_expr("0 <= x <= 10").is_err());
    }

    #[test]
    fn expr_typecheck_and_eval() {
        let mut vars = BTreeMap::new();
        vars.insert("ready".into(), Type::Bool);
        vars.insert("x".into(), Type::BoundedInt { lo: 0, hi: 10 });
        vars.insert("y".into(), Type::BoundedInt { lo: 0, hi: 10 });
        let mut vals = BTreeMap::new();
        vals.insert("ready".into(), Value::Bool(true));
        vals.insert("x".into(), Value::Int(4));
        vals.insert("y".into(), Value::Int(6));
        let mut pre_vals = BTreeMap::new();
        pre_vals.insert("x".into(), Value::Int(5));

        let env = MapEnv {
            vars,
            vals,
            pre_vals,
        };
        let e = parse_expr("ready && x + y == pre(x) + 5 && done(worker) && len(jobs) == 2")
            .expect("parse");
        assert_eq!(typecheck_expr(&e, &env), Ok(Type::Bool));
        assert_eq!(eval_expr(&e, &env), Ok(Value::Bool(true)));
        assert!(e.contains_pre());
        assert_eq!(e.referenced_roots(), vec!["ready", "x", "y", "jobs"]);

        let div_zero = parse_expr("x / 0").expect("parse");
        assert!(matches!(
            eval_expr(&div_zero, &env),
            Err(EvalError::DivisionByZero)
        ));

        let checked = parse_expr("checked_add(x, 1)").expect("parse");
        assert_eq!(eval_expr(&checked, &env), Ok(Value::Int(5)));

        let checked_ovf = parse_expr("checked_add(9223372036854775807, 1)").expect("parse");
        assert!(matches!(
            eval_expr(&checked_ovf, &env),
            Err(EvalError::Overflow(_))
        ));
        let checked_unf = parse_expr("checked_sub(-9223372036854775808, 1)").expect("parse");
        assert!(matches!(
            eval_expr(&checked_unf, &env),
            Err(EvalError::Overflow(_))
        ));

        let sat = parse_expr("saturating_sub(0, 5)").expect("parse");
        assert_eq!(eval_expr(&sat, &env), Ok(Value::Int(-5)));
        let sat_min = parse_expr("saturating_sub(-9223372036854775808, 1)").expect("parse");
        assert_eq!(
            eval_expr(&sat_min, &env),
            Ok(Value::Int(i128::from(i64::MIN)))
        );
        let sat_max = parse_expr("saturating_add(9223372036854775807, 1)").expect("parse");
        assert_eq!(
            eval_expr(&sat_max, &env),
            Ok(Value::Int(i128::from(i64::MAX)))
        );
    }
}
