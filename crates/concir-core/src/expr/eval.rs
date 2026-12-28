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
        BinaryOp::Eq => Ok(Value::Bool(eval_eq(&lv, &rv)?)),
        BinaryOp::Ne => Ok(Value::Bool(!eval_eq(&lv, &rv)?)),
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
            let (Ok(li), Ok(ri)) = (i64::try_from(l), i64::try_from(r)) else {
                return Err(EvalError::Overflow("checked_add overflow".to_string()));
            };
            li.checked_add(ri)
                .map(|v| Value::Int(i128::from(v)))
                .ok_or_else(|| EvalError::Overflow("checked_add overflow".to_string()))
        }
        BinaryOp::CheckedSub => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            let (Ok(li), Ok(ri)) = (i64::try_from(l), i64::try_from(r)) else {
                return Err(EvalError::Overflow("checked_sub overflow".to_string()));
            };
            li.checked_sub(ri)
                .map(|v| Value::Int(i128::from(v)))
                .ok_or_else(|| EvalError::Overflow("checked_sub overflow".to_string()))
        }
        BinaryOp::SaturatingAdd => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            let clamped = l
                .saturating_add(r)
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX));
            Ok(Value::Int(clamped))
        }
        BinaryOp::SaturatingSub => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            let clamped = l
                .saturating_sub(r)
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX));
            Ok(Value::Int(clamped))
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
            if let Some(key) = arg.as_dotted_or_path_name()
                && let Some(v) = env.get_pre(&key)
            {
                return Ok(v);
            }
            let pre_env = PreValueEnv(env);
            eval_expr_in_pre(arg, &pre_env)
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

fn eval_eq(lv: &Value, rv: &Value) -> Result<bool, EvalError> {
    match (lv, rv) {
        (Value::Opaque, _) | (_, Value::Opaque) => {
            Err(EvalError::Unsupported("cannot compare opaque values".to_string()))
        }
        (Value::Unit, Value::Unit) => Ok(true),
        (Value::Bool(a), Value::Bool(b)) => Ok(a == b),
        (Value::Int(a), Value::Int(b)) => Ok(a == b),
        (Value::Str(a), Value::Str(b)) => Ok(a == b),
        (Value::Enum(a), Value::Enum(b)) => Ok(a == b),
        (Value::Struct(a), Value::Struct(b)) => {
            if a.len() != b.len() || !a.keys().all(|k| b.contains_key(k)) {
                return Err(EvalError::TypeMismatch(format!(
                    "struct field mismatch in equality: {:?} vs {:?}",
                    a.keys().collect::<Vec<_>>(),
                    b.keys().collect::<Vec<_>>()
                )));
            }
            let mut all_eq = true;
            for (k, av) in a {
                let bv = &b[k];
                if !eval_eq(av, bv)? {
                    all_eq = false;
                }
            }
            Ok(all_eq)
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Err(EvalError::TypeMismatch(format!(
                    "array length mismatch in equality: {} vs {}",
                    a.len(),
                    b.len()
                )));
            }
            let mut all_eq = true;
            for (av, bv) in a.iter().zip(b.iter()) {
                if !eval_eq(av, bv)? {
                    all_eq = false;
                }
            }
            Ok(all_eq)
        }
        _ => Err(EvalError::TypeMismatch(format!(
            "cannot compare mismatched value types: {lv:?} vs {rv:?}"
        ))),
    }
}

struct PreValueEnv<'a>(&'a dyn ValueEnv);

impl ValueEnv for PreValueEnv<'_> {
    fn get_var(&self, name: &str) -> Option<Value> {
        self.0.get_pre(name)
    }

    fn get_path(&self, path: &[String]) -> Option<Value> {
        self.0.get_pre(&path.join("::"))
    }

    fn get_pre(&self, name: &str) -> Option<Value> {
        self.0.get_pre(name)
    }

    fn get_enum_variant(&self, name: &str) -> Option<String> {
        self.0.get_enum_variant(name)
    }
}

