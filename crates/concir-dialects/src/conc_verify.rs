//! Static dialect verifier for the `conc` dialect.
//!
//! Enforces ownership-first lock discipline (`C301`/`C302`), `lock_across_await` (`C401`/`C402`),
//! `@hole` purity (`C501`), task bounds (`C201`), non-empty `scope` (`C202`), and milestone checks.

use std::collections::{HashMap, HashSet};

use concir_core::expr::CoreExpr;
use concir_core::interfaces::DialectVerifier;
use concir_core::verdict::Diagnostic;

use crate::conc::{
    Block, DesignDecl, FnBody, LetInit, LockMode, ResourceKind, SelectArm, Stmt,
};
use crate::req::SpecDecl;
use crate::ConcUnit;

#[derive(Debug, Clone)]
struct HeldLock {
    resource: String,
    mode: LockMode,
    guard: Option<String>,
    is_async: bool,
}

struct CheckCtx<'a> {
    design: &'a DesignDecl,
    resources: HashMap<&'a str, &'a ResourceKind>,
    refined_spec: Option<&'a SpecDecl>,
    is_async_fn: bool,
    seen_holes: HashSet<String>,
    diags: Vec<Diagnostic>,
}

pub(crate) fn verify_design(design: &DesignDecl, unit: Option<&ConcUnit>) -> Vec<Diagnostic> {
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
            ResourceKind::Channel { elem_ty, .. } => {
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
        (Some(path), Some(u)) => match u.find_spec(path) {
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
    for func in &design.functions {
        if !seen_fns.insert(func.name.as_str()) {
            diags.push(Diagnostic::error(
                "C101",
                format!("duplicate function '{}' in design '{}'", func.name, design.name),
                func.loc.clone(),
            ));
        }
    }

    let mut ctx = CheckCtx {
        design,
        resources,
        refined_spec,
        is_async_fn: false,
        seen_holes: HashSet::new(),
        diags,
    };

    for task in &design.tasks {
        ctx.is_async_fn = task.is_async;
        let mut held = Vec::new();
        ctx.check_block(&task.body, &mut held, false);
    }

    for func in &design.functions {
        ctx.is_async_fn = func.is_async;
        let mut held: Vec<HeldLock> = func
            .requires_locks
            .iter()
            .map(|l| HeldLock {
                resource: l.clone(),
                mode: LockMode::Mutex,
                guard: None,
                is_async: ctx
                    .resources
                    .get(l.as_str())
                    .is_some_and(|k| k.is_async_lock()),
            })
            .collect();
        match &func.body {
            FnBody::Block(block) => ctx.check_block(block, &mut held, false),
            FnBody::Hole(hole) => {
                ctx.register_hole(hole);
                if let Some(body) = &hole.modeled_body {
                    ctx.check_block(body, &mut held, true);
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

    fn check_block(&mut self, block: &Block, held: &mut Vec<HeldLock>, in_hole: bool) {
        for stmt in &block.stmts {
            self.check_stmt(stmt, held, in_hole);
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt, held: &mut Vec<HeldLock>, in_hole: bool) {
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
                    Some(k) if k.is_lock() => k.is_async_lock(),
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
                if held.iter().any(|h| h.resource == rname) {
                    self.diags.push(Diagnostic::error(
                        "C304",
                        format!("re-entrant double lock on '{rname}'"),
                        loc.clone(),
                    ));
                }
                let mut inner_held = held.clone();
                inner_held.push(HeldLock {
                    resource: rname,
                    mode: *mode,
                    guard: guard.clone(),
                    is_async,
                });
                self.check_block(body, &mut inner_held, false);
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
                if let Some(pos) = held
                    .iter()
                    .rposition(|h| h.guard.as_deref() == Some(guard.as_str()))
                {
                    held.remove(pos);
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
                if let Some(ResourceKind::Condvar { on_lock }) =
                    self.resources.get(condvar.as_str()).copied()
                {
                    let required = on_lock.join("::");
                    if !held.iter().any(|h| h.resource == required) {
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
                } else {
                    self.diags.push(Diagnostic::error(
                        "C102",
                        format!("unknown condvar '{condvar}'"),
                        loc.clone(),
                    ));
                }
                self.check_expr_access(cond, held, false, loc);
                if let Some(b) = body {
                    self.check_block(b, held, false);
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
                self.check_expr_access(value, held, false, loc);
            }
            Stmt::AtomicStore { value, loc, .. } => {
                self.check_expr_access(value, held, false, loc);
            }
            Stmt::Let { init, loc, .. } => match init {
                LetInit::Expr(e) => self.check_expr_access(e, held, false, loc),
                LetInit::Recv { .. } | LetInit::Spawn { .. } => {
                    if in_hole {
                        self.diags.push(Diagnostic::error(
                            "C501",
                            "concurrent operation is forbidden inside @hole modeled body",
                            loc.clone(),
                        ));
                    }
                }
                LetInit::Call { args, .. } => {
                    for arg in args {
                        self.check_expr_access(arg, held, false, loc);
                    }
                }
                LetInit::AtomicCas {
                    expected, desired, ..
                } => {
                    self.check_expr_access(expected, held, false, loc);
                    self.check_expr_access(desired, held, false, loc);
                }
                LetInit::AtomicLoad { .. } => {}
            },
            Stmt::Assign { target, value, loc } => {
                self.check_expr_access(value, held, false, loc);
                self.check_expr_access(target, held, true, loc);
            }
            Stmt::CallStmt { args, loc, .. } => {
                for arg in args {
                    self.check_expr_access(arg, held, false, loc);
                }
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                loc,
            } => {
                self.check_expr_access(cond, held, false, loc);
                let mut then_held = held.clone();
                self.check_block(then_body, &mut then_held, in_hole);
                if let Some(eb) = else_body {
                    let mut else_held = held.clone();
                    self.check_block(eb, &mut else_held, in_hole);
                }
            }
            Stmt::While { cond, body, loc } => {
                self.check_expr_access(cond, held, false, loc);
                let mut body_held = held.clone();
                self.check_block(body, &mut body_held, in_hole);
            }
            Stmt::Match {
                scrutinee,
                arms,
                loc,
            } => {
                self.check_expr_access(scrutinee, held, false, loc);
                for arm in arms {
                    let mut arm_held = held.clone();
                    self.check_block(&arm.body, &mut arm_held, in_hole);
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
                for arm in arms {
                    let mut arm_held = held.clone();
                    match arm {
                        SelectArm::Recv { body, .. } | SelectArm::Acquire { body, .. } | SelectArm::Default { body, .. } => {
                            self.check_block(body, &mut arm_held, false);
                        }
                        SelectArm::Wait {
                            cond, body, loc, ..
                        } => {
                            self.check_expr_access(cond, &arm_held, false, loc);
                            self.check_block(body, &mut arm_held, false);
                        }
                    }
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
            Stmt::Await { loc, .. } => {
                if in_hole {
                    self.diags.push(Diagnostic::error(
                        "C501",
                        "await is forbidden inside @hole modeled body",
                        loc.clone(),
                    ));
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
                for lock in held.iter() {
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
                    let mut inner_held = held.clone();
                    self.check_block(body, &mut inner_held, true);
                }
            }
            Stmt::Emit { milestone, loc } => self.check_milestone(milestone, loc),
            Stmt::Return { value, loc } => {
                if let Some(v) = value {
                    self.check_expr_access(v, held, false, loc);
                }
            }
        }
    }

    fn check_expr_access(
        &mut self,
        expr: &CoreExpr,
        held: &[HeldLock],
        is_write: bool,
        loc: &concir_core::loc::Location,
    ) {
        for (root, field) in expr.field_accesses() {
            let Some(kind) = self.resources.get(root.as_str()).copied() else {
                continue;
            };
            if !kind.is_lock() {
                continue;
            }
            match held.iter().find(|h| h.resource == root) {
                None => {
                    self.diags.push(
                        Diagnostic::error(
                            "C301",
                            format!("accessing protected field '{root}.{field}' without holding lock '{root}'"),
                            loc.clone(),
                        )
                        .with_hint(format!("acquire `lock {root} {{ ... }}` before accessing '{root}.{field}'")),
                    );
                }
                Some(h) if is_write && h.mode == LockMode::RwRead => {
                    self.diags.push(
                        Diagnostic::error(
                            "C301",
                            format!("cannot write '{root}.{field}' while holding shared read lock '{root}'"),
                            loc.clone(),
                        )
                        .with_hint(format!("use `write {root} {{ ... }}` instead of `read {root}`")),
                    );
                }
                Some(_) => {}
            }
        }
    }
}
