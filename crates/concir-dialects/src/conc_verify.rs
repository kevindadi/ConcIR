//! Static dialect verifier for the `conc` dialect.
//!
//! Enforces ownership-first lock discipline (`C301`/`C302`), `lock_across_await` (`C401`/`C402`),
//! `@hole` purity (`C501`), task bounds (`C201`), non-empty `scope` (`C202`), and milestone checks.

use std::collections::{HashMap, HashSet};

use concir_core::expr::{BuiltinFn, CoreExpr};
use concir_core::interfaces::DialectVerifier;
use concir_core::verdict::Diagnostic;

use crate::conc::{
    AwaitTarget, Block, DesignDecl, FnBody, FnDecl, LetInit, LockMode, MemoryOrder, ResourceKind,
    SelectArm, Stmt,
};
use crate::req::SpecDecl;
use crate::{ConcUnit, ModuleDecl};

#[derive(Debug, Clone)]
struct HeldLock {
    resource: String,
    mode: LockMode,
    guard: Option<String>,
    is_async: bool,
}

#[derive(Debug, Clone)]
struct LockState {
    must_held: Vec<HeldLock>,
    may_held: Vec<HeldLock>,
    always_returns: bool,
}

impl LockState {
    fn new(held: Vec<HeldLock>) -> Self {
        Self {
            must_held: held.clone(),
            may_held: held,
            always_returns: false,
        }
    }

    fn intersect_must(branches: &[LockState]) -> Vec<HeldLock> {
        let live: Vec<&LockState> = branches.iter().filter(|b| !b.always_returns).collect();
        let Some(first) = live.first() else {
            return Vec::new();
        };
        first
            .must_held
            .iter()
            .filter(|h| {
                live[1..].iter().all(|b| {
                    b.must_held.iter().any(|o| {
                        o.resource == h.resource && o.mode == h.mode && o.guard == h.guard
                    })
                })
            })
            .cloned()
            .collect()
    }

    fn union_may(branches: &[LockState]) -> Vec<HeldLock> {
        let mut out: Vec<HeldLock> = Vec::new();
        for b in branches.iter().filter(|b| !b.always_returns) {
            for h in &b.may_held {
                if !out.iter().any(|o| {
                    o.resource == h.resource && o.mode == h.mode && o.guard == h.guard
                }) {
                    out.push(h.clone());
                }
            }
        }
        out
    }

    fn merge_branches(fallback: &LockState, branches: &[LockState]) -> LockState {
        let live: Vec<&LockState> = branches.iter().filter(|b| !b.always_returns).collect();
        if live.is_empty() {
            let mut res = fallback.clone();
            res.always_returns = true;
            return res;
        }
        LockState {
            must_held: Self::intersect_must(branches),
            may_held: Self::union_may(branches),
            always_returns: false,
        }
    }
}

struct CheckCtx<'a> {
    design: &'a DesignDecl,
    resources: HashMap<&'a str, &'a ResourceKind>,
    functions: HashMap<&'a str, &'a FnDecl>,
    impure_fns: HashSet<&'a str>,
    refined_spec: Option<&'a SpecDecl>,
    is_async_fn: bool,
    seen_holes: HashSet<String>,
    diags: Vec<Diagnostic>,
}

