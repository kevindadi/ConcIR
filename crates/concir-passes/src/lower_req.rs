//! Lower the `req` dialect ([`SpecDecl`]) into a `unipn-ir/1` [`PnModule`].

use std::collections::{BTreeMap, BTreeSet};

use concir_core::interfaces::{ActionLabel, DialectVerifier};
use concir_core::loc::Location;
use concir_core::verdict::{Diagnostic, Severity};
use concir_dialects::req::{RuleStmt, SpecDecl};
use concir_pn::{ArcDir, PlaceRole, PnModule, PnUpdate, Profile, RwFootprint};

/// Lower an abstract requirement specification (`SpecDecl`) into an exact
/// `PnModule` with profiles `{Pt, Color, Data}`.
pub fn lower_req_to_pn(spec: &SpecDecl) -> Result<PnModule, Vec<Diagnostic>> {
    let pre = spec.verify_dialect();
    if pre.iter().any(|d| d.severity == Severity::Error) {
        return Err(pre);
    }

    let mut net = PnModule::new(
        spec.name.clone(),
        [Profile::Pt, Profile::Color, Profile::Data],
    );
    net.declared_milestones = spec.milestones.iter().map(|m| m.name.clone()).collect();

    for sv in &spec.states {
        net.add_var(sv.name.clone(), sv.ty.clone(), sv.init.clone(), sv.loc.clone());
    }

    for role in &spec.roles {
        let mut from_states: BTreeSet<&str> = BTreeSet::new();
        let mut all_states: Vec<&str> = Vec::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for rule in &role.rules {
            from_states.insert(rule.from.as_str());
            if seen.insert(rule.from.as_str()) {
                all_states.push(rule.from.as_str());
            }
            if seen.insert(rule.to.as_str()) {
                all_states.push(rule.to.as_str());
            }
        }
        let init_state = role.rules.first().map(|r| r.from.as_str());

        let mut place_of: BTreeMap<&str, usize> = BTreeMap::new();
        for st in all_states {
            let role_kind = if from_states.contains(st) {
                PlaceRole::Control
            } else {
                PlaceRole::ControlEnd
            };
            let init_tokens = if init_state == Some(st) {
                role.instances
            } else {
                0
            };
            let pid = net.add_place(
                format!("{}::{st}", role.name),
                role_kind,
                Some(role.name.clone()),
                init_tokens,
                None,
                role.loc.clone(),
            );
            place_of.insert(st, pid);
        }

        for (idx, rule) in role.rules.iter().enumerate() {
            let mut env: BTreeMap<String, concir_core::expr::CoreExpr> = BTreeMap::new();
            let mut pending_updates: BTreeMap<String, concir_core::expr::CoreExpr> =
                BTreeMap::new();
            let mut reads = Vec::new();
            let mut writes = Vec::new();
            if let Some(g) = &rule.guard {
                for r in g.referenced_roots() {
                    if !reads.contains(&r) {
                        reads.push(r);
                    }
                }
            }
            let emit_count = rule
                .body
                .iter()
                .filter(|s| matches!(s, RuleStmt::Emit { .. }))
                .count();
            let mut cur_pid = place_of[rule.from.as_str()];
            let end_pid = place_of[rule.to.as_str()];
            let mut emitted_so_far = 0usize;
            let mut is_first_seg = true;

            for st in &rule.body {
                match st {
                    RuleStmt::Assign { target, expr, .. } => {
                        for r in expr.referenced_roots() {
                            if !reads.contains(&r) {
                                reads.push(r);
                            }
                        }
                        if !writes.contains(target) {
                            writes.push(target.clone());
                        }
                        let rhs = subst_req_expr(expr, &env);
                        env.insert(target.clone(), rhs.clone());
                        pending_updates.insert(target.clone(), rhs);
                    }
                    RuleStmt::Emit { milestone, loc } => {
                        emitted_so_far += 1;
                        let is_last = emitted_so_far == emit_count;
                        let next_pid = if is_last {
                            end_pid
                        } else {
                            net.add_place(
                                format!("{}::r{idx}_mid_{emitted_so_far}", role.name),
                                PlaceRole::Control,
                                Some(role.name.clone()),
                                0,
                                None,
                                loc.clone(),
                            )
                        };
                        let updates: Vec<PnUpdate> = pending_updates
                            .iter()
                            .map(|(k, e)| PnUpdate {
                                target: k.clone(),
                                expr: e.clone(),
                            })
                            .collect();
                        pending_updates.clear();
                        env.clear();
                        let guard = if is_first_seg { rule.guard.clone() } else { None };
                        is_first_seg = false;
                        let tr_name = if emit_count <= 1 {
                            format!("{}::r{idx}_{}_{}", role.name, rule.from, rule.to)
                        } else {
                            format!(
                                "{}::r{idx}_{}_{}_e{emitted_so_far}",
                                role.name, rule.from, rule.to
                            )
                        };
                        let tid = net.add_transition(
                            tr_name,
                            ActionLabel::Milestone(milestone.clone()),
                            guard,
                            updates,
                            RwFootprint {
                                reads: std::mem::take(&mut reads),
                                writes: std::mem::take(&mut writes),
                            },
                            Location::fuse(role.loc.clone(), rule.loc.clone()),
                        );
                        net.add_arc(cur_pid, tid, ArcDir::In, 1);
                        net.add_arc(next_pid, tid, ArcDir::Out, 1);
                        cur_pid = next_pid;
                    }
                }
            }

            if emit_count == 0 || !pending_updates.is_empty() {
                let updates: Vec<PnUpdate> = pending_updates
                    .into_iter()
                    .map(|(k, e)| PnUpdate { target: k, expr: e })
                    .collect();
                let guard = if is_first_seg { rule.guard.clone() } else { None };
                let tr_name = if emit_count == 0 {
                    format!("{}::r{idx}_{}_{}", role.name, rule.from, rule.to)
                } else {
                    format!("{}::r{idx}_{}_{}_tail", role.name, rule.from, rule.to)
                };
                let tid = net.add_transition(
                    tr_name,
                    ActionLabel::Tau,
                    guard,
                    updates,
                    RwFootprint { reads, writes },
                    Location::fuse(role.loc.clone(), rule.loc.clone()),
                );
                net.add_arc(cur_pid, tid, ArcDir::In, 1);
                net.add_arc(end_pid, tid, ArcDir::Out, 1);
            }
        }
    }

    let post = net.verify_dialect();
    if post.iter().any(|d| d.severity == Severity::Error) {
        return Err(post);
    }
    Ok(net)
}

