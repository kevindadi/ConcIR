//! SMT-LIB2 encoder translating `cs` dialect ([`CriticalSection`], [`InitState`])
//! and `spec` dialect ([`VerifyRule`]) obligations into QF_LIA/QF_NIA queries.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write;

use concir_core::expr::{BinaryOp, BuiltinFn, CoreExpr, Literal, UnaryOp};
use concir_core::ty::Type;
use concir_dialects::cs::{CriticalSection, CsExit, CsTerminator, ExitKind, InitState};
use concir_dialects::spec::{VerifyRule, VerifyRuleKind};

/// Map dotted field names (`acct_a.balance`) to valid SMT-LIB2 identifiers (`acct_a__balance`).
pub fn sanitize_smt(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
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

/// Encode a [`CoreExpr`] into SMT-LIB2 syntax.
pub fn encode_expr(expr: &CoreExpr, pre_mode: bool) -> Result<String, String> {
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
        CoreExpr::Ident(name) => Ok(var_sym(name, pre_mode)),
        CoreExpr::Path(segs) => Ok(var_sym(&segs.join("__"), pre_mode)),
        CoreExpr::Field { base, field } => {
            let key = format!("{base}.{field}");
            Ok(var_sym(&key, pre_mode))
        }
        CoreExpr::Unary { op, operand } => {
            let inner = encode_expr(operand, pre_mode)?;
            Ok(match op {
                UnaryOp::Not => format!("(not {inner})"),
                UnaryOp::Neg => format!("(- {inner})"),
            })
        }
        CoreExpr::Binary { op, lhs, rhs } => {
            let l = encode_expr(lhs, pre_mode)?;
            let r = encode_expr(rhs, pre_mode)?;
            Ok(match op {
                BinaryOp::And => format!("(and {l} {r})"),
                BinaryOp::Or => format!("(or {l} {r})"),
                BinaryOp::Eq => format!("(= {l} {r})"),
                BinaryOp::Ne => format!("(not (= {l} {r}))"),
                BinaryOp::Lt => format!("(< {l} {r})"),
                BinaryOp::Le => format!("(<= {l} {r})"),
                BinaryOp::Gt => format!("(> {l} {r})"),
                BinaryOp::Ge => format!("(>= {l} {r})"),
                BinaryOp::Add | BinaryOp::CheckedAdd | BinaryOp::SaturatingAdd => {
                    format!("(+ {l} {r})")
                }
                BinaryOp::Sub | BinaryOp::CheckedSub => format!("(- {l} {r})"),
                BinaryOp::SaturatingSub => format!("(ite (>= (- {l} {r}) 0) (- {l} {r}) 0)"),
                BinaryOp::Mul => format!("(* {l} {r})"),
                BinaryOp::Div => format!("(div {l} {r})"),
                BinaryOp::Mod => format!("(mod {l} {r})"),
            })
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let c = encode_expr(cond, pre_mode)?;
            let t = encode_expr(then_br, pre_mode)?;
            let e = encode_expr(else_br, pre_mode)?;
            Ok(format!("(ite {c} {t} {e})"))
        }
        CoreExpr::Builtin {
            func: BuiltinFn::Pre,
            args,
        } => {
            let inner = args
                .first()
                .ok_or_else(|| "pre(...) requires 1 argument".to_string())?;
            encode_expr(inner, true)
        }
        CoreExpr::Builtin { func, .. } => {
            Err(format!("builtin '{}(...)' is not supported in SMT domain queries", func.name()))
        }
        CoreExpr::StructLit { .. } => Err("struct literals unsupported in SMT".to_string()),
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
        CoreExpr::Field { base, field } => {
            if let CoreExpr::Ident(root) = base.as_ref() {
                out.insert(format!("{root}.{field}"));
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

/// Encode the base-case initialization query `I(init)` for one [`InitState`].
pub fn encode_init_query(init: &InitState, rule: &VerifyRule) -> Result<String, String> {
    let expr = rule_domain_expr(rule)
        .ok_or_else(|| "rule is not a domain invariant".to_string())?;
    if expr.contains_pre() {
        return Err("relational rule with pre(...) has no init obligation".to_string());
    }
    let mut smt = String::new();
    let _ = writeln!(smt, "; InitState check for rule '{}' on lock '{}'", rule.stable_key(), init.lock);
    let _ = writeln!(smt, "(set-option :produce-models true)");
    for (k, val_expr) in &init.values {
        let sort = match val_expr {
            CoreExpr::Lit(Literal::Bool(_)) => "Bool",
            _ => "Int",
        };
        let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(k, false));
        let enc = encode_expr(val_expr, false)?;
        let _ = writeln!(smt, "(assert (= {} {enc}))", var_sym(k, false));
    }
    let enc_rule = encode_expr(expr, false)?;
    let _ = writeln!(smt, "(assert (not {enc_rule}))");
    smt.push_str("(check-sat)\n(get-model)\n");
    Ok(smt)
}

/// Enumerate all acyclic paths through `section` and encode one SMT-LIB2 inductive query per exit path.
pub fn encode_section_exit_queries(
    section: &CriticalSection,
    rule: &VerifyRule,
) -> Result<Vec<(ExitKind, String)>, String> {
    let expr = rule_domain_expr(rule)
        .ok_or_else(|| "rule is not a domain invariant".to_string())?;
    let mut paths: Vec<(Vec<CoreExpr>, &CsExit)> = Vec::new();
    let mut visited = HashSet::new();
    enumerate_paths(section, 0, Vec::new(), &mut visited, &mut paths);

    let is_inductive_state_rule = !expr.contains_pre();
    let mut queries = Vec::with_capacity(paths.len());
    for (path_conds, exit) in paths {
        let mut smt = String::new();
        let _ = writeln!(
            smt,
            "; Section '{}' ({:?}) check for rule '{}'",
            section.function,
            exit.kind,
            rule.stable_key()
        );
        let _ = writeln!(smt, "(set-option :produce-models true)");
        for (k, ty) in &section.inputs {
            let sort = smt_sort(ty);
            let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(k, true));
            let _ = writeln!(smt, "(declare-const {} {sort})", var_sym(k, false));
        }
        // Assert declared bounded domains for relational rules (which lack `I(pre)`),
        // and machine-integer bounds for non-relational rules so overflow checks stay in-range.
        if !is_inductive_state_rule {
            for (k, ty) in &section.inputs {
                if let Type::BoundedInt { lo, hi } = ty {
                    let sym = var_sym(k, true);
                    let lo_s = encode_expr(&CoreExpr::Lit(Literal::Int(i128::from(*lo))), false)?;
                    let hi_s = encode_expr(&CoreExpr::Lit(Literal::Int(i128::from(*hi))), false)?;
                    let _ = writeln!(smt, "(assert (and (>= {sym} {lo_s}) (<= {sym} {hi_s})))");
                }
            }
        } else {
            for (k, ty) in &section.inputs {
                if let Type::BoundedInt { lo, hi } = ty
                    && ((*lo == i64::MIN && *hi == i64::MAX) || (*lo == 0 && *hi == i64::MAX))
                {
                    let sym = var_sym(k, true);
                    let lo_s = encode_expr(&CoreExpr::Lit(Literal::Int(i128::from(*lo))), false)?;
                    let hi_s = encode_expr(&CoreExpr::Lit(Literal::Int(i128::from(*hi))), false)?;
                    let _ = writeln!(smt, "(assert (and (>= {sym} {lo_s}) (<= {sym} {hi_s})))");
                }
            }
            // Non-relational rules (`Invariant`, `Bounds`): assume inductive hypothesis `I(pre)`.
            let pre_inv = encode_expr(expr, true)?;
            let _ = writeln!(smt, "(assert {pre_inv})");
        }
        // Declare any synthetic boolean path-condition symbols (e.g. `__try_ok`) not in `section.inputs`.
        let mut extra_bools = BTreeSet::new();
        for cond in &path_conds {
            for v in collect_expr_vars(cond) {
                if !section.inputs.contains_key(&v) {
                    extra_bools.insert(v);
                }
            }
        }
        for v in extra_bools {
            let _ = writeln!(smt, "(declare-const {} Bool)", var_sym(&v, true));
        }
        for cond in &path_conds {
            let enc_c = encode_expr(cond, true)?;
            let _ = writeln!(smt, "(assert {enc_c})");
        }
        // Frame conditions: updated keys take exit.post expression, untouched keys preserve pre value.
        let post_map: &BTreeMap<String, CoreExpr> = &exit.post;
        for k in section.inputs.keys() {
            let post_sym = var_sym(k, false);
            if let Some(rhs) = post_map.get(k) {
                let enc_rhs = encode_expr(rhs, true)?;
                let _ = writeln!(smt, "(assert (= {post_sym} {enc_rhs}))");
            } else {
                let pre_sym = var_sym(k, true);
                let _ = writeln!(smt, "(assert (= {post_sym} {pre_sym}))");
            }
        }
        let enc_post = encode_expr(expr, false)?;
        let _ = writeln!(smt, "(assert (not {enc_post}))");
        smt.push_str("(check-sat)\n(get-model)\n");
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
) {
    let Some(block) = section.blocks.get(bb as usize) else {
        return;
    };
    if !visited.insert(bb) {
        return;
    }
    match &block.terminator {
        CsTerminator::Goto { target } => {
            enumerate_paths(section, *target, conds, visited, out);
        }
        CsTerminator::Branch {
            cond,
            then_bb,
            else_bb,
        } => {
            let mut then_conds = conds.clone();
            then_conds.push(cond.clone());
            enumerate_paths(section, *then_bb, then_conds, visited, out);

            let mut else_conds = conds;
            else_conds.push(CoreExpr::Unary {
                op: UnaryOp::Not,
                operand: Box::new(cond.clone()),
            });
            enumerate_paths(section, *else_bb, else_conds, visited, out);
        }
        CsTerminator::Exit(exit) => {
            out.push((conds, exit));
        }
    }
    visited.remove(&bb);
}
