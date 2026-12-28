//! Canonical pretty-printer for [`CoreExpr`] ensuring exact parse/print round-trips.

use std::fmt;

use super::{BinaryOp, CoreExpr, Literal, UnaryOp};

impl fmt::Display for CoreExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_expr(self, f)
    }
}

fn prec(expr: &CoreExpr) -> u8 {
    match expr {
        CoreExpr::If { .. } => 0,
        CoreExpr::Binary { op, .. } if op.is_fn_syntax() => 8,
        CoreExpr::Binary { op: BinaryOp::Or, .. } => 1,
        CoreExpr::Binary {
            op: BinaryOp::And, ..
        } => 2,
        CoreExpr::Binary { op, .. } if op.is_comparison() => 3,
        CoreExpr::Binary {
            op: BinaryOp::Add | BinaryOp::Sub,
            ..
        } => 4,
        CoreExpr::Binary {
            op: BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod,
            ..
        } => 5,
        CoreExpr::Binary { .. } => 8,
        CoreExpr::Unary { .. } => 6,
        CoreExpr::Field { .. } => 7,
        CoreExpr::Lit(Literal::Int(n)) if *n < 0 => 6,
        CoreExpr::Lit(_)
        | CoreExpr::Ident(_)
        | CoreExpr::Path(_)
        | CoreExpr::StructLit { .. }
        | CoreExpr::Builtin { .. } => 8,
    }
}

fn fmt_expr(expr: &CoreExpr, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match expr {
        CoreExpr::Lit(Literal::Bool(b)) => write!(f, "{b}"),
        CoreExpr::Lit(Literal::Int(n)) => write!(f, "{n}"),
        CoreExpr::Lit(Literal::Str(s)) => write!(f, "{s:?}"),
        CoreExpr::Ident(name) => f.write_str(name),
        CoreExpr::Path(segs) => f.write_str(&segs.join("::")),
        CoreExpr::Field { base, field } => {
            if prec(base) < 7 {
                write!(f, "({base}).{field}")
            } else {
                write!(f, "{base}.{field}")
            }
        }
        CoreExpr::StructLit { fields } => {
            if fields.is_empty() {
                write!(f, "{{}}")
            } else {
                write!(f, "{{ ")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                write!(f, " }}")
            }
        }
        CoreExpr::Unary { op, operand } => {
            let sym = match op {
                UnaryOp::Neg => "-",
                UnaryOp::Not => "!",
            };
            if prec(operand) < 6 {
                write!(f, "{sym}({operand})")
            } else {
                write!(f, "{sym}{operand}")
            }
        }
        CoreExpr::Binary { op, lhs, rhs } => {
            if op.is_fn_syntax() {
                return write!(f, "{}({lhs}, {rhs})", op.symbol());
            }
            let p = prec(expr);
            if prec(lhs) < p || (p == 3 && prec(lhs) == 3) {
                write!(f, "({lhs})")?;
            } else {
                fmt_expr(lhs, f)?;
            }
            write!(f, " {} ", op.symbol())?;
            if prec(rhs) <= p {
                write!(f, "({rhs})")
            } else {
                fmt_expr(rhs, f)
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            if contains_struct_lit(cond) {
                write!(f, "if ({cond}) {{ {then_br} }} else {{ {else_br} }}")
            } else {
                write!(f, "if {cond} {{ {then_br} }} else {{ {else_br} }}")
            }
        }
        CoreExpr::Builtin { func, args } => {
            write!(f, "{}(", func.name())?;
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    write!(f, ", ")?;
                }
                fmt_expr(arg, f)?;
            }
            write!(f, ")")
        }
    }
}

fn contains_struct_lit(expr: &CoreExpr) -> bool {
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
