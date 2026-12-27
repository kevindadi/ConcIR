//! Lower the `conc` dialect ([`DesignDecl`]) into a `unipn-ir/1` [`PnModule`].
//!
//! Preserves exact ownership-based mutex/rwlock semantics, UniPN-style `Broadcast` arcs for
//! `notify_all`, scoped fork/join multiplicity (`bound`), `@hole` modeling, and `glue` rules.

use std::collections::{BTreeMap, BTreeSet};

use concir_core::expr::{BinaryOp, CoreExpr, Literal, UnaryOp};
use concir_core::interfaces::{ActionLabel, DialectVerifier};
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::{ApproximationKind, Diagnostic, Severity};
use concir_dialects::conc::{
    Block, DesignDecl, HoleSpec, LetInit, LockMode, ResourceKind, SelectArm, Stmt, TaskDecl,
};
use concir_dialects::req::SpecDecl;
use concir_pn::{ArcDir, GluingRule, PlaceRole, PnModule, PnUpdate, Profile, RwFootprint};

const RW_EXCLUSIVE_WEIGHT: usize = 64;

#[derive(Clone)]
struct ActiveLock {
    resource: String,
    place: usize,
    weight: usize,
    guard: Option<String>,
}

struct PendingNotify {
    tid: usize,
    condvar: String,
    all: bool,
    from_pid: usize,
    to_pid: usize,
    loc: Location,
}

struct ConcLowerer {
    net: PnModule,
    lock_places: BTreeMap<String, (usize, usize)>, // name -> (pid, exclusive_weight)
    sem_places: BTreeMap<String, usize>,
    chan_places: BTreeMap<String, usize>,
    modeled_vars: BTreeSet<String>,
    condvar_waits: BTreeMap<String, Vec<(usize, usize)>>, // cv -> [(wait_pid, reacquire_pid)]
    condvar_locks: BTreeMap<String, String>,
    pending_notifies: Vec<PendingNotify>,
    task_ends: BTreeMap<String, (usize, usize)>, // task_name -> (start_pid, end_pid)
    task_bounds: BTreeMap<String, usize>,
    step_seq: usize,
}

