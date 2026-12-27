use super::*;

pub(super) fn pre_expr(key: &str) -> CoreExpr {
    let inner = if let Some((root, field)) = key.split_once('.') {
        CoreExpr::Field {
            base: Box::new(CoreExpr::Ident(root.to_string())),
            field: field.to_string(),
        }
    } else {
        CoreExpr::Ident(key.to_string())
    };
    CoreExpr::Builtin {
        func: BuiltinFn::Pre,
        args: vec![inner],
    }
}

pub(super) fn mir_type_to_cir(ty: &str) -> Option<Type> {
    let t = ty.trim();
    match t {
        "bool" => Some(Type::Bool),
        "i64" | "i32" | "i128" | "isize" => Some(Type::BoundedInt {
            lo: i64::MIN,
            hi: i64::MAX,
        }),
        "u64" | "u32" | "u128" | "usize" => Some(Type::BoundedInt {
            lo: 0,
            hi: i64::MAX,
        }),
        _ => None,
    }
}

pub(super) fn parse_struct_aggregate(rhs: &str) -> Option<(String, Vec<(String, String)>)> {
    let trimmed = rhs.trim();
    let brace = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    let sname = trimmed[..brace].trim().to_string();
    if sname.is_empty() || sname.contains(' ') {
        return None;
    }
    let body = &trimmed[brace + 1..end];
    let mut fields = Vec::new();
    for part in body.split(',') {
        let item = part.trim();
        if let Some((k, v)) = item.split_once(':') {
            fields.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Some((sname, fields))
}

pub(super) fn extract_single_local_from_expr(s: &str) -> Option<u32> {
    parse_local_id(s)
}

pub(super) fn parse_overflow_op(rhs: &str, env: &BTreeMap<u32, CoreExpr>) -> Option<(bool, CoreExpr, CoreExpr)> {
    let (is_add, rest) = if let Some(r) = rhs.trim().strip_prefix("AddWithOverflow(") {
        (true, r)
    } else {
        let r = rhs.trim().strip_prefix("SubWithOverflow(")?;
        (false, r)
    };
    let inner = rest.strip_suffix(')')?;
    let (a_s, b_s) = inner.split_once(',')?;
    let a = parse_mir_rvalue(a_s, env)?;
    let b = parse_mir_rvalue(b_s, env)?;
    Some((is_add, a, b))
}

pub(super) fn parse_checked_call(func: &str, args: &[String], env: &BTreeMap<u32, CoreExpr>) -> Option<CoreExpr> {
    if args.len() < 2 {
        return None;
    }
    let op = if func.contains("checked_add") {
        BinaryOp::CheckedAdd
    } else if func.contains("checked_sub") {
        BinaryOp::CheckedSub
    } else if func.contains("saturating_add") {
        BinaryOp::SaturatingAdd
    } else if func.contains("saturating_sub") {
        BinaryOp::SaturatingSub
    } else {
        return None;
    };
    let lhs = parse_mir_rvalue(&args[0], env)?;
    let rhs = parse_mir_rvalue(&args[1], env)?;
    Some(CoreExpr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
    })
}

pub(super) fn parse_assert_cond(
    cond: &str,
    expected: bool,
    env: &BTreeMap<u32, CoreExpr>,
    overflow_conds: &BTreeMap<u32, CoreExpr>,
) -> Option<CoreExpr> {
    // Overflow flag check: `move (_7.1: bool)` with `expected == false`
    let clean = cond
        .trim()
        .strip_prefix("copy ")
        .or_else(|| cond.trim().strip_prefix("move "))
        .unwrap_or(cond.trim());
    let inner = clean
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(clean);
    if let Some((loc_s, _)) = inner.split_once(".1")
        && let Some(id) = parse_local_id(loc_s)
        && let Some(no_ovf) = overflow_conds.get(&id)
    {
        return Some(no_ovf.clone());
    }
    let expr = parse_mir_rvalue(cond, env)?;
    if expected {
        Some(expr)
    } else {
        Some(CoreExpr::Unary {
            op: UnaryOp::Not,
            operand: Box::new(expr),
        })
    }
}

pub fn parse_mir_rvalue(raw: &str, env: &BTreeMap<u32, CoreExpr>) -> Option<CoreExpr> {
    let s = raw
        .trim()
        .strip_prefix("copy ")
        .or_else(|| raw.trim().strip_prefix("move "))
        .unwrap_or(raw.trim());

    // Tuple projection `(_7.0: i64)` -> local `_7`
    let unwrapped = s
        .strip_prefix('(')
        .and_then(|x| x.strip_suffix(')'))
        .unwrap_or(s);
    if let Some((lhs, _)) = unwrapped.split_once(".0")
        && let Some(id) = parse_local_id(lhs)
    {
        return env.get(&id).cloned();
    }

    if let Some(id) = parse_local_id(s) {
        return env.get(&id).cloned();
    }
    if let Some(c) = s.strip_prefix("const ") {
        let c = c.trim();
        if c == "true" {
            return Some(CoreExpr::Lit(Literal::Bool(true)));
        }
        if c == "false" {
            return Some(CoreExpr::Lit(Literal::Bool(false)));
        }
        let num_part = c.split('_').next().unwrap_or(c);
        if let Ok(n) = num_part.parse::<i128>() {
            return Some(CoreExpr::Lit(Literal::Int(n)));
        }
    }
    // Unary `Not(x)` / `Neg(x)`
    for (prefix, op) in [("Not(", UnaryOp::Not), ("Neg(", UnaryOp::Neg)] {
        if let Some(rest) = s.strip_prefix(prefix).and_then(|x| x.strip_suffix(')')) {
            return parse_mir_rvalue(rest, env).map(|o| CoreExpr::Unary {
                op,
                operand: Box::new(o),
            });
        }
    }
    // Binary ops
    for (prefix, op) in [
        ("Add(", BinaryOp::Add),
        ("Sub(", BinaryOp::Sub),
        ("Mul(", BinaryOp::Mul),
        ("Div(", BinaryOp::Div),
        ("Rem(", BinaryOp::Mod),
        ("Eq(", BinaryOp::Eq),
        ("Ne(", BinaryOp::Ne),
        ("Lt(", BinaryOp::Lt),
        ("Le(", BinaryOp::Le),
        ("Gt(", BinaryOp::Gt),
        ("Ge(", BinaryOp::Ge),
    ] {
        if let Some(rest) = s.strip_prefix(prefix).and_then(|x| x.strip_suffix(')'))
            && let Some((a_s, b_s)) = split_bin_args(rest)
        {
            let lhs = parse_mir_rvalue(a_s, env)?;
            let rhs = parse_mir_rvalue(b_s, env)?;
            return Some(CoreExpr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            });
        }
    }
    // Fallback keep inner struct reference helper quiet
    let _ = extract_inner_struct;
    None
}

fn split_bin_args(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if depth == 0 => return Some((&s[..i], &s[i + 1..])),
            _ => {}
        }
    }
    None
}
