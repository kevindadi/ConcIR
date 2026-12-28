//! SMT-LIB2 encoder translating `cs` dialect ([`CriticalSection`], [`InitState`])
//! and `spec` dialect ([`VerifyRule`]) obligations into QF_LIA/QF_NIA queries.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write;

use concir_core::expr::{BinaryOp, BuiltinFn, CoreExpr, Literal, UnaryOp};
use concir_core::ty::Type;
use concir_dialects::cs::{CriticalSection, CsExit, CsTerminator, ExitKind, InitState};
use concir_dialects::spec::{VerifyRule, VerifyRuleKind};

/// Injectively map arbitrary ConcIR identifiers (`acct_a.balance`, `a::b`) to valid
/// SMT-LIB2 simple symbols without collisions (`a.b` != `a_b`, `a.b_c` != `a_b.c`).
pub fn sanitize_smt(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    if name.is_empty() || name.as_bytes()[0].is_ascii_digit() {
        out.push_str("_n");
    }
    for ch in name.chars() {
        match ch {
            '_' => out.push_str("_u"),
            '.' => out.push_str("_d"),
            ':' => out.push_str("_c"),
            c if c.is_ascii_alphanumeric() => out.push(c),
            c => {
                for b in c.to_string().as_bytes() {
                    let _ = write!(out, "_x{b:02x}_");
                }
            }
        }
    }
    out
}

fn clean_comment(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect()
}

fn var_sym(name: &str, pre_mode: bool) -> String {
    let prefix = if pre_mode { "pre__" } else { "post__" };
    format!("{prefix}{}", sanitize_smt(name))
}

fn smt_sort(ty: &Type) -> &'static str {
    match ty {
        Type::Bool => "Bool",
        _ => "Int",
    }
}

struct EncodeCtx {
    enum_variants: BTreeMap<String, i128>,
    obligations: Vec<String>,
    record_obligations: bool,
    let_seq: usize,
}

impl Default for EncodeCtx {
    fn default() -> Self {
        Self {
            enum_variants: BTreeMap::new(),
            obligations: Vec::new(),
            record_obligations: true,
            let_seq: 0,
        }
    }
}

impl EncodeCtx {
    fn next_let(&mut self) -> usize {
        let id = self.let_seq;
        self.let_seq += 1;
        id
    }

    fn from_types<'a>(types: impl Iterator<Item = &'a Type>) -> Self {
        let mut ctx = Self::default();
        for ty in types {
            register_enum_variants(ty, &mut ctx.enum_variants);
        }
        ctx
    }
}

fn register_enum_variants(ty: &Type, map: &mut BTreeMap<String, i128>) {
    match ty {
        Type::Enum { variants } => {
            for (idx, v) in variants.iter().enumerate() {
                map.entry(v.clone()).or_insert(idx as i128);
            }
        }
        Type::Struct { fields } => {
            for t in fields.values() {
                register_enum_variants(t, map);
            }
        }
        Type::Array { elem, .. } => register_enum_variants(elem, map),
        _ => {}
    }
}

/// Encode a [`CoreExpr`] into SMT-LIB2 syntax.
pub fn encode_expr(expr: &CoreExpr, pre_mode: bool) -> Result<String, String> {
    let mut ctx = EncodeCtx::default();
    encode_expr_ctx(expr, pre_mode, &mut ctx)
}