/// Lower a concurrent [`DesignDecl`] (and optional refined [`SpecDecl`]) into a [`PnModule`].
pub fn lower_design_to_pn(
    design: &DesignDecl,
    refined_spec: Option<&SpecDecl>,
) -> Result<PnModule, Vec<Diagnostic>> {
    let pre = design.verify_dialect();
    if pre.iter().any(|d| d.severity == Severity::Error) {
        return Err(pre);
    }

    let mut lowerer = ConcLowerer {
        net: PnModule::new(
            design.name.clone(),
            [Profile::Pt, Profile::Color, Profile::Data],
        ),
        lock_places: BTreeMap::new(),
        sem_places: BTreeMap::new(),
        chan_places: BTreeMap::new(),
        modeled_vars: BTreeSet::new(),
        condvar_waits: BTreeMap::new(),
        condvar_locks: BTreeMap::new(),
        pending_notifies: Vec::new(),
        task_ends: BTreeMap::new(),
        task_bounds: BTreeMap::new(),
        step_seq: 0,
    };

    if let Some(spec) = refined_spec {
        lowerer.net.declared_milestones = spec.milestones.iter().map(|m| m.name.clone()).collect();
    }
    for glue in &design.glues {
        if let CoreExpr::Binary {
            op: BinaryOp::Eq,
            lhs,
            rhs,
        } = &glue.expr
        {
            lowerer.net.envelope.gluing.push(GluingRule {
                abstract_expr: (**lhs).clone(),
                concrete_expr: (**rhs).clone(),
                loc: glue.loc.clone(),
            });
        }
    }

    // 1. Register resources.
    for res in &design.resources {
        match &res.kind {
            ResourceKind::Mutex { fields, .. } => {
                let pid = lowerer.net.add_place(
                    res.name.clone(),
                    PlaceRole::Mutex,
                    None,
                    1,
                    Some(1),
                    res.loc.clone(),
                );
                lowerer.lock_places.insert(res.name.clone(), (pid, 1));
                for f in fields {
                    if f.ty.is_modeled_default() {
                        let key = format!("{}.{}", res.name, f.name);
                        let init = f.init.clone().unwrap_or_else(|| default_expr(&f.ty));
                        lowerer.net.add_var(key.clone(), f.ty.clone(), init, f.loc.clone());
                        lowerer.modeled_vars.insert(key);
                    }
                }
            }
            ResourceKind::RwLock { fields, .. } => {
                let pid = lowerer.net.add_place(
                    res.name.clone(),
                    PlaceRole::RwLock,
                    None,
                    RW_EXCLUSIVE_WEIGHT,
                    Some(RW_EXCLUSIVE_WEIGHT),
                    res.loc.clone(),
                );
                lowerer
                    .lock_places
                    .insert(res.name.clone(), (pid, RW_EXCLUSIVE_WEIGHT));
                for f in fields {
                    if f.ty.is_modeled_default() {
                        let key = format!("{}.{}", res.name, f.name);
                        let init = f.init.clone().unwrap_or_else(|| default_expr(&f.ty));
                        lowerer.net.add_var(key.clone(), f.ty.clone(), init, f.loc.clone());
                        lowerer.modeled_vars.insert(key);
                    }
                }
            }
            ResourceKind::Condvar { on_lock } => {
                lowerer
                    .condvar_locks
                    .insert(res.name.clone(), on_lock.join("::"));
                lowerer.condvar_waits.entry(res.name.clone()).or_default();
            }
            ResourceKind::Channel { capacity, .. } => {
                let cap = (*capacity).max(1);
                let pid = lowerer.net.add_place(
                    res.name.clone(),
                    PlaceRole::Channel,
                    None,
                    0,
                    Some(cap),
                    res.loc.clone(),
                );
                lowerer.chan_places.insert(res.name.clone(), pid);
            }
            ResourceKind::Semaphore { permits } => {
                let pid = lowerer.net.add_place(
                    res.name.clone(),
                    PlaceRole::Semaphore,
                    None,
                    *permits as usize,
                    Some(*permits as usize),
                    res.loc.clone(),
                );
                lowerer.sem_places.insert(res.name.clone(), pid);
            }
            ResourceKind::Atomic { ty, init } | ResourceKind::Var { ty, init } => {
                if ty.is_modeled_default() {
                    lowerer
                        .net
                        .add_var(res.name.clone(), ty.clone(), init.clone(), res.loc.clone());
                    lowerer.modeled_vars.insert(res.name.clone());
                }
            }
        }
    }

    // 2. Pre-allocate start/end places for all non-entry tasks so `scope { ... }` can wire them.
    let mut scoped_tasks = BTreeSet::new();
    for task in &design.tasks {
        if task.is_entry {
            for st in &task.body.stmts {
                if let Stmt::Scope { tasks, .. } = st {
                    for t in tasks {
                        scoped_tasks.insert(t.clone());
                    }
                }
            }
        } else {
            let bound = task.bound.unwrap_or(1);
            lowerer.task_bounds.insert(task.name.clone(), bound);
            let start_pid = lowerer.net.add_place(
                format!("{}::start", task.name),
                PlaceRole::Control,
                Some(task.name.clone()),
                0,
                None,
                task.loc.clone(),
            );
            let end_pid = lowerer.net.add_place(
                format!("{}::end", task.name),
                PlaceRole::ControlEnd,
                Some(task.name.clone()),
                0,
                None,
                task.loc.clone(),
            );
            lowerer.task_ends.insert(task.name.clone(), (start_pid, end_pid));
        }
    }

    // 3. Lower every non-entry task body.
    for task in &design.tasks {
        if task.is_entry {
            continue;
        }
        let (start_pid, end_pid) = lowerer.task_ends[&task.name];
        let mut locks = Vec::new();
        let exit_pid = lowerer.lower_block(&task.name, &task.body, start_pid, end_pid, &mut locks);
        if exit_pid != end_pid {
            let tid = lowerer.new_tr(
                &task.name,
                "finish",
                ActionLabel::FnComplete(task.name.clone()),
                None,
                Vec::new(),
                task.loc.clone(),
            );
            lowerer.net.add_arc(exit_pid, tid, ArcDir::In, 1);
            lowerer.net.add_arc(end_pid, tid, ArcDir::Out, 1);
        }
    }

    // 4. Lower entry task (or seed non-scoped tasks directly if no entry exists).
    let entry_task: Option<&TaskDecl> = design.tasks.iter().find(|t| t.is_entry);
    if let Some(entry) = entry_task {
        let entry_start = lowerer.net.add_place(
            format!("{}::start", entry.name),
            PlaceRole::Control,
            Some(entry.name.clone()),
            1,
            None,
            entry.loc.clone(),
        );
        let entry_end = lowerer.net.add_place(
            format!("{}::end", entry.name),
            PlaceRole::ControlEnd,
            Some(entry.name.clone()),
            0,
            None,
            entry.loc.clone(),
        );
        let mut locks = Vec::new();
        let exit_pid = lowerer.lower_block(&entry.name, &entry.body, entry_start, entry_end, &mut locks);
        if exit_pid != entry_end {
            let tid = lowerer.new_tr(
                &entry.name,
                "finish",
                ActionLabel::FnComplete(entry.name.clone()),
                None,
                Vec::new(),
                entry.loc.clone(),
            );
            lowerer.net.add_arc(exit_pid, tid, ArcDir::In, 1);
            lowerer.net.add_arc(entry_end, tid, ArcDir::Out, 1);
        }
    } else {
        for task in &design.tasks {
            let (start_pid, _) = lowerer.task_ends[&task.name];
            lowerer.net.places[start_pid].init_tokens = task.bound.unwrap_or(1);
        }
    }

    // 5. Wire deferred condvar notify / notify_all broadcast arcs.
    lowerer.wire_notifies();

    let post = lowerer.net.verify_dialect();
    if post.iter().any(|d| d.severity == Severity::Error) {
        return Err(post);
    }
    Ok(lowerer.net)
}

