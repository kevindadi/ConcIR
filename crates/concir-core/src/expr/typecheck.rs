//! Static type checking for [`CoreExpr`].

use crate::ty::Type;

use super::{BinaryOp, BuiltinFn, CoreExpr, Literal, UnaryOp};

/// Symbol and resource typing environment consulted while checking a [`CoreExpr`].
pub trait TypeEnv {
    fn lookup_var(&self, name: &str) -> Option<Type>;

    fn lookup_path(&self, path: &[String]) -> Option<Type> {
        self.lookup_var(&path.join("::"))
    }

    fn lookup_enum_variant(&self, _name: &str) -> Option<Type> {
        None
    }

    fn is_known_task(&self, _name: &str) -> bool {
        true
    }

    fn is_known_lock(&self, _name: &str) -> bool {
        true
    }

    fn is_known_milestone(&self, _name: &str) -> bool {
        true
    }

    fn is_known_channel(&self, _name: &str) -> bool {
        true
    }

    fn resolve_type_name(&self, _name: &str) -> Option<Type> {
        None
    }
}

/// Infer and validate the [`Type`] of `expr` under `env`.
pub fn typecheck_expr(expr: &CoreExpr, env: &dyn TypeEnv) -> Result<Type, String> {
    match expr {
        CoreExpr::Lit(Literal::Bool(_)) => Ok(Type::Bool),
        CoreExpr::Lit(Literal::Int(_)) => Ok(Type::Int),
        CoreExpr::Lit(Literal::Str(_)) => Ok(Type::Opaque {
            description: "string literal".to_string(),
        }),
        CoreExpr::Ident(name) => {
            if let Some(ty) = env.lookup_var(name) {
                return Ok(expand_named(ty, env));
            }
            if let Some(ty) = env.lookup_enum_variant(name) {
                return Ok(expand_named(ty, env));
            }
            Err(format!("unknown identifier '{name}'"))
        }
        CoreExpr::Path(segs) => {
            if let Some(ty) = env.lookup_path(segs) {
                return Ok(expand_named(ty, env));
            }
            Err(format!("unknown path '{}'", segs.join("::")))
        }
        CoreExpr::Field { base, field } => {
            let base_ty = expand_named(typecheck_expr(base, env)?, env);
            match base_ty {
                Type::Struct { fields } => fields
                    .get(field)
                    .cloned()
                    .map(|t| expand_named(t, env))
                    .ok_or_else(|| format!("struct has no field '{field}'")),
                Type::Opaque { .. } => Ok(Type::Opaque {
                    description: format!("field '{field}' on opaque value"),
                }),
                other => Err(format!("cannot project field '{field}' on type {other}")),
            }
        }
        CoreExpr::StructLit { fields } => {
            let mut map = std::collections::BTreeMap::new();
            for (k, v) in fields {
                if map.contains_key(k) {
                    return Err(format!("duplicate field '{k}' in struct literal"));
                }
                map.insert(k.clone(), expand_named(typecheck_expr(v, env)?, env));
            }
            if map.is_empty() {
                return Err("struct literal must declare at least one field".to_string());
            }
            Ok(Type::Struct { fields: map })
        }
        CoreExpr::Unary { op, operand } => {
            let inner = expand_named(typecheck_expr(operand, env)?, env);
            match op {
                UnaryOp::Neg => {
                    if inner.is_numeric() {
                        Ok(Type::Int)
                    } else {
                        Err(format!("unary '-' requires numeric operand, got {inner}"))
                    }
                }
                UnaryOp::Not => {
                    if inner.is_bool() {
                        Ok(Type::Bool)
                    } else {
                        Err(format!("unary '!' requires Bool operand, got {inner}"))
                    }
                }
            }
        }
        CoreExpr::Binary { op, lhs, rhs } => {
            let lt = expand_named(typecheck_expr(lhs, env)?, env);
            let rt = expand_named(typecheck_expr(rhs, env)?, env);
            if op.is_logical() {
                if lt.is_bool() && rt.is_bool() {
                    return Ok(Type::Bool);
                }
                return Err(format!(
                    "logical operator '{}' requires Bool operands, got {lt} and {rt}",
                    op.symbol()
                ));
            }
            if op.is_arithmetic() {
                if lt.is_numeric() && rt.is_numeric() {
                    return Ok(Type::Int);
                }
                return Err(format!(
                    "arithmetic operator '{}' requires numeric operands, got {lt} and {rt}",
                    op.symbol()
                ));
            }
            match op {
                BinaryOp::Eq | BinaryOp::Ne => {
                    if join_types(&lt, &rt, env).is_some() {
                        Ok(Type::Bool)
                    } else {
                        Err(format!(
                            "equality '{}' operand mismatch: {lt} vs {rt}",
                            op.symbol()
                        ))
                    }
                }
                _ => {
                    if lt.is_numeric() && rt.is_numeric() {
                        Ok(Type::Bool)
                    } else {
                        Err(format!(
                            "ordering operator '{}' requires numeric operands, got {lt} and {rt}",
                            op.symbol()
                        ))
                    }
                }
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => {
            let ct = expand_named(typecheck_expr(cond, env)?, env);
            if !ct.is_bool() {
                return Err(format!("if condition must be Bool, got {ct}"));
            }
            let tt = expand_named(typecheck_expr(then_br, env)?, env);
            let et = expand_named(typecheck_expr(else_br, env)?, env);
            join_types(&tt, &et, env)
                .ok_or_else(|| format!("if branches have incompatible types: {tt} vs {et}"))
        }
        CoreExpr::Builtin { func, args } => typecheck_builtin(*func, args, env),
    }
}

fn typecheck_builtin(
    func: BuiltinFn,
    args: &[CoreExpr],
    env: &dyn TypeEnv,
) -> Result<Type, String> {
    if args.len() != 1 {
        return Err(format!("builtin '{}' expects 1 argument", func.name()));
    }
    let arg = &args[0];
    match func {
        BuiltinFn::Pre => typecheck_expr(arg, env),
        BuiltinFn::Done => {
            let name = arg
                .as_dotted_or_path_name()
                .ok_or_else(|| "done(...) expects a task identifier or path".to_string())?;
            if env.is_known_task(&name) {
                Ok(Type::Bool)
            } else {
                Err(format!("unknown task '{name}' in done(...)"))
            }
        }
        BuiltinFn::Held => {
            let name = arg
                .as_dotted_or_path_name()
                .ok_or_else(|| "held(...) expects a lock identifier or path".to_string())?;
            if env.is_known_lock(&name) {
                Ok(Type::Bool)
            } else {
                Err(format!("unknown lock '{name}' in held(...)"))
            }
        }
        BuiltinFn::Emitted => {
            let name = arg
                .as_dotted_or_path_name()
                .ok_or_else(|| "emitted(...) expects a milestone identifier or path".to_string())?;
            if env.is_known_milestone(&name) {
                Ok(Type::Bool)
            } else {
                Err(format!("unknown milestone '{name}' in emitted(...)"))
            }
        }
        BuiltinFn::Len => {
            if let Some(name) = arg.as_dotted_or_path_name()
                && env.is_known_channel(&name)
            {
                return Ok(Type::Int);
            }
            match expand_named(typecheck_expr(arg, env)?, env) {
                Type::Array { .. } => Ok(Type::Int),
                other => Err(format!("len(...) expects channel or array, got {other}")),
            }
        }
    }
}

fn expand_named(mut ty: Type, env: &dyn TypeEnv) -> Type {
    let mut visited = std::collections::HashSet::new();
    while let Type::Named(ref name) = ty {
        if !visited.insert(name.clone()) {
            break;
        }
        let Some(next) = env.resolve_type_name(name) else {
            break;
        };
        ty = next;
    }
    ty
}

fn join_types(lhs: &Type, rhs: &Type, env: &dyn TypeEnv) -> Option<Type> {
    let l = expand_named(lhs.clone(), env);
    let r = expand_named(rhs.clone(), env);
    if l == r {
        return Some(l);
    }
    match (l, r) {
        (
            Type::BoundedInt { lo: l1, hi: h1 },
            Type::BoundedInt { lo: l2, hi: h2 },
        ) => Some(Type::BoundedInt {
            lo: l1.min(l2),
            hi: h1.max(h2),
        }),
        (l, r) if l.is_numeric() && r.is_numeric() => Some(Type::Int),
        (Type::Struct { fields: lf }, Type::Struct { fields: rf }) => {
            if lf.len() != rf.len() || !lf.keys().all(|k| rf.contains_key(k)) {
                return None;
            }
            let mut joined = std::collections::BTreeMap::new();
            for (k, lt) in &lf {
                let rt = &rf[k];
                joined.insert(k.clone(), join_types(lt, rt, env)?);
            }
            Some(Type::Struct { fields: joined })
        }
        (Type::Array { elem: le, len: ll }, Type::Array { elem: re, len: rl }) if ll == rl => {
            let elem = join_types(&le, &re, env)?;
            Some(Type::Array {
                elem: Box::new(elem),
                len: ll,
            })
        }
        _ => None,
    }
}