fn encode_expr_ctx(expr: &CoreExpr, pre_mode: bool, ctx: &mut EncodeCtx) -> Result<String, String> {
    match expr {
        CoreExpr::Lit(Literal::Bool(b)) => Ok(if *b { "true" } else { "false" }.to_string()),
        CoreExpr::Lit(Literal::Int(n)) => {
            if *n < 0 {
                Ok(format!("(- {})", n.unsigned_abs()))
            } else {
                Ok(n.to_string())
            }
        }
        CoreExpr::Lit(Literal::Str(s)) => Err(format!("string literal '{s}' unsupported in SMT")),
        CoreExpr::Ident(name) => {
            if let Some(&tag) = ctx.enum_variants.get(name) {
                Ok(tag.to_string())
            } else {
                Ok(var_sym(name, pre_mode))
            }
        }
        CoreExpr::Path(segs) => Ok(var_sym(&segs.join("::"), pre_mode)),
        CoreExpr::Field { .. } => {
            let key = flatten_field_key(expr)
                .ok_or_else(|| format!("unsupported field projection '{expr}' in SMT"))?;
            Ok(var_sym(&key, pre_mode))
        }
        CoreExpr::Unary { op, operand } => {
            let inner = encode_expr_ctx(operand, pre_mode, ctx)?;
            Ok(match op {
                UnaryOp::Not => format!("(not {inner})"),
                UnaryOp::Neg => format!("(- {inner})"),
            })
        }
        CoreExpr::Binary { op, lhs, rhs } => {
            let l = encode_expr_ctx(lhs, pre_mode, ctx)?;
            let r = encode_expr_ctx(rhs, pre_mode, ctx)?;
            Ok(match op {
                BinaryOp::And => format!("(and {l} {r})"),
                BinaryOp::Or => format!("(or {l} {r})"),
                BinaryOp::Eq => format!("(= {l} {r})"),
                BinaryOp::Ne => format!("(not (= {l} {r}))"),
                BinaryOp::Lt => format!("(< {l} {r})"),
                BinaryOp::Le => format!("(<= {l} {r})"),
                BinaryOp::Gt => format!("(> {l} {r})"),
                BinaryOp::Ge => format!("(>= {l} {r})"),
                BinaryOp::Add => format!("(+ {l} {r})"),
                BinaryOp::CheckedAdd => {
                    let sum = format!("(+ {l} {r})");
                    if ctx.record_obligations {
                        ctx.obligations.push(format!(
                            "(and (>= {sum} (- 9223372036854775808)) (<= {sum} 9223372036854775807))"
                        ));
                    }
                    sum
                }
                BinaryOp::SaturatingAdd => {
                    let id = ctx.next_let();
                    format!(
                        "(let ((__sa{id} (+ {l} {r}))) (ite (> __sa{id} 9223372036854775807) 9223372036854775807 (ite (< __sa{id} (- 9223372036854775808)) (- 9223372036854775808) __sa{id})))"
                    )
                }
                BinaryOp::Sub => format!("(- {l} {r})"),
                BinaryOp::CheckedSub => {
                    let diff = format!("(- {l} {r})");
                    if ctx.record_obligations {
                        ctx.obligations.push(format!(
                            "(and (>= {diff} (- 9223372036854775808)) (<= {diff} 9223372036854775807))"
                        ));
                    }
                    diff
                }
                BinaryOp::SaturatingSub => {
                    let id = ctx.next_let();
                    format!(
                        "(let ((__ss{id} (- {l} {r}))) (ite (> __ss{id} 9223372036854775807) 9223372036854775807 (ite (< __ss{id} (- 9223372036854775808)) (- 9223372036854775808) __ss{id})))"
                    )
                }
                BinaryOp::Mul => format!("(* {l} {r})"),
                BinaryOp::Div => {
                    let id = ctx.next_let();
                    if ctx.record_obligations {
                        ctx.obligations.push(format!("(not (= {r} 0))"));
                    }
                    format!(
                        "(let ((__dl{id} {l}) (__dr{id} {r})) (ite (>= __dl{id} 0) (div __dl{id} __dr{id}) (- (div (- __dl{id}) __dr{id}))))"
                    )
                }
                BinaryOp::Mod => {
                    let id = ctx.next_let();
                    if ctx.record_obligations {
                        ctx.obligations.push(format!("(not (= {r} 0))"));
                    }
                    format!(
                        "(let ((__ml{id} {l}) (__mr{id} {r})) (ite (>= __ml{id} 0) (mod __ml{id} __mr{id}) (- (mod (- __ml{id}) __mr{id}))))"
                    )
                }
            })
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c = encode_expr_ctx(cond, pre_mode, ctx)?;
            let t = encode_expr_ctx(then_br, pre_mode, ctx)?;
            let e = encode_expr_ctx(else_br, pre_mode, ctx)?;
            Ok(format!("(ite {c} {t} {e})"))
        }
        CoreExpr::Builtin {
            func: BuiltinFn::Pre,
            args,
        } => {
            let inner = args
                .first()
                .ok_or_else(|| "pre(...) requires 1 argument".to_string())?;
            encode_expr_ctx(inner, true, ctx)
        }
        CoreExpr::Builtin { func, .. } => {
            Err(format!("builtin '{}(...)' is not supported in SMT domain queries", func.name()))
        }
        CoreExpr::StructLit { .. } => Err("struct literals unsupported in SMT".to_string()),
    }
}

