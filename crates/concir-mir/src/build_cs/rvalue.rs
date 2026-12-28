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
        "i8" => Some(Type::BoundedInt {
            lo: i64::from(i8::MIN),
            hi: i64::from(i8::MAX),
        }),
        "u8" => Some(Type::BoundedInt {
            lo: 0,
            hi: i64::from(u8::MAX),
        }),
        "i16" => Some(Type::BoundedInt {
            lo: i64::from(i16::MIN),
            hi: i64::from(i16::MAX),
        }),
        "u16" => Some(Type::BoundedInt {
            lo: 0,
            hi: i64::from(u16::MAX),
        }),
        "i32" => Some(Type::BoundedInt {
            lo: i64::from(i32::MIN),
            hi: i64::from(i32::MAX),
        }),
        "u32" => Some(Type::BoundedInt {
            lo: 0,
            hi: i64::from(u32::MAX),
        }),
        "i64" | "i128" | "isize" => Some(Type::BoundedInt {
            lo: i64::MIN,
            hi: i64::MAX,
        }),
        "u64" | "u128" | "usize" => Some(Type::BoundedInt {
            lo: 0,
            hi: i64::MAX,
        }),
        _ => None,
    }
}

pub(super) fn overflow_bounds_for_local(mir_fn: &MirFn, local_id: u32) -> (i64, i64) {
    if let Some(ty) = mir_fn.locals.get(&local_id) {
        let trimmed = ty.trim();
        if let Some(inner) = trimmed.strip_prefix('(').and_then(|s| s.strip_suffix(')'))
            && let Some((elem_ty, _)) = inner.split_once(',')
            && let Some(Type::BoundedInt { lo, hi }) = mir_type_to_cir(elem_ty)
        {
            return (lo, hi);
        }
    }
    (i64::MIN, i64::MAX)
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
    let mut depth = 0i32;
    let mut in_str = false;
    let mut start = 0usize;
    let bytes = body.as_bytes();
    let mut i = 0;
    while i <= bytes.len() {
        let is_end = i == bytes.len();
        if !is_end {
            let b = bytes[i];
            if in_str {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    in_str = false;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' => in_str = true,
                b'(' | b'[' | b'{' | b'<' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b'>' if i.checked_sub(1).map(|p| bytes[p]) != Some(b'-') => depth -= 1,
                b',' if depth == 0 => {
                    let item = body[start..i].trim();
                    start = i + 1;
                    if let Some((k, v)) = item.split_once(':') {
                        fields.push((k.trim().to_string(), v.trim().to_string()));
                    }
                }
                _ => {}
            }
            i += 1;
        } else {
            let item = body[start..].trim();
            if !item.is_empty()
                && let Some((k, v)) = item.split_once(':')
            {
                fields.push((k.trim().to_string(), v.trim().to_string()));
            }
            break;
        }
    }
    Some((sname, fields))
}

pub(super) fn extract_single_local_from_expr(s: &str) -> Option<u32> {
    parse_local_id(s)
}

pub(super) fn parse_overflow_op<F: Fn(&str) -> Option<CoreExpr>>(
    rhs: &str,
    env: &BTreeMap<u32, CoreExpr>,
    resolve_field: &F,
) -> Option<(BinaryOp, CoreExpr, CoreExpr)> {
    let trimmed = rhs.trim();
    let (op, rest) = if let Some(r) = trimmed.strip_prefix("AddWithOverflow(") {
        (BinaryOp::Add, r)
    } else if let Some(r) = trimmed.strip_prefix("SubWithOverflow(") {
        (BinaryOp::Sub, r)
    } else {
        let r = trimmed.strip_prefix("MulWithOverflow(")?;
        (BinaryOp::Mul, r)
    };
    let inner = rest.strip_suffix(')')?;
    let (a_s, b_s) = split_bin_args(inner)?;
    let a = parse_mir_rvalue_with_fields(a_s, env, resolve_field)?;
    let b = parse_mir_rvalue_with_fields(b_s, env, resolve_field)?;
    Some((op, a, b))
}