fn eval_expr_in_pre(expr: &CoreExpr, env: &PreValueEnv<'_>) -> Result<Value, EvalError> {
    if let Some(key) = expr.as_dotted_or_path_name()
        && let Some(v) = env.0.get_pre(&key)
    {
        return Ok(v);
    }
    match expr {
        CoreExpr::Field { base, field } => {
            let base_val = eval_expr_in_pre(base, env)?;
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
        CoreExpr::Unary { op, operand } => match op {
            UnaryOp::Neg => match eval_expr_in_pre(operand, env)? {
                Value::Int(n) => n
                    .checked_neg()
                    .map(Value::Int)
                    .ok_or_else(|| EvalError::Overflow("negation overflow".to_string())),
                other => Err(EvalError::TypeMismatch(format!("expected Int, got {other:?}"))),
            },
            UnaryOp::Not => match eval_expr_in_pre(operand, env)? {
                Value::Bool(b) => Ok(Value::Bool(!b)),
                other => Err(EvalError::TypeMismatch(format!(
                    "expected Bool, got {other:?}"
                ))),
            },
        },
        CoreExpr::Binary { op, lhs, rhs } => {
            if *op == BinaryOp::And {
                return match eval_expr_in_pre(lhs, env)? {
                    Value::Bool(false) => Ok(Value::Bool(false)),
                    Value::Bool(true) => match eval_expr_in_pre(rhs, env)? {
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
            if *op == BinaryOp::Or {
                return match eval_expr_in_pre(lhs, env)? {
                    Value::Bool(true) => Ok(Value::Bool(true)),
                    Value::Bool(false) => match eval_expr_in_pre(rhs, env)? {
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
            let lv = eval_expr_in_pre(lhs, env)?;
            let rv = eval_expr_in_pre(rhs, env)?;
            eval_binary_values(*op, lv, rv)
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => match eval_expr_in_pre(cond, env)? {
            Value::Bool(true) => eval_expr_in_pre(then_br, env),
            Value::Bool(false) => eval_expr_in_pre(else_br, env),
            other => Err(EvalError::TypeMismatch(format!(
                "expected Bool condition, got {other:?}"
            ))),
        },
        CoreExpr::StructLit { fields } => {
            let mut map = BTreeMap::new();
            for (k, v) in fields {
                map.insert(k.clone(), eval_expr_in_pre(v, env)?);
            }
            Ok(Value::Struct(map))
        }
        CoreExpr::Builtin { func, args } => match func {
            BuiltinFn::Pre => eval_builtin(*func, args, env),
            BuiltinFn::Len => {
                let arg = args
                    .first()
                    .ok_or_else(|| EvalError::Unsupported("missing argument for 'len'".into()))?;
                match eval_expr_in_pre(arg, env)? {
                    Value::Array(items) => Ok(Value::Int(items.len() as i128)),
                    other => Err(EvalError::TypeMismatch(format!(
                        "expected array for pre(len(...)), got {other:?}"
                    ))),
                }
            }
            BuiltinFn::Done | BuiltinFn::Held | BuiltinFn::Emitted => Err(EvalError::Unsupported(
                format!("'{}' is not available inside pre(...)", func.name()),
            )),
        },
        other => eval_expr(other, env),
    }
}

fn eval_binary_values(op: BinaryOp, lv: Value, rv: Value) -> Result<Value, EvalError> {
    match op {
        BinaryOp::Eq => Ok(Value::Bool(eval_eq(&lv, &rv)?)),
        BinaryOp::Ne => Ok(Value::Bool(!eval_eq(&lv, &rv)?)),
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            Ok(Value::Bool(match op {
                BinaryOp::Lt => l < r,
                BinaryOp::Le => l <= r,
                BinaryOp::Gt => l > r,
                BinaryOp::Ge => l >= r,
                _ => unreachable!(),
            }))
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
            let (Ok(li), Ok(ri)) = (i64::try_from(l), i64::try_from(r)) else {
                return Err(EvalError::Overflow("checked_add overflow".to_string()));
            };
            li.checked_add(ri)
                .map(|v| Value::Int(i128::from(v)))
                .ok_or_else(|| EvalError::Overflow("checked_add overflow".to_string()))
        }
        BinaryOp::CheckedSub => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            let (Ok(li), Ok(ri)) = (i64::try_from(l), i64::try_from(r)) else {
                return Err(EvalError::Overflow("checked_sub overflow".to_string()));
            };
            li.checked_sub(ri)
                .map(|v| Value::Int(i128::from(v)))
                .ok_or_else(|| EvalError::Overflow("checked_sub overflow".to_string()))
        }
        BinaryOp::SaturatingAdd => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            let clamped = l
                .saturating_add(r)
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX));
            Ok(Value::Int(clamped))
        }
        BinaryOp::SaturatingSub => {
            let (l, r) = as_ints(&lv, &rv, op)?;
            let clamped = l
                .saturating_sub(r)
                .clamp(i128::from(i64::MIN), i128::from(i64::MAX));
            Ok(Value::Int(clamped))
        }
        BinaryOp::And | BinaryOp::Or => unreachable!(),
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
