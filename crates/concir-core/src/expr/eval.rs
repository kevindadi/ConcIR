//! Deterministic evaluator for [`CoreExpr`] (used in model stepping, witness replay, and tests).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::{BinaryOp, BuiltinFn, CoreExpr, Literal, UnaryOp};

/// Runtime value produced by evaluating a [`CoreExpr`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Value {
    Unit,
    Bool(bool),
    Int(#[serde(with = "crate::arena::serde_i128")] i128),
    Str(String),
    Enum(String),
    Struct(BTreeMap<String, Value>),
    Array(Vec<Value>),
    Opaque,
}

/// Evaluation errors (including overflow on `checked_*` arithmetic).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalError {
    UnknownIdentifier(String),
    TypeMismatch(String),
    DivisionByZero,
    Overflow(String),
    MissingField(String),
    Unsupported(String),
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EvalError::UnknownIdentifier(n) => write!(f, "unknown identifier '{n}'"),
            EvalError::TypeMismatch(m) => write!(f, "type mismatch: {m}"),
            EvalError::DivisionByZero => write!(f, "division or modulo by zero"),
            EvalError::Overflow(m) => write!(f, "arithmetic overflow: {m}"),
            EvalError::MissingField(n) => write!(f, "missing struct field '{n}'"),
            EvalError::Unsupported(m) => write!(f, "unsupported evaluation: {m}"),
        }
    }
}

impl std::error::Error for EvalError {}

/// Runtime state environment queried by [`eval_expr`].
pub trait ValueEnv {
    fn get_var(&self, name: &str) -> Option<Value>;

    fn get_path(&self, path: &[String]) -> Option<Value> {
        self.get_var(&path.join("::"))
    }

    fn get_pre(&self, _name: &str) -> Option<Value> {
        None
    }

    fn get_enum_variant(&self, _name: &str) -> Option<String> {
        None
    }

    fn is_done(&self, _name: &str) -> Option<bool> {
        None
    }

    fn is_held(&self, _name: &str) -> Option<bool> {
        None
    }

    fn is_emitted(&self, _name: &str) -> Option<bool> {
        None
    }

    fn channel_len(&self, _name: &str) -> Option<i128> {
        None
    }
}

/// Evaluate `expr` under `env`, using short-circuiting for `&&` / `||`.
pub fn eval_expr(expr: &CoreExpr, env: &dyn ValueEnv) -> Result<Value, EvalError> {
    match expr {
        CoreExpr::Lit(Literal::Bool(b)) => Ok(Value::Bool(*b)),
        CoreExpr::Lit(Literal::Int(n)) => Ok(Value::Int(*n)),
        CoreExpr::Lit(Literal::Str(s)) => Ok(Value::Str(s.clone())),
        CoreExpr::Ident(name) => {
            if let Some(v) = env.get_var(name) {
                return Ok(v);
            }
            if let Some(variant) = env.get_enum_variant(name) {
                return Ok(Value::Enum(variant));
            }
            Err(EvalError::UnknownIdentifier(name.clone()))
        }
        CoreExpr::Path(segs) => env
            .get_path(segs)
            .ok_or_else(|| EvalError::UnknownIdentifier(segs.join("::"))),
        CoreExpr::Field { base, field } => {
            let base_val = eval_expr(base, env)?;
            match base_val {
                Value::Struct(fields) => fields
                    .get(field)
                    .cloned()
                    .ok_or_else(|| EvalError::MissingField(field.clone())),
                Value::Opaque => Ok(Value::Opaque),
                other => Err(EvalError::TypeMismatch(format!(
                    "expected struct for '.{field}', got {other:?}"
                ))),
            }
        }
        CoreExpr::StructLit { fields } => {
            let mut map = BTreeMap::new();
            for (k, v) in fields {
                map.insert(k.clone(), eval_expr(v, env)?);
            }
            Ok(Value::Struct(map))
        }
        CoreExpr::Unary { op, operand } => match op {
            UnaryOp::Neg => match eval_expr(operand, env)? {
                Value::Int(n) => n
                    .checked_neg()
                    .map(Value::Int)
                    .ok_or_else(|| EvalError::Overflow("negation overflow".to_string())),
                other => Err(EvalError::TypeMismatch(format!("expected Int, got {other:?}"))),
            },
            UnaryOp::Not => match eval_expr(operand, env)? {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                other => Err(EvalError::TypeMismatch(format!(
                    "expected Bool, got {other:?}"
                ))),
            },
        },
        CoreExpr::Binary { op, lhs, rhs } => eval_binary(*op, lhs, rhs, env),
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => match eval_expr(cond, env)? {
            Value::Bool(true) => eval_expr(then_br, env),
            Value::Bool(false) => eval_expr(else_br, env),
            other => Err(EvalError::TypeMismatch(format!(
                "expected Bool condition, got {other:?}"
            ))),
        },
        CoreExpr::Builtin { func, args } => eval_builtin(*func, args, env),
    }
}