pub(crate) fn verify_design(
    design: &DesignDecl,
    unit: Option<&ConcUnit>,
    current_mod: Option<&ModuleDecl>,
) -> Vec<Diagnostic> {
    let mut resources: HashMap<&str, &ResourceKind> = HashMap::new();
    let mut diags = Vec::new();

    if design.name.trim().is_empty() {
        diags.push(Diagnostic::error(
            "C101",
            "design name must not be empty",
            design.loc.clone(),
        ));
    }

    for res in &design.resources {
        if resources.insert(res.name.as_str(), &res.kind).is_some() {
            diags.push(Diagnostic::error(
                "C101",
                format!("duplicate resource '{}' in design '{}'", res.name, design.name),
                res.loc.clone(),
            ));
        }
    }

    for res in &design.resources {
        match &res.kind {
            ResourceKind::Mutex { fields, .. } | ResourceKind::RwLock { fields, .. } => {
                let mut seen_fields = HashSet::new();
                for field in fields {
                    if !seen_fields.insert(field.name.as_str()) {
                        diags.push(Diagnostic::error(
                            "C101",
                            format!("duplicate field '{}' on resource '{}'", field.name, res.name),
                            field.loc.clone(),
                        ));
                    }
                    if let Err(msg) = field.ty.validate() {
                        diags.push(Diagnostic::error(
                            "C102",
                            format!("invalid field type '{}.{}': {msg}", res.name, field.name),
                            field.loc.clone(),
                        ));
                    }
                }
            }
            ResourceKind::Condvar { on_lock } => {
                let lock_name = on_lock.join("::");
                match resources.get(lock_name.as_str()) {
                    Some(ResourceKind::Mutex { .. } | ResourceKind::RwLock { .. }) => {}
                    Some(_) => diags.push(Diagnostic::error(
                        "C102",
                        format!("condvar '{}' must be bound to a mutex or rwlock, not '{lock_name}'", res.name),
                        res.loc.clone(),
                    )),
                    None if on_lock.len() == 1 => diags.push(Diagnostic::error(
                        "C102",
                        format!("condvar '{}' references unknown lock '{lock_name}'", res.name),
                        res.loc.clone(),
                    )),
                    None => {}
                }
            }
            ResourceKind::Channel { elem_ty, capacity } => {
                if *capacity == 0 {
                    diags.push(Diagnostic::error(
                        "C102",
                        format!("channel '{}' must have capacity >= 1", res.name),
                        res.loc.clone(),
                    ));
                }
                if let Err(msg) = elem_ty.validate() {
                    diags.push(Diagnostic::error(
                        "C102",
                        format!("invalid channel element type on '{}': {msg}", res.name),
                        res.loc.clone(),
                    ));
                }
            }
            ResourceKind::Semaphore { permits } => {
                if *permits == 0 {
                    diags.push(Diagnostic::error(
                        "C102",
                        format!("semaphore '{}' must have permits >= 1", res.name),
                        res.loc.clone(),
                    ));
                }
            }
            ResourceKind::Atomic { ty, .. } | ResourceKind::Var { ty, .. } => {
                if let Err(msg) = ty.validate() {
                    diags.push(Diagnostic::error(
                        "C102",
                        format!("invalid type on '{}': {msg}", res.name),
                        res.loc.clone(),
                    ));
                }
            }
        }
    }

    let refined_spec = match (&design.refines, unit) {
        (Some(path), Some(u)) => match u.find_spec_in_module(path, current_mod) {
            Some(s) => Some(s),
            None => {
                diags.push(Diagnostic::error(
                    "C103",
                    format!(
                        "design '{}' refines unknown spec '{}'",
                        design.name,
                        path.join("::")
                    ),
                    design.loc.clone(),
                ));
                None
            }
        },
        _ => None,
    };

    let mut seen_tasks = HashSet::new();
    for task in &design.tasks {
        if !seen_tasks.insert(task.name.as_str()) {
            diags.push(Diagnostic::error(
                "C101",
                format!("duplicate task '{}' in design '{}'", task.name, design.name),
                task.loc.clone(),
            ));
        }
        if task.bound == Some(0) {
            diags.push(Diagnostic::error(
                "C201",
                format!("task '{}' bound must be >= 1", task.name),
                task.loc.clone(),
            ));
        }
    }

    let mut seen_fns = HashSet::new();
    let mut functions: HashMap<&str, &FnDecl> = HashMap::new();
    for func in &design.functions {
        if !seen_fns.insert(func.name.as_str()) {
            diags.push(Diagnostic::error(
                "C101",
                format!("duplicate function '{}' in design '{}'", func.name, design.name),
                func.loc.clone(),
            ));
        } else {
            functions.insert(func.name.as_str(), func);
        }
        for req_lock in &func.requires_locks {
            match resources.get(req_lock.as_str()) {
                Some(k) if k.is_lock() => {}
                Some(_) => diags.push(Diagnostic::error(
                    "C102",
                    format!(
                        "function '{}' requires non-lock resource '{req_lock}'",
                        func.name
                    ),
                    func.loc.clone(),
                )),
                None => diags.push(Diagnostic::error(
                    "C102",
                    format!(
                        "function '{}' requires unknown lock resource '{req_lock}'",
                        func.name
                    ),
                    func.loc.clone(),
                )),
            }
        }
    }

    let impure_fns = compute_impure_functions(&functions);

    let mut ctx = CheckCtx {
        design,
        resources,
        functions,
        impure_fns,
        refined_spec,
        is_async_fn: false,
        seen_holes: HashSet::new(),
        diags,
    };

    for task in &design.tasks {
        ctx.is_async_fn = task.is_async;
        let mut state = LockState::new(Vec::new());
        ctx.check_block(&task.body, &mut state, false);
    }

    for func in &design.functions {
        ctx.is_async_fn = func.is_async;
        let held: Vec<HeldLock> = func
            .requires_locks
            .iter()
            .map(|l| HeldLock {
                resource: l.clone(),
                mode: match ctx.resources.get(l.as_str()).copied() {
                    Some(ResourceKind::RwLock { .. }) => LockMode::RwWrite,
                    _ => LockMode::Mutex,
                },
                guard: None,
                is_async: ctx
                    .resources
                    .get(l.as_str())
                    .is_some_and(|k| k.is_async_lock()),
            })
            .collect();
        let mut state = LockState::new(held);
        match &func.body {
            FnBody::Block(block) => ctx.check_block(block, &mut state, false),
            FnBody::Hole(hole) => {
                ctx.register_hole(hole);
                if let Some(body) = &hole.modeled_body {
                    ctx.check_block(body, &mut state, true);
                }
            }
        }
    }

    for vb in &design.verifies {
        ctx.diags.extend(vb.verify_dialect());
    }

    ctx.diags
}