fn flatten_field_key(expr: &CoreExpr) -> Option<String> {
    match expr {
        CoreExpr::Ident(n) => Some(n.clone()),
        CoreExpr::Path(segs) => Some(segs.join("::")),
        CoreExpr::Field { base, field } => {
            Some(format!("{}.{field}", flatten_field_key(base)?))
        }
        _ => None,
    }
}

/// Collect all dotted/simple field names referenced by `expr`.
pub fn collect_expr_vars(expr: &CoreExpr) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect_vars_rec(expr, &mut out);
    out
}

fn collect_vars_rec(expr: &CoreExpr, out: &mut BTreeSet<String>) {
    match expr {
        CoreExpr::Ident(n) => {
            out.insert(n.clone());
        }
        CoreExpr::Path(segs) => {
            out.insert(segs.join("::"));
        }
        CoreExpr::Field { base, .. } => {
            if let Some(full) = flatten_field_key(expr) {
                out.insert(full);
            } else {
                collect_vars_rec(base, out);
            }
        }
        CoreExpr::Unary { operand, .. } => collect_vars_rec(operand, out),
        CoreExpr::Binary { lhs, rhs, .. } => {
            collect_vars_rec(lhs, out);
            collect_vars_rec(rhs, out);
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_vars_rec(cond, out);
            collect_vars_rec(then_br, out);
            collect_vars_rec(else_br, out);
        }
        CoreExpr::Builtin {
            func: BuiltinFn::Pre,
            args,
        } => {
            for a in args {
                collect_vars_rec(a, out);
            }
        }
        _ => {}
    }
}

/// Rewrite bare field identifiers (`active`) to dotted scope-qualified fields (`pool.active`)
/// when a rule specifies a single `on <lock>` scope and the bare name is absent from `available`
/// while `<lock>.<name>` is present.
pub fn qualify_rule_expr(
    expr: &CoreExpr,
    scope: &[String],
    available: &BTreeSet<String>,
) -> CoreExpr {
    if scope.len() != 1 {
        return expr.clone();
    }
    let lock = &scope[0];
    qualify_rec(expr, lock, available)
}

fn qualify_rec(expr: &CoreExpr, lock: &str, available: &BTreeSet<String>) -> CoreExpr {
    match expr {
        CoreExpr::Ident(name) => {
            if available.contains(name) {
                expr.clone()
            } else {
                let dotted = format!("{lock}.{name}");
                if available.contains(&dotted) {
                    CoreExpr::Field {
                        base: Box::new(CoreExpr::Ident(lock.to_string())),
                        field: name.clone(),
                    }
                } else {
                    expr.clone()
                }
            }
        }
        CoreExpr::Unary { op, operand } => CoreExpr::Unary {
            op: *op,
            operand: Box::new(qualify_rec(operand, lock, available)),
        },
        CoreExpr::Binary { op, lhs, rhs } => CoreExpr::Binary {
            op: *op,
            lhs: Box::new(qualify_rec(lhs, lock, available)),
            rhs: Box::new(qualify_rec(rhs, lock, available)),
        },
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => CoreExpr::If {
            cond: Box::new(qualify_rec(cond, lock, available)),
            then_br: Box::new(qualify_rec(then_br, lock, available)),
            else_br: Box::new(qualify_rec(else_br, lock, available)),
        },
        CoreExpr::Builtin {
            func: BuiltinFn::Pre,
            args,
        } => CoreExpr::Builtin {
            func: BuiltinFn::Pre,
            args: args.iter().map(|a| qualify_rec(a, lock, available)).collect(),
        },
        other => other.clone(),
    }
}