fn eval_binary(
    op: BinaryOp,
    lhs: &CoreExpr,
    rhs: &CoreExpr,
    env: &dyn ValueEnv,
) -> Result<Value, EvalError> {
    if op == BinaryOp::And {
        return match eval_expr(lhs, env)? {
            Value::Bool(false) => Ok(Value::Bool(false)),
            Value::Bool(true) => match eval_expr(rhs, env)? {
                Value::Bool(b) => Ok(Value::Bool(b)),
                other => Err(EvalError::TypeMismatch(format!(
                    "expected Bool rhs for '&&', got {other:?}"
                ))),
            },
            other => Err(EvalError::TypeMismatch(format!(
                "expected Bool lhs for '&&', got {other:?}"
            ))),
        };
    }
    if op == BinaryOp::Or {
        return match eval_expr(lhs, env)? {
            Value::Bool(true) => Ok(Value::Bool(true)),
            Value::Bool(false) => match eval_expr(rhs, env)? {
                Value::Bool(b) => Ok(Value::Bool(b)),
                other => Err(EvalError::TypeMismatch(format!(
                    "expected Bool rhs for '||', got {other:?}"
                ))),
            },
            other => Err(EvalError::TypeMismatch(format!(
                "expected Bool lhs for '||', got {other:?}"
            ))),
        };
    }
    let lv = eval_expr(lhs, env)?;
    let rv = eval_expr(rhs, env)?;
    match op {
        BinaryOp::Eq => Ok(Value::Bool(lv == rv)),
        BinaryOp::Ne => Ok(Value::Bool(lv != rv)),
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            let res = match op {
                BinaryOp::Lt => l < r,
                BinaryOp::Le => l <= r,
                BinaryOp::Gt => l > r,
                BinaryOp::Ge => l >= r,
                _ => unreachable!(),
            };
            Ok(Value::Bool(res))
        }
        BinaryOp::Add => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            l.checked_add(r)
                .map(Value::Int)
                .ok_or_else(|| EvalError::Overflow("add overflow".to_string()))
        }
        BinaryOp::Sub => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            l.checked_sub(r)
                .map(Value::Int)
                .ok_or_else(|| EvalError::Overflow("sub overflow".to_string()))
        }
        BinaryOp::Mul => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            l.checked_mul(r)
                .map(Value::Int)
                .ok_or_else(|| EvalError::Overflow("mul overflow".to_string()))
        }
        BinaryOp::Div => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            if r == 0 {
                return Err(EvalError::DivisionByZero);
            }
            l.checked_div(r)
                .map(Value::Int)
                .ok_or_else(|| EvalError::Overflow("div overflow".to_string()))
        }
        BinaryOp::Mod => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            if r == 0 {
                return Err(EvalError::DivisionByZero);
            }
            l.checked_rem(r)
                .map(Value::Int)
                .ok_or_else(|| EvalError::Overflow("mod overflow".to_string()))
        }
        BinaryOp::CheckedAdd => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            l.checked_add(r)
                .map(Value::Int)
                .ok_or_else(|| EvalError::Overflow("checked_add overflow".to_string()))
        }
        BinaryOp::CheckedSub => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            l.checked_sub(r)
                .map(Value::Int)
                .ok_or_else(|| EvalError::Overflow("checked_sub overflow".to_string()))
        }
        BinaryOp::SaturatingAdd => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            Ok(Value::Int(l.saturating_add(r)))
        }
        BinaryOp::SaturatingSub => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            let sub = l.saturating_sub(r);
            Ok(Value::Int(if l >= 0 && r >= 0 { sub.max(0) } else { sub }))
        }
        BinaryOp::And | BinaryOp::Or => unreachable!(),
    }
}

fn eval_builtin(func: BuiltinFn, args: &[CoreExpr], env: &dyn ValueEnv) -> Result<Value, EvalError> {
    let arg = args
        .first()
        .ok_or_else(|| EvalError::Unsupported(format!("missing argument for '{}'", func.name())))?;
    match func {
        BuiltinFn::Pre => {
            let key = arg.as_dotted_or_path_name().unwrap_or_else(|| arg.to_string());
            env.get_pre(&key).ok_or(EvalError::UnknownIdentifier(key))
        }
        BuiltinFn::Done => {
            let name = arg
                .as_dotted_or_path_name()
                .ok_or_else(|| EvalError::Unsupported("done(...) on non-name".to_string()))?;
            env.is_done(&name)
                .map(Value::Bool)
                .ok_or(EvalError::UnknownIdentifier(name))
        }
        BuiltinFn::Held => {
            let name = arg
                .as_dotted_or_path_name()
                .ok_or_else(|| EvalError::Unsupported("held(...) on non-name".to_string()))?;
            env.is_held(&name)
                .map(Value::Bool)
                .ok_or(EvalError::UnknownIdentifier(name))
        }
        BuiltinFn::Emitted => {
            let name = arg
                .as_dotted_or_path_name()
                .ok_or_else(|| EvalError::Unsupported("emitted(...) on non-name".to_string()))?;
            env.is_emitted(&name)
                .map(Value::Bool)
                .ok_or(EvalError::UnknownIdentifier(name))
        }
        BuiltinFn::Len => {
            if let Some(name) = arg.as_dotted_or_path_name()
                && let Some(n) = env.channel_len(&name)
            {
                return Ok(Value::Int(n));
            }
            match eval_expr(arg, env)? {
                Value::Array(items) => Ok(Value::Int(items.len() as i128)),
                other => Err(EvalError::TypeMismatch(format!(
                    "expected channel or array for len(...), got {other:?}"
                ))),
            }
        }
    }
}

fn as_ints(lv: &Value, rv: &Value, op: BinaryOp) -> Result<(i128, i128), EvalError> {
    match (lv, rv) {
        (Value::Int(l), Value::Int(r)) => Ok((*l, *r)),
        _ => Err(EvalError::TypeMismatch(format!(
            "operator '{}' requires Int operands, got {lv:?} and {rv:?}",
            op.symbol()
        ))),
    }
}