impl CheckCtx<'_> {
    fn register_hole(&mut self, hole: &crate::conc::HoleSpec) {
        if !self.seen_holes.insert(hole.id.clone()) {
            self.diags.push(Diagnostic::error(
                "C101",
                format!("duplicate @hole id '{}' in design '{}'", hole.id, self.design.name),
                hole.loc.clone(),
            ));
        }
        if let Some(ms) = &hole.emit {
            self.check_milestone(ms, &hole.loc);
        }
    }

    fn check_milestone(&mut self, ms: &str, loc: &concir_core::loc::Location) {
        if let Some(spec) = self.refined_spec
            && !spec.has_milestone(ms)
        {
            self.diags.push(Diagnostic::error(
                "C203",
                format!(
                    "milestone '{ms}' is not declared in refined spec '{}'",
                    spec.name
                ),
                loc.clone(),
            ));
        }
    }

    fn check_block(&mut self, block: &Block, state: &mut LockState, in_hole: bool) {
        for stmt in &block.stmts {
            if state.always_returns {
                break;
            }
            self.check_stmt(stmt, state, in_hole);
        }
    }

    fn check_condvar_wait(
        &mut self,
        condvar: &str,
        cond: &CoreExpr,
        state: &LockState,
        loc: &concir_core::loc::Location,
    ) {
        if let Some(ResourceKind::Condvar { on_lock }) =
            self.resources.get(condvar).copied()
        {
            let required = on_lock.join("::");
            match state.must_held.iter().find(|h| h.resource == required) {
                None => {
                    self.diags.push(
                        Diagnostic::error(
                            "C302",
                            format!(
                                "wait on condvar '{condvar}' requires holding lock '{required}'"
                            ),
                            loc.clone(),
                        )
                        .with_hint(format!("wrap wait in `lock {required} {{ ... }}`")),
                    );
                }
                Some(h) if h.mode == LockMode::RwRead => {
                    self.diags.push(
                        Diagnostic::error(
                            "C302",
                            format!(
                                "wait on condvar '{condvar}' cannot be called while holding shared read lock '{required}'"
                            ),
                            loc.clone(),
                        )
                        .with_hint(format!("acquire exclusive lock on '{required}' before waiting")),
                    );
                }
                Some(_) => {}
            }
        } else {
            self.diags.push(Diagnostic::error(
                "C102",
                format!("unknown condvar '{condvar}'"),
                loc.clone(),
            ));
        }
        self.check_expr_access(cond, &state.must_held, false, false, loc);
    }

    fn check_call_requires(
        &mut self,
        func: &[String],
        state: &LockState,
        loc: &concir_core::loc::Location,
        is_spawn: bool,
        in_hole: bool,
    ) {
        let name = func.join("::");
        let local_fn = if func.len() == 1 {
            self.functions.get(func[0].as_str()).copied()
        } else {
            None
        };
        if in_hole {
            // MITIGATION(temporary, #11/#19): disallow ALL function calls inside @hole
            // (including pure local helpers) pending a final purity design.
            let _ = &self.impure_fns;
            self.diags.push(Diagnostic::error(
                "C501",
                format!(
                    "function call '{name}' is forbidden inside @hole modeled body (temporary mitigation: helper calls inside @hole are disallowed pending a final purity design)"
                ),
                loc.clone(),
            ));
        }
        if let Some(f) = local_fn {
            for req in &f.requires_locks {
                if is_spawn {
                    self.diags.push(Diagnostic::error(
                        "C301",
                        format!(
                            "cannot spawn '{name}' because it requires holding lock '{req}'"
                        ),
                        loc.clone(),
                    ));
                } else {
                    match state.must_held.iter().find(|h| h.resource == *req) {
                        None => {
                            self.diags.push(Diagnostic::error(
                                "C301",
                                format!(
                                    "calling '{name}' requires holding lock '{req}'"
                                ),
                                loc.clone(),
                            ));
                        }
                        Some(h) if h.mode == LockMode::RwRead => {
                            self.diags.push(Diagnostic::error(
                                "C301",
                                format!(
                                    "calling '{name}' requires exclusive lock '{req}', but only shared read lock is held"
                                ),
                                loc.clone(),
                            ));
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt, state: &mut LockState, in_hole: bool) {
        match stmt {
            Stmt::Lock {
                mode,
                guard,
                resource,
                body,
                loc,
            } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "lock region is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                    return;
                }
                let rname = resource.join("::");
                let is_async = match self.resources.get(rname.as_str()) {
                    Some(k) if k.is_lock() => {
                        match (k, mode) {
                            (ResourceKind::Mutex { .. }, LockMode::RwRead | LockMode::RwWrite) => {
                                self.diags.push(Diagnostic::error(
                                    "C102",
                                    format!("mutex '{rname}' must be acquired with `lock`, not `read`/`write`"),
                                    loc.clone(),
                                ));
                            }
                            (ResourceKind::RwLock { .. }, LockMode::Mutex) => {
                                self.diags.push(Diagnostic::error(
                                    "C102",
                                    format!("rwlock '{rname}' must be acquired with `read` or `write`, not `lock`"),
                                    loc.clone(),
                                ));
                            }
                            _ => {}
                        }
                        k.is_async_lock()
                    }
                    Some(_) => {
                        self.diags.push(Diagnostic::error(
                            "C102",
                            format!("resource '{rname}' is not a mutex or rwlock"),
                            loc.clone(),
                        ));
                        false
                    }
                    None if resource.len() == 1 => {
                        self.diags.push(Diagnostic::error(
                            "C102",
                            format!("unknown lock resource '{rname}'"),
                            loc.clone(),
                        ));
                        false
                    }
                    None => false,
                };
                if state.may_held.iter().any(|h| h.resource == rname) {
                    self.diags.push(Diagnostic::error(
                        "C304",
                        format!("re-entrant double lock on '{rname}'"),
                        loc.clone(),
                    ));
                }
                let inner_lock = HeldLock {
                    resource: rname.clone(),
                    mode: *mode,
                    guard: guard.clone(),
                    is_async,
                };
                let mut inner_state = state.clone();
                inner_state.must_held.push(inner_lock.clone());
                inner_state.may_held.push(inner_lock);
                self.check_block(body, &mut inner_state, false);
                // Propagate outer-guard unlock removals out of nested lock scopes.
                if !inner_state.always_returns {
                    if let Some(pos) = inner_state
                        .must_held
                        .iter()
                        .rposition(|h| h.resource == rname && h.guard == *guard && h.mode == *mode)
                    {
                        inner_state.must_held.remove(pos);
                    }
                    if let Some(pos) = inner_state
                        .may_held
                        .iter()
                        .rposition(|h| h.resource == rname && h.guard == *guard && h.mode == *mode)
                    {
                        inner_state.may_held.remove(pos);
                    }
                    state.must_held = inner_state.must_held;
                    state.may_held = inner_state.may_held;
                }
            }
            Stmt::Unlock { guard, loc } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "unlock is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                    return;
                }
                if let Some(pos) = state
                    .must_held
                    .iter()
                    .rposition(|h| h.guard.as_deref() == Some(guard.as_str()))
                {
                    state.must_held.remove(pos);
                    if let Some(mpos) = state
                        .may_held
                        .iter()
                        .rposition(|h| h.guard.as_deref() == Some(guard.as_str()))
                    {
                        state.may_held.remove(mpos);
                    }
                } else {
                    self.diags.push(Diagnostic::error(
                        "C303",
                        format!("unlock references unknown or already-released guard '{guard}'"),
                        loc.clone(),
                    ));
                }
            }
            Stmt::WaitWhile {
                condvar,
                cond,
                body,
                loc,
            } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "condvar wait is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                    return;
                }
                self.check_condvar_wait(condvar, cond, state, loc);
                if let Some(b) = body {
                    self.check_block(b, state, false);
                }
            }
            Stmt::Notify { loc, .. } | Stmt::SemOp { loc, .. } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "synchronization primitive is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                }
            }
            Stmt::Send { value, loc, .. } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "channel send is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                }
                self.check_expr_access(value, &state.must_held, false, in_hole, loc);
            }
            Stmt::AtomicStore {
                value,
                ordering,
                loc,
                ..
            } => {
                // MITIGATION(temporary, #11/#19): forbid Atomic* inside @hole pending a final purity design.
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "atomic store is forbidden inside @hole modeled body (temporary mitigation)",
                        loc.clone(),
                    ));
                }
                if matches!(ordering, Some(MemoryOrder::Acquire | MemoryOrder::AcqRel)) {
                    self.diags.push(Diagnostic::error(
                        "C102",
                        format!("invalid atomic store ordering '{ordering:?}'"),
                        loc.clone(),
                    ));
                }
                self.check_expr_access(value, &state.must_held, false, in_hole, loc);
            }
            Stmt::Let { init, loc, .. } => match init {
                LetInit::Expr(e) => self.check_expr_access(e, &state.must_held, false, in_hole, loc),
                LetInit::Recv { .. } => {
                    if in_hole {
                        self.diags.push(Diagnostic::error(
                            "C501",
                            "concurrent operation is forbidden inside @hole modeled body",
                            loc.clone(),
                        ));
                    }
                }
                LetInit::Spawn { func, args } => {
                    if in_hole {
                        self.diags.push(Diagnostic::error(
                            "C501",
                            "concurrent operation is forbidden inside @hole modeled body",
                            loc.clone(),
                        ));
                    }
                    for arg in args {
                        self.check_expr_access(arg, &state.must_held, false, in_hole, loc);
                    }
                    self.check_call_requires(func, state, loc, true, false);
                }
                LetInit::Call { func, args } => {
                    for arg in args {
                        self.check_expr_access(arg, &state.must_held, false, in_hole, loc);
                    }
                    self.check_call_requires(func, state, loc, false, in_hole);
                }
                LetInit::AtomicCas {
                    expected, desired, ..
                } => {
                    // MITIGATION(temporary, #11/#19): forbid Atomic* inside @hole pending a final purity design.
                    if in_hole {
                        self.diags.push(Diagnostic::error(
                            "C501",
                            "atomic operation is forbidden inside @hole modeled body (temporary mitigation)",
                            loc.clone(),
                        ));
                    }
                    self.check_expr_access(expected, &state.must_held, false, in_hole, loc);
                    self.check_expr_access(desired, &state.must_held, false, in_hole, loc);
                }
                LetInit::AtomicLoad { ordering, .. } => {
                    // MITIGATION(temporary, #11/#19): forbid Atomic* inside @hole pending a final purity design.
                    if in_hole {
                        self.diags.push(Diagnostic::error(
                            "C501",
                            "atomic operation is forbidden inside @hole modeled body (temporary mitigation)",
                            loc.clone(),
                        ));
                    }
                    if matches!(ordering, Some(MemoryOrder::Release | MemoryOrder::AcqRel)) {
                        self.diags.push(Diagnostic::error(
                            "C102",
                            format!("invalid atomic load ordering '{ordering:?}'"),
                            loc.clone(),
                        ));
                    }
                }
            },
            Stmt::Assign { target, value, loc } => {
                self.check_expr_access(value, &state.must_held, false, in_hole, loc);
                self.check_expr_access(target, &state.must_held, true, in_hole, loc);
            }
            Stmt::CallStmt { func, args, loc } => {
                for arg in args {
                    self.check_expr_access(arg, &state.must_held, false, in_hole, loc);
                }
                self.check_call_requires(func, state, loc, false, in_hole);
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                loc,
            } => {
                self.check_expr_access(cond, &state.must_held, false, in_hole, loc);
                let mut then_state = state.clone();
                self.check_block(then_body, &mut then_state, in_hole);
                let mut else_state = state.clone();
                if let Some(eb) = else_body {
                    self.check_block(eb, &mut else_state, in_hole);
                }
                *state = LockState::merge_branches(state, &[then_state, else_state]);
            }
            Stmt::While { cond, body, loc } => {
                self.check_expr_access(cond, &state.must_held, false, in_hole, loc);
                let mut body_state = state.clone();
                self.check_block(body, &mut body_state, in_hole);
                let merged = LockState::merge_branches(state, &[state.clone(), body_state]);
                // Second pass catches iteration-2 C301/C302/C303 if body unlocks an outer guard.
                if merged.must_held.len() < state.must_held.len() {
                    let mut iter2 = merged.clone();
                    self.check_expr_access(cond, &iter2.must_held, false, in_hole, loc);
                    self.check_block(body, &mut iter2, in_hole);
                }
                *state = merged;
            }
            Stmt::Match {
                scrutinee,
                arms,
                loc,
            } => {
                self.check_expr_access(scrutinee, &state.must_held, false, in_hole, loc);
                let mut branches = Vec::new();
                for arm in arms {
                    let mut arm_state = state.clone();
                    self.check_block(&arm.body, &mut arm_state, in_hole);
                    branches.push(arm_state);
                }
                if !branches.is_empty() {
                    *state = LockState::merge_branches(state, &branches);
                }
            }
            Stmt::Select { arms, loc } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "select is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                    return;
                }
                let mut branches = Vec::new();
                for arm in arms {
                    let mut arm_state = state.clone();
                    match arm {
                        SelectArm::Recv { body, .. }
                        | SelectArm::Acquire { body, .. }
                        | SelectArm::Default { body, .. } => {
                            self.check_block(body, &mut arm_state, false);
                        }
                        SelectArm::Wait {
                            condvar,
                            cond,
                            body,
                            loc,
                        } => {
                            self.check_condvar_wait(condvar, cond, &arm_state, loc);
                            self.check_block(body, &mut arm_state, false);
                        }
                    }
                    branches.push(arm_state);
                }
                if !branches.is_empty() {
                    *state = LockState::merge_branches(state, &branches);
                }
            }
            Stmt::Scope { tasks, loc } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "scope is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                }
                if tasks.is_empty() {
                    self.diags.push(Diagnostic::error(
                        "C202",
                        "scope block must list at least one task",
                        loc.clone(),
                    ));
                }
            }
            Stmt::Join { loc, .. } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "join is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                }
            }
            Stmt::Await { target, loc } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "await is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
                }
                if let AwaitTarget::Call { func, args } = target {
                    for arg in args {
                        self.check_expr_access(arg, &state.must_held, false, in_hole, loc);
                    }
                    self.check_call_requires(func, state, loc, false, false);
                }
                if !self.is_async_fn {
                    self.diags.push(
                        Diagnostic::error(
                            "C402",
                            "await may only be used inside an async task or async fn",
                            loc.clone(),
                        )
                        .with_hint("mark the enclosing task/fn with `async`"),
                    );
                }
                for lock in state.may_held.iter() {
                    if !lock.is_async {
                        self.diags.push(
                            Diagnostic::error(
                                "C401",
                                format!(
                                    "blocking lock '{}' held across await point",
                                    lock.resource
                                ),
                                loc.clone(),
                            )
                            .with_hint(format!(
                                "drop '{}' before await or declare it `async mutex`/`async rwlock`",
                                lock.resource
                            )),
                        );
                    }
                }
            }
            Stmt::Hole(hole) => {
                self.register_hole(hole);
                if let Some(body) = &hole.modeled_body {
                    let mut inner_state = state.clone();
                    self.check_block(body, &mut inner_state, true);
                }
            }
            Stmt::Emit { milestone, loc } => self.check_milestone(milestone, loc),
            Stmt::Return { value, loc } => {
                if let Some(v) = value {
                    self.check_expr_access(v, &state.must_held, false, in_hole, loc);
                }
                state.always_returns = true;
            }
        }
    }

    fn check_expr_access(
        &mut self,
        expr: &CoreExpr,
        held: &[HeldLock],
        is_write: bool,
        in_hole: bool,
        loc: &concir_core::loc::Location,
    ) {
        match expr {
            CoreExpr::Lit(_) => {}
            CoreExpr::Ident(name) => self.check_lock_root(name, None, held, is_write, in_hole, loc),
            CoreExpr::Path(segs) => {
                if let Some(first) = segs.first() {
                    self.check_lock_root(first, None, held, is_write, in_hole, loc);
                }
            }
            CoreExpr::Field { base, field } => {
                if let CoreExpr::Ident(root) = base.as_ref() {
                    self.check_lock_root(root, Some(field), held, is_write, in_hole, loc);
                } else {
                    self.check_expr_access(base, held, is_write, in_hole, loc);
                }
            }
            CoreExpr::StructLit { fields } => {
                for (_, v) in fields {
                    self.check_expr_access(v, held, false, in_hole, loc);
                }
            }
            CoreExpr::Unary { operand, .. } => {
                self.check_expr_access(operand, held, false, in_hole, loc);
            }
            CoreExpr::Binary { lhs, rhs, .. } => {
                self.check_expr_access(lhs, held, false, in_hole, loc);
                self.check_expr_access(rhs, held, false, in_hole, loc);
            }
            CoreExpr::If {
                cond,
                then_br,
                else_br,
            } => {
                self.check_expr_access(cond, held, false, in_hole, loc);
                self.check_expr_access(then_br, held, is_write, in_hole, loc);
                self.check_expr_access(else_br, held, is_write, in_hole, loc);
            }
            CoreExpr::Builtin { func, args } => {
                if matches!(
                    func,
                    BuiltinFn::Done | BuiltinFn::Held | BuiltinFn::Emitted
                ) {
                    return;
                }
                for arg in args {
                    self.check_expr_access(arg, held, false, in_hole, loc);
                }
            }
        }
    }

    fn check_lock_root(
        &mut self,
        root: &str,
        field: Option<&str>,
        held: &[HeldLock],
        is_write: bool,
        in_hole: bool,
        loc: &concir_core::loc::Location,
    ) {
        let Some(kind) = self.resources.get(root).copied() else {
            return;
        };
        if matches!(kind, ResourceKind::Atomic { .. }) {
            // MITIGATION(temporary, #11/#19): forbid Atomic* inside @hole pending a final purity design.
            if in_hole {
                self.diags.push(Diagnostic::error(
                    "C501",
                    format!(
                        "atomic resource '{root}' access is forbidden inside @hole modeled body (temporary mitigation)"
                    ),
                    loc.clone(),
                ));
            }
            return;
        }
        if !kind.is_lock() {
            return;
        }
        let target = match field {
            Some(f) => format!("{root}.{f}"),
            None => root.to_string(),
        };
        match held.iter().find(|h| h.resource == root) {
            None => {
                self.diags.push(
                    Diagnostic::error(
                        "C301",
                        format!("accessing protected lock resource '{target}' without holding lock '{root}'"),
                        loc.clone(),
                    )
                    .with_hint(format!("acquire `lock {root} {{ ... }}` before accessing '{target}'")),
                );
            }
            Some(h) if is_write && h.mode == LockMode::RwRead => {
                self.diags.push(
                    Diagnostic::error(
                        "C301",
                        format!("cannot write '{target}' while holding shared read lock '{root}'"),
                        loc.clone(),
                    )
                    .with_hint(format!("use `write {root} {{ ... }}` instead of `read {root}`")),
                );
            }
            Some(_) => {}
        }
    }
}

