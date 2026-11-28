//! Engine-level Partial-Order Reduction (POR) adapter backed by
//! `unipn::analysis::por`.

use std::collections::{BTreeSet, HashMap};

use unipn::analysis::por::{select_ample_indices, PorActionSig};

use concir_sem::eval::LExpr;
use concir_sem::ids::{FunctionId, ResourceId, SlotRef};
use concir_sem::outcome::{Phase, StepLabel};
use concir_sem::program::{SemOp, SemProgram};
use concir_sem::system::{Step, TransitionSystem};

/// Visibility summary derived from a verification contract so strict POR subsets
/// never hide steps observable by temporal predicates or milestones.
#[derive(Debug, Clone, Default)]
pub struct PorVisibility {
    pub visible_functions: BTreeSet<FunctionId>,
    pub visible_sids: BTreeSet<(FunctionId, usize)>,
    pub visible_milestones: BTreeSet<String>,
}

fn expr_touches_shared(expr: &LExpr) -> bool {
    match expr {
        LExpr::Lit(_) => false,
        LExpr::Slot(SlotRef::Shared(_)) => true,
        LExpr::Slot(SlotRef::Local(_) | SlotRef::Discard) => false,
        LExpr::Field { base, .. } | LExpr::Neg(base) => expr_touches_shared(base),
        LExpr::Bin { lhs, rhs, .. } | LExpr::Cmp { lhs, rhs, .. } => {
            expr_touches_shared(lhs) || expr_touches_shared(rhs)
        }
        LExpr::Struct { fields } => fields.iter().any(|(_, v)| expr_touches_shared(v)),
    }
}

fn is_local_only_op(op: &SemOp) -> bool {
    match op {
        SemOp::Nop | SemOp::Goto { .. } => true,
        SemOp::AssignLocal { expr, .. } => !expr_touches_shared(expr),
        SemOp::Branch { cond, .. } => !expr_touches_shared(cond),
        SemOp::Switch { var, .. } => !expr_touches_shared(var),
        SemOp::SeqHole {
            reads,
            writes,
            updates_modeled,
            ..
        } => {
            reads.is_empty()
                && writes.is_empty()
                && updates_modeled.iter().all(|u| {
                    !matches!(u.target, SlotRef::Shared(_)) && !expr_touches_shared(&u.expr)
                })
        }
        _ => false,
    }
}

fn touched_resource_id(op: &SemOp) -> Option<ResourceId> {
    match op {
        SemOp::ReadShared { resource, .. }
        | SemOp::WriteShared { resource, .. }
        | SemOp::AtomicLoad { resource, .. }
        | SemOp::AtomicStore { resource, .. }
        | SemOp::AtomicCas { resource, .. }
        | SemOp::MutexLock { resource }
        | SemOp::MutexUnlock { resource }
        | SemOp::RwLockRead { resource }
        | SemOp::RwLockWrite { resource }
        | SemOp::RwLockUnlock { resource }
        | SemOp::SemaphoreAcquire { resource, .. }
        | SemOp::SemaphoreRelease { resource, .. } => Some(*resource),
        SemOp::ChannelSend { channel, .. } | SemOp::ChannelRecv { channel, .. } => Some(*channel),
        SemOp::CondvarWait { condvar, .. }
        | SemOp::CondvarNotify { condvar }
        | SemOp::CondvarNotifyAll { condvar } => Some(*condvar),
        _ => None,
    }
}

/// Build a `PorActionSig` for one emitted `StepLabel`.
pub fn action_sig_for_step(
    program: &SemProgram,
    label: &StepLabel,
    vis: &PorVisibility,
) -> PorActionSig {
    let tid = label.thread.map(|t| t.0 as u32);
    if label.origin.phase != Phase::Statement {
        return PorActionSig::shared(tid, true, BTreeSet::new());
    }
    let Some(sid_idx) = label.origin.sid else {
        return PorActionSig::shared(tid, true, BTreeSet::new());
    };
    let func = label.origin.function;
    let Some(stmt) = program.function(func).body.get(sid_idx) else {
        return PorActionSig::shared(tid, true, BTreeSet::new());
    };

    let mut is_visible = vis.visible_functions.contains(&func)
        || vis.visible_sids.contains(&(func, sid_idx))
        || !stmt.req.is_empty() && false;
    if let Some(m) = &stmt.milestone {
        if vis.visible_milestones.is_empty() || vis.visible_milestones.contains(m) {
            is_visible = true;
        }
    }

    if let Some(tid_num) = tid {
        if is_local_only_op(&stmt.op) {
            return PorActionSig::local(tid_num, is_visible);
        }
    }

    let mut touched = BTreeSet::new();
    if let Some(rid) = touched_resource_id(&stmt.op) {
        touched.insert(rid.0 as u64);
    }
    PorActionSig::shared(tid, true, touched)
}

/// Select an ample subset of `steps` using `unipn::analysis::por` with a
/// BFS cycle-proviso check against already-indexed states in `graph_index`.
pub fn select_por_steps<S: TransitionSystem>(
    system: &S,
    steps: &[Step<S::State>],
    vis: &PorVisibility,
    graph_index: &HashMap<String, usize>,
) -> Vec<usize> {
    if steps.len() <= 1 {
        return (0..steps.len()).collect();
    }
    let sigs: Vec<PorActionSig> = steps
        .iter()
        .map(|s| action_sig_for_step(system.program(), &s.label, vis))
        .collect();
    let sel = select_ample_indices(&sigs, |cand| {
        cand.iter().any(|&i| {
            let key = system.state_key(&steps[i].state);
            !graph_index.contains_key(&key)
        })
    });
    sel.indices
}