/// Clone `rule`, replacing its domain-invariant expression with `new_expr`.
pub fn with_domain_expr(rule: &VerifyRule, new_expr: CoreExpr) -> VerifyRule {
    let mut out = rule.clone();
    match &mut out.kind {
        VerifyRuleKind::Conserves { expr, .. }
        | VerifyRuleKind::Bounds { expr, .. }
        | VerifyRuleKind::Monotonic { expr, .. }
        | VerifyRuleKind::Invariant { expr, .. } => *expr = new_expr,
        _ => {}
    }
    out
}

/// Extract the rule expression if this rule is an SMT-checkable domain obligation.
pub fn rule_domain_expr(rule: &VerifyRule) -> Option<&CoreExpr> {
    match &rule.kind {
        VerifyRuleKind::Conserves { expr, .. }
        | VerifyRuleKind::Bounds { expr, .. }
        | VerifyRuleKind::Monotonic { expr, .. }
        | VerifyRuleKind::Invariant { expr, .. } => Some(expr),
        _ => None,
    }
}

fn infer_expr_sort(expr: &CoreExpr, known: &BTreeMap<String, &'static str>) -> Option<&'static str> {
    match expr {
        CoreExpr::Lit(Literal::Bool(_)) => Some("Bool"),
        CoreExpr::Lit(Literal::Int(_)) => Some("Int"),
        CoreExpr::Ident(n) => known.get(n).copied(),
        CoreExpr::Path(segs) => known.get(&segs.join("::")).copied(),
        CoreExpr::Field { .. } => flatten_field_key(expr).and_then(|k| known.get(&k).copied()),
        CoreExpr::Unary { op: UnaryOp::Not, .. } => Some("Bool"),
        CoreExpr::Unary { op: UnaryOp::Neg, .. } => Some("Int"),
        CoreExpr::Binary { op, .. } => {
            if op.is_logical() || op.is_comparison() {
                Some("Bool")
            } else {
                Some("Int")
            }
        }
        CoreExpr::If {
            then_br, else_br, ..
        } => infer_expr_sort(then_br, known).or_else(|| infer_expr_sort(else_br, known)),
        CoreExpr::Builtin {
            func: BuiltinFn::Pre,
            args,
        } => args.first().and_then(|a| infer_expr_sort(a, known)),
        _ => None,
    }
}

fn collect_free_sorts(
    expr: &CoreExpr,
    expected: Option<&'static str>,
    known: &BTreeMap<String, &'static str>,
    out: &mut BTreeMap<String, &'static str>,
) -> Result<(), String> {
    match expr {
        CoreExpr::Ident(n) => {
            if let Some(s) = expected
                && !known.contains_key(n)
            {
                if let Some(&prev) = out.get(n)
                    && prev != s
                {
                    return Err(format!("conflicting SMT sorts for '{n}': {prev} vs {s}"));
                }
                out.insert(n.clone(), s);
            }
        }
        CoreExpr::Path(segs) => {
            let key = segs.join("::");
            if let Some(s) = expected
                && !known.contains_key(&key)
            {
                if let Some(&prev) = out.get(&key)
                    && prev != s
                {
                    return Err(format!("conflicting SMT sorts for '{key}': {prev} vs {s}"));
                }
                out.insert(key, s);
            }
        }
        CoreExpr::Field { .. } => {
            if let Some(key) = flatten_field_key(expr)
                && let Some(s) = expected
                && !known.contains_key(&key)
            {
                if let Some(&prev) = out.get(&key)
                    && prev != s
                {
                    return Err(format!("conflicting SMT sorts for '{key}': {prev} vs {s}"));
                }
                out.insert(key, s);
            }
        }
        CoreExpr::Unary { op, operand } => {
            let exp = match op {
                UnaryOp::Not => Some("Bool"),
                UnaryOp::Neg => Some("Int"),
            };
            collect_free_sorts(operand, exp, known, out)?;
        }
        CoreExpr::Binary { op, lhs, rhs } => {
            if op.is_logical() {
                collect_free_sorts(lhs, Some("Bool"), known, out)?;
                collect_free_sorts(rhs, Some("Bool"), known, out)?;
            } else if op.is_arithmetic() || matches!(op, BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge) {
                collect_free_sorts(lhs, Some("Int"), known, out)?;
                collect_free_sorts(rhs, Some("Int"), known, out)?;
            } else {
                // Eq / Ne: propagate whichever side has a known sort.
                let ls = infer_expr_sort(lhs, known).or_else(|| {
                    if let CoreExpr::Ident(n) = lhs.as_ref() {
                        out.get(n).copied()
                    } else {
                        None
                    }
                });
                let rs = infer_expr_sort(rhs, known).or_else(|| {
                    if let CoreExpr::Ident(n) = rhs.as_ref() {
                        out.get(n).copied()
                    } else {
                        None
                    }
                });
                let sort = ls.or(rs);
                collect_free_sorts(lhs, sort, known, out)?;
                collect_free_sorts(rhs, sort, known, out)?;
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            collect_free_sorts(cond, Some("Bool"), known, out)?;
            collect_free_sorts(then_br, expected, known, out)?;
            collect_free_sorts(else_br, expected, known, out)?;
        }
        CoreExpr::Builtin {
            func: BuiltinFn::Pre,
            args,
        } => {
            for a in args {
                collect_free_sorts(a, expected, known, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_machine_int_range(lo: i64, hi: i64) -> bool {
    (lo == i8::MIN as i64 && hi == i8::MAX as i64)
        || (lo == 0 && hi == u8::MAX as i64)
        || (lo == i16::MIN as i64 && hi == i16::MAX as i64)
        || (lo == 0 && hi == u16::MAX as i64)
        || (lo == i32::MIN as i64 && hi == i32::MAX as i64)
        || (lo == 0 && hi == u32::MAX as i64)
        || (lo == i64::MIN && hi == i64::MAX)
        || (lo == 0 && hi == i64::MAX)
}

/// Encode the base-case initialization query `I(init)` for one [`InitState`].
pub fn encode_init_query(init: &InitState, rule: &VerifyRule) -> Result<String, String> {
    let expr = rule_domain_expr(rule)
        .ok_or_else(|| "rule is not a domain invariant".to_string())?;
    if expr.contains_pre() {
        return Err("relational rule with pre(...) has no init obligation".to_string());
    }
    let mut smt = String::new();
    let _ = writeln!(
        smt,
        "; InitState check for rule '{}' on lock '{}'",
        clean_comment(&rule.stable_key()),
        clean_comment(&init.lock)
    );
    let _ = writeln!(smt, "(set-option :produce-models true)");
    let mut known: BTreeMap<String, &'static str> = BTreeMap::new();
    for (k, val_expr) in &init.values {
        let sort = infer_expr_sort(val_expr, &known).unwrap_or("Int");
        known.insert(k.clone(), sort);
    }
    // Re-pass once so forward-referenced bool fields resolve cleanly.
    for (k, val_expr) in &init.values {
        if let Some(sort) = infer_expr_sort(val_expr, &known) {
            known.insert(k.clone(), sort);
        }
    }
    let mut ctx = EncodeCtx::default();
    let mut free_sorts: BTreeMap<String, &'static str> = BTreeMap::new();
    for val_expr in init.values.values() {
        collect_free_sorts(val_expr, None, &known, &mut free_sorts)?;
    }
    collect_free_sorts(expr, Some("Bool"), &known, &mut free_sorts)?;
    for k in init.values.keys() {
        let sort = known.get(k).copied().unwrap_or("Int");
        let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(k, false));
    }
    for (k, sort) in &free_sorts {
        if !init.values.contains_key(k) {
            let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(k, false));
        }
    }
    // Declare all constants before emitting any assertions.
    for (k, val_expr) in &init.values {
        let enc = encode_expr_ctx(val_expr, false, &mut ctx)?;
        let _ = writeln!(smt, "(assert (= {} {enc}))", var_sym(k, false));
    }
    let enc_rule = encode_expr_ctx(expr, false, &mut ctx)?;
    if ctx.obligations.is_empty() {
        let _ = writeln!(smt, "(assert (not {enc_rule}))");
    } else {
        let all_ok = format!("(and {} {enc_rule})", ctx.obligations.join(" "));
        let _ = writeln!(smt, "(assert (not {all_ok}))");
    }
    smt.push_str("(check-sat)\n");
    Ok(smt)
}

/// Enumerate all acyclic paths through `section` and encode one SMT-LIB2 inductive query per exit path.
pub fn encode_section_exit_queries(
    section: &CriticalSection,
    rule: &VerifyRule,
) -> Result<Vec<(ExitKind, String)>, String> {
    let expr = rule_domain_expr(rule)
        .ok_or_else(|| "rule is not a domain invariant".to_string())?;
    if section.blocks.is_empty() {
        return Err(format!(
            "critical section '{}' has empty CFG",
            section.function
        ));
    }
    let mut paths: Vec<(Vec<CoreExpr>, &CsExit)> = Vec::new();
    let mut visited = HashSet::new();
    enumerate_paths(section, 0, Vec::new(), &mut visited, &mut paths)?;
    if paths.is_empty() {
        return Err(format!(
            "critical section '{}' yielded no acyclic exit paths",
            section.function
        ));
    }

    let is_inductive_state_rule = !expr.contains_pre();
    let mut queries = Vec::with_capacity(paths.len());
    for (path_conds, exit) in paths {
        let mut ctx = EncodeCtx::from_types(section.inputs.values());
        let mut known: BTreeMap<String, &'static str> = section
            .inputs
            .iter()
            .map(|(k, ty)| (k.clone(), smt_sort(ty)))
            .collect();
        for variant in ctx.enum_variants.keys() {
            known.entry(variant.clone()).or_insert("Int");
        }
        let mut free_sorts: BTreeMap<String, &'static str> = BTreeMap::new();
        for cond in &path_conds {
            collect_free_sorts(cond, Some("Bool"), &known, &mut free_sorts)?;
            for v in collect_expr_vars(cond) {
                if !known.contains_key(&v)
                    && !free_sorts.contains_key(&v)
                    && v.starts_with("__branch_ok")
                {
                    free_sorts.insert(v, "Bool");
                }
            }
        }
        for (k, rhs) in &exit.post {
            let exp = known.get(k).copied();
            collect_free_sorts(rhs, exp, &known, &mut free_sorts)?;
        }
        collect_free_sorts(expr, Some("Bool"), &known, &mut free_sorts)?;

        // Fail closed on any undeclared free symbol whose sort could not be inferred.
        let mut all_referenced = BTreeSet::new();
        for cond in &path_conds {
            all_referenced.extend(collect_expr_vars(cond));
        }
        for rhs in exit.post.values() {
            all_referenced.extend(collect_expr_vars(rhs));
        }
        all_referenced.extend(collect_expr_vars(expr));
        for v in all_referenced {
            if !known.contains_key(&v) && !free_sorts.contains_key(&v) {
                if v.starts_with("__") {
                    free_sorts.insert(v, "Bool");
                } else {
                    return Err(format!(
                        "cannot determine SMT sort for free symbol '{v}' in section '{}'",
                        section.function
                    ));
                }
            }
        }

        let mut smt = String::new();
        let _ = writeln!(
            smt,
            "; Section '{}' ({:?}) check for rule '{}'",
            clean_comment(&section.function),
            exit.kind,
            clean_comment(&rule.stable_key())
        );
        let _ = writeln!(smt, "(set-option :produce-models true)");
        for (k, ty) in &section.inputs {
            let sort = smt_sort(ty);
            let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(k, true));
            let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(k, false));
        }
        for (v, sort) in &free_sorts {
            let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(v, true));
            if expr.contains_pre() || collect_expr_vars(expr).contains(v) {
                let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(v, false));
            }
        }
        // Assert only physical machine-integer bounds (never unproven narrow `.cir` BoundedInt ranges)
        // plus valid enum tag domains for both relational and non-relational rules.
        for (k, ty) in &section.inputs {
            match ty {
                Type::BoundedInt { lo, hi } if is_machine_int_range(*lo, *hi) => {
                    let sym = var_sym(k, true);
                    let lo_s = encode_expr_ctx(&CoreExpr::Lit(Literal::Int(i128::from(*lo))), false, &mut ctx)?;
                    let hi_s = encode_expr_ctx(&CoreExpr::Lit(Literal::Int(i128::from(*hi))), false, &mut ctx)?;
                    let _ = writeln!(smt, "(assert (and (>= {sym} {lo_s}) (<= {sym} {hi_s})))");
                }
                Type::Enum { variants } if !variants.is_empty() => {
                    let sym = var_sym(k, true);
                    let hi = (variants.len() - 1) as i128;
                    let _ = writeln!(smt, "(assert (and (>= {sym} 0) (<= {sym} {hi})))");
                }
                _ => {}
            }
        }
        if is_inductive_state_rule {
            // Non-relational rules (`Invariant`, `Bounds`): assume inductive hypothesis `I(pre)`.
            let prev_rec = ctx.record_obligations;
            ctx.record_obligations = false;
            let pre_inv = encode_expr_ctx(expr, true, &mut ctx)?;
            ctx.record_obligations = prev_rec;
            let _ = writeln!(smt, "(assert {pre_inv})");
        }
        for cond in &path_conds {
            let enc_c = encode_expr_ctx(cond, true, &mut ctx)?;
            let _ = writeln!(smt, "(assert {enc_c})");
        }
        // Frame conditions: updated keys take exit.post expression, untouched keys preserve pre value.
        let post_map: &BTreeMap<String, CoreExpr> = &exit.post;
        for k in section.inputs.keys() {
            let post_sym = var_sym(k, false);
            if let Some(rhs) = post_map.get(k) {
                let enc_rhs = encode_expr_ctx(rhs, true, &mut ctx)?;
                let _ = writeln!(smt, "(assert (= {post_sym} {enc_rhs}))");
            } else {
                let pre_sym = var_sym(k, true);
                let _ = writeln!(smt, "(assert (= {post_sym} {pre_sym}))");
            }
        }
        // Keep free symbols stable between pre and post unless mutated.
        for v in free_sorts.keys() {
            if expr.contains_pre() || collect_expr_vars(expr).contains(v) {
                let _ = writeln!(smt, "(assert (= {} {}))", var_sym(v, false), var_sym(v, true));
            }
        }
        let enc_post = encode_expr_ctx(expr, false, &mut ctx)?;
        if ctx.obligations.is_empty() {
            let _ = writeln!(smt, "(assert (not {enc_post}))");
        } else {
            let all_ok = format!("(and {} {enc_post})", ctx.obligations.join(" "));
            let _ = writeln!(smt, "(assert (not {all_ok}))");
        }
        smt.push_str("(check-sat)\n");
        queries.push((exit.kind, smt));
    }
    Ok(queries)
}

fn enumerate_paths<'a>(
    section: &'a CriticalSection,
    bb: u32,
    conds: Vec<CoreExpr>,
    visited: &mut HashSet<u32>,
    out: &mut Vec<(Vec<CoreExpr>, &'a CsExit)>,
) -> Result<(), String> {
    let Some(block) = section.blocks.get(bb as usize) else {
        return Err(format!(
            "critical section '{}' references out-of-bounds block bb{bb}",
            section.function
        ));
    };
    if !visited.insert(bb) {
        return Err(format!(
            "critical section '{}' contains cycle at bb{bb}",
            section.function
        ));
    }
    match &block.terminator {
        CsTerminator::Goto { target } => {
            enumerate_paths(section, *target, conds, visited, out)?;
        }
        CsTerminator::Assume { cond, target } => {
            let mut next_conds = conds;
            next_conds.push(cond.clone());
            enumerate_paths(section, *target, next_conds, visited, out)?;
        }
        CsTerminator::Branch {
            cond,
            then_bb,
            else_bb,
        } => {
            let mut then_conds = conds.clone();
            then_conds.push(cond.clone());
            enumerate_paths(section, *then_bb, then_conds, visited, out)?;

            let mut else_conds = conds;
            else_conds.push(CoreExpr::Unary {
                op: UnaryOp::Not,
                operand: Box::new(cond.clone()),
            });
            enumerate_paths(section, *else_bb, else_conds, visited, out)?;
        }
        CsTerminator::Exit(exit) => {
            out.push((conds, exit));
        }
    }
    visited.remove(&bb);
    Ok(())
}