fn compute_impure_functions<'a>(functions: &HashMap<&'a str, &'a FnDecl>) -> HashSet<&'a str> {
    let mut impure: HashSet<&'a str> = HashSet::new();
    for (name, f) in functions {
        let direct = f.is_async
            || match &f.body {
                FnBody::Block(b) => block_has_impure_op(b, functions),
                FnBody::Hole(h) => h
                    .modeled_body
                    .as_ref()
                    .is_some_and(|b| block_has_impure_op(b, functions)),
            };
        if direct {
            impure.insert(*name);
        }
    }
    loop {
        let mut changed = false;
        for (name, f) in functions {
            if impure.contains(*name) {
                continue;
            }
            let calls_impure = match &f.body {
                FnBody::Block(b) => block_calls_impure(b, &impure, functions),
                FnBody::Hole(h) => h
                    .modeled_body
                    .as_ref()
                    .is_some_and(|b| block_calls_impure(b, &impure, functions)),
            };
            if calls_impure {
                impure.insert(*name);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    impure
}

fn block_has_impure_op(block: &Block, functions: &HashMap<&str, &FnDecl>) -> bool {
    block.stmts.iter().any(|s| match s {
        Stmt::Lock { .. }
        | Stmt::Unlock { .. }
        | Stmt::WaitWhile { .. }
        | Stmt::Notify { .. }
        | Stmt::SemOp { .. }
        | Stmt::Send { .. }
        | Stmt::AtomicStore { .. }
        | Stmt::Select { .. }
        | Stmt::Scope { .. }
        | Stmt::Join { .. }
        | Stmt::Await { .. } => true,
        Stmt::Let {
            init:
                LetInit::Recv { .. }
                | LetInit::Spawn { .. }
                | LetInit::AtomicLoad { .. }
                | LetInit::AtomicCas { .. },
            ..
        } => true,
        Stmt::Let {
            init: LetInit::Call { func, .. },
            ..
        }
        | Stmt::CallStmt { func, .. } => {
            func.len() != 1 || !functions.contains_key(func[0].as_str())
        }
        Stmt::If {
            then_body,
            else_body,
            ..
        } => {
            block_has_impure_op(then_body, functions)
                || else_body
                    .as_ref()
                    .is_some_and(|b| block_has_impure_op(b, functions))
        }
        Stmt::While { body, .. } => block_has_impure_op(body, functions),
        Stmt::Match { arms, .. } => arms
            .iter()
            .any(|a| block_has_impure_op(&a.body, functions)),
        Stmt::Hole(h) => h
            .modeled_body
            .as_ref()
            .is_some_and(|b| block_has_impure_op(b, functions)),
        _ => false,
    })
}

fn block_calls_impure(
    block: &Block,
    impure: &HashSet<&str>,
    functions: &HashMap<&str, &FnDecl>,
) -> bool {
    block.stmts.iter().any(|s| match s {
        Stmt::Let {
            init: LetInit::Call { func, .. },
            ..
        }
        | Stmt::CallStmt { func, .. } => {
            func.len() != 1
                || !functions.contains_key(func[0].as_str())
                || impure.contains(func[0].as_str())
        }
        Stmt::If {
            then_body,
            else_body,
            ..
        } => {
            block_calls_impure(then_body, impure, functions)
                || else_body
                    .as_ref()
                    .is_some_and(|b| block_calls_impure(b, impure, functions))
        }
        Stmt::While { body, .. } => block_calls_impure(body, impure, functions),
        Stmt::Match { arms, .. } => arms
            .iter()
            .any(|a| block_calls_impure(&a.body, impure, functions)),
        Stmt::Hole(h) => h
            .modeled_body
            .as_ref()
            .is_some_and(|b| block_calls_impure(b, impure, functions)),
        _ => false,
    })
}