fn subst_req_expr(
    expr: &concir_core::expr::CoreExpr,
    env: &BTreeMap<String, concir_core::expr::CoreExpr>,
) -> concir_core::expr::CoreExpr {
    use concir_core::expr::CoreExpr;
    match expr {
        CoreExpr::Ident(n) => env.get(n).cloned().unwrap_or_else(|| expr.clone()),
        CoreExpr::Unary { op, operand } => CoreExpr::Unary {
            op: *op,
            operand: Box::new(subst_req_expr(operand, env)),
        },
        CoreExpr::Binary { op, lhs, rhs } => CoreExpr::Binary {
            op: *op,
            lhs: Box::new(subst_req_expr(lhs, env)),
            rhs: Box::new(subst_req_expr(rhs, env)),
        },
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => CoreExpr::If {
            cond: Box::new(subst_req_expr(cond, env)),
            then_br: Box::new(subst_req_expr(then_br, env)),
            else_br: Box::new(subst_req_expr(else_br, env)),
        },
        CoreExpr::Builtin { func, args } => CoreExpr::Builtin {
            func: *func,
            args: args.iter().map(|a| subst_req_expr(a, env)).collect(),
        },
        CoreExpr::StructLit { fields } => CoreExpr::StructLit {
            fields: fields
                .iter()
                .map(|(k, v)| (k.clone(), subst_req_expr(v, env)))
                .collect(),
        },
        CoreExpr::Field { base, field } => CoreExpr::Field {
            base: Box::new(subst_req_expr(base, env)),
            field: field.clone(),
        },
        other => other.clone(),
    }
}