pub(super) fn parse_checked_call<F: Fn(&str) -> Option<CoreExpr>>(
    func: &str,
    args: &[String],
    env: &BTreeMap<u32, CoreExpr>,
    resolve_field: &F,
) -> Option<CoreExpr> {
    if args.len() < 2 {
        return None;
    }
    let is_checked = func.contains("checked_add") || func.contains("checked_sub");
    let is_add = func.contains("checked_add") || func.contains("saturating_add");
    let is_sat = func.contains("saturating_add") || func.contains("saturating_sub");
    if !is_checked && !is_sat {
        return None;
    }
    let impl_ty = extract_checked_impl_type(func);
    let lhs = parse_mir_rvalue_with_fields(&args[0], env, resolve_field)?;
    let rhs = parse_mir_rvalue_with_fields(&args[1], env, resolve_field)?;
    if matches!(impl_ty, None | Some("i64" | "isize")) {
        let op = match (is_checked, is_add) {
            (true, true) => BinaryOp::CheckedAdd,
            (true, false) => BinaryOp::CheckedSub,
            (false, true) => BinaryOp::SaturatingAdd,
            (false, false) => BinaryOp::SaturatingSub,
        };
        return Some(CoreExpr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        });
    }
    let ty_name = impl_ty?;
    if is_sat && let Some(Type::BoundedInt { lo, hi }) = mir_type_to_cir(ty_name) {
        let raw_op = if is_add { BinaryOp::Add } else { BinaryOp::Sub };
        let sum = CoreExpr::Binary {
            op: raw_op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        };
        let lo_e = CoreExpr::Lit(Literal::Int(i128::from(lo)));
        let hi_e = CoreExpr::Lit(Literal::Int(i128::from(hi)));
        return Some(CoreExpr::If {
            cond: Box::new(CoreExpr::Binary {
                op: BinaryOp::Gt,
                lhs: Box::new(sum.clone()),
                rhs: Box::new(hi_e.clone()),
            }),
            then_br: Box::new(hi_e),
            else_br: Box::new(CoreExpr::If {
                cond: Box::new(CoreExpr::Binary {
                    op: BinaryOp::Lt,
                    lhs: Box::new(sum.clone()),
                    rhs: Box::new(lo_e.clone()),
                }),
                then_br: Box::new(lo_e),
                else_br: Box::new(sum),
            }),
        });
    }
    // Non-i64 checked_add/checked_sub: fail closed so CsBuilder marks complete = false.
    None
}

fn extract_checked_impl_type(func: &str) -> Option<&str> {
    if let Some(rest) = func.strip_prefix("core::num::<impl ")
        && let Some(end) = rest.find('>')
    {
        return Some(rest[..end].trim());
    }
    if let Some(pos) = func.find("<impl ")
        && let Some(end) = func[pos + 6..].find('>')
    {
        return Some(func[pos + 6..pos + 6 + end].trim());
    }
    for ty in ["i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64", "isize", "usize"] {
        if func.starts_with(&format!("{ty}::")) || func.contains(&format!("::{ty}::")) {
            return Some(ty);
        }
    }
    None
}

pub(super) fn parse_assert_cond<F: Fn(&str) -> Option<CoreExpr>>(
    cond: &str,
    expected: bool,
    env: &BTreeMap<u32, CoreExpr>,
    overflow_conds: &BTreeMap<u32, CoreExpr>,
    resolve_field: &F,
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
    let expr = parse_mir_rvalue_with_fields(cond, env, resolve_field)?;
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
    parse_mir_rvalue_with_fields(raw, env, &|_| None)
}

pub fn parse_mir_rvalue_with_fields<F: Fn(&str) -> Option<CoreExpr>>(
    raw: &str,
    env: &BTreeMap<u32, CoreExpr>,
    resolve_field: &F,
) -> Option<CoreExpr> {
    let s = raw
        .trim()
        .strip_prefix("copy ")
        .or_else(|| raw.trim().strip_prefix("move "))
        .unwrap_or(raw.trim());

    if let Some(field_expr) = resolve_field(s) {
        return Some(field_expr);
    }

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
            return parse_mir_rvalue_with_fields(rest, env, resolve_field).map(|o| CoreExpr::Unary {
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
            let lhs = parse_mir_rvalue_with_fields(a_s, env, resolve_field)?;
            let rhs = parse_mir_rvalue_with_fields(b_s, env, resolve_field)?;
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