impl ConcLowerer {
    fn next_id(&mut self) -> usize {
        let id = self.step_seq;
        self.step_seq += 1;
        id
    }

    fn new_ctrl(&mut self, scope: &str, tag: &str, loc: Location) -> usize {
        let id = self.next_id();
        self.net.add_place(
            format!("{scope}::{tag}_{id}"),
            PlaceRole::Control,
            Some(scope.to_string()),
            0,
            None,
            loc,
        )
    }

    fn new_tr(
        &mut self,
        scope: &str,
        tag: &str,
        label: ActionLabel,
        guard: Option<CoreExpr>,
        updates: Vec<PnUpdate>,
        loc: Location,
    ) -> usize {
        let id = self.next_id();
        let mut reads = Vec::new();
        let mut writes = Vec::new();
        if let Some(g) = &guard {
            for r in g.referenced_roots() {
                if !reads.contains(&r) {
                    reads.push(r);
                }
            }
        }
        for u in &updates {
            for r in u.expr.referenced_roots() {
                if !reads.contains(&r) {
                    reads.push(r);
                }
            }
            if !writes.contains(&u.target) {
                writes.push(u.target.clone());
            }
        }
        self.net.add_transition(
            format!("{scope}::{tag}_{id}"),
            label,
            guard,
            updates,
            RwFootprint { reads, writes },
            loc,
        )
    }

    fn expr_is_modeled(&self, expr: &CoreExpr) -> bool {
        for (root, field) in expr.field_accesses() {
            let key = format!("{root}.{field}");
            if !self.modeled_vars.contains(&key) {
                return false;
            }
        }
        let field_roots: BTreeSet<String> =
            expr.field_accesses().into_iter().map(|(r, _)| r).collect();
        for root in expr.referenced_roots() {
            if !field_roots.contains(&root)
                && !self.modeled_vars.contains(&root)
                && !self.lock_places.contains_key(&root)
                && !self.chan_places.contains_key(&root)
            {
                return false;
            }
        }
        true
    }

}

mod stmt;
use stmt::default_expr;
