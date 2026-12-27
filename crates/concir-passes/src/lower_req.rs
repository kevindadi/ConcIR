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
            let mut updates = Vec::new();
            let mut label = ActionLabel::Tau;
            let mut reads = Vec::new();
            let mut writes = Vec::new();
            if let Some(g) = &rule.guard {
                for r in g.referenced_roots() {
                    if !reads.contains(&r) {
                        reads.push(r);
                    }
                }
            }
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
                        updates.push(PnUpdate {
                            target: target.clone(),
                            expr: expr.clone(),
                        });
                    }
                    RuleStmt::Emit { milestone, .. } => {
                        label = ActionLabel::Milestone(milestone.clone());
                    }
                }
            }
            let tid = net.add_transition(
                format!("{}::r{idx}_{}_{}", role.name, rule.from, rule.to),
                label,
                rule.guard.clone(),
                updates,
                RwFootprint { reads, writes },
                Location::fuse(role.loc.clone(), rule.loc.clone()),
            );
            let from_pid = place_of[rule.from.as_str()];
            let to_pid = place_of[rule.to.as_str()];
            net.add_arc(from_pid, tid, ArcDir::In, 1);
            net.add_arc(to_pid, tid, ArcDir::Out, 1);
        }
    }

    let post = net.verify_dialect();
    if post.iter().any(|d| d.severity == Severity::Error) {
        return Err(post);
    }
    Ok(net)
}
