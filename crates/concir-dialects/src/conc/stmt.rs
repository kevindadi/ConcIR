use super::*;

/// Structured statement in the `conc` dialect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Stmt {
    Lock {
        mode: LockMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        guard: Option<String>,
        resource: Vec<String>,
        body: Block,
        #[serde(default)]
        loc: Location,
    },
    Unlock {
        guard: String,
        #[serde(default)]
        loc: Location,
    },
    WaitWhile {
        condvar: String,
        cond: CoreExpr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<Block>,
        #[serde(default)]
        loc: Location,
    },
    Notify {
        condvar: String,
        all: bool,
        #[serde(default)]
        loc: Location,
    },
    SemOp {
        resource: String,
        acquire: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<u32>,
        #[serde(default)]
        loc: Location,
    },
    Send {
        channel: String,
        value: CoreExpr,
        #[serde(default)]
        loc: Location,
    },
    AtomicStore {
        resource: String,
        value: CoreExpr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ordering: Option<MemoryOrder>,
        #[serde(default)]
        loc: Location,
    },
    Let {
        #[serde(default)]
        is_mut: bool,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ty: Option<Type>,
        init: LetInit,
        #[serde(default)]
        loc: Location,
    },
    Assign {
        target: CoreExpr,
        value: CoreExpr,
        #[serde(default)]
        loc: Location,
    },
    CallStmt {
        func: Vec<String>,
        #[serde(default)]
        args: Vec<CoreExpr>,
        #[serde(default)]
        loc: Location,
    },
    If {
        cond: CoreExpr,
        then_body: Block,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        else_body: Option<Block>,
        #[serde(default)]
        loc: Location,
    },
    While {
        cond: CoreExpr,
        body: Block,
        #[serde(default)]
        loc: Location,
    },
    Match {
        scrutinee: CoreExpr,
        arms: Vec<MatchArm>,
        #[serde(default)]
        loc: Location,
    },
    Select {
        arms: Vec<SelectArm>,
        #[serde(default)]
        loc: Location,
    },
    Scope {
        tasks: Vec<String>,
        #[serde(default)]
        loc: Location,
    },
    Join {
        handle: String,
        #[serde(default)]
        loc: Location,
    },
    Await {
        target: AwaitTarget,
        #[serde(default)]
        loc: Location,
    },
    Hole(HoleSpec),
    Emit {
        milestone: String,
        #[serde(default)]
        loc: Location,
    },
    Return {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<CoreExpr>,
        #[serde(default)]
        loc: Location,
    },
}

impl Stmt {
    pub fn strip_spans(&self) -> Self {
        match self {
            Stmt::Lock {
                mode,
                guard,
                resource,
                body,
                loc,
            } => Stmt::Lock {
                mode: *mode,
                guard: guard.clone(),
                resource: resource.clone(),
                body: body.strip_spans(),
                loc: loc.strip_spans(),
            },
            Stmt::Unlock { guard, loc } => Stmt::Unlock {
                guard: guard.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::WaitWhile {
                condvar,
                cond,
                body,
                loc,
            } => Stmt::WaitWhile {
                condvar: condvar.clone(),
                cond: cond.clone(),
                body: body.as_ref().map(Block::strip_spans),
                loc: loc.strip_spans(),
            },
            Stmt::Notify { condvar, all, loc } => Stmt::Notify {
                condvar: condvar.clone(),
                all: *all,
                loc: loc.strip_spans(),
            },
            Stmt::SemOp {
                resource,
                acquire,
                count,
                loc,
            } => Stmt::SemOp {
                resource: resource.clone(),
                acquire: *acquire,
                count: *count,
                loc: loc.strip_spans(),
            },
            Stmt::Send {
                channel,
                value,
                loc,
            } => Stmt::Send {
                channel: channel.clone(),
                value: value.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::AtomicStore {
                resource,
                value,
                ordering,
                loc,
            } => Stmt::AtomicStore {
                resource: resource.clone(),
                value: value.clone(),
                ordering: *ordering,
                loc: loc.strip_spans(),
            },
            Stmt::Let {
                is_mut,
                name,
                ty,
                init,
                loc,
            } => Stmt::Let {
                is_mut: *is_mut,
                name: name.clone(),
                ty: ty.clone(),
                init: init.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::Assign { target, value, loc } => Stmt::Assign {
                target: target.clone(),
                value: value.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::CallStmt { func, args, loc } => Stmt::CallStmt {
                func: func.clone(),
                args: args.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::If {
                cond,
                then_body,
                else_body,
                loc,
            } => Stmt::If {
                cond: cond.clone(),
                then_body: then_body.strip_spans(),
                else_body: else_body.as_ref().map(Block::strip_spans),
                loc: loc.strip_spans(),
            },
            Stmt::While { cond, body, loc } => Stmt::While {
                cond: cond.clone(),
                body: body.strip_spans(),
                loc: loc.strip_spans(),
            },
            Stmt::Match {
                scrutinee,
                arms,
                loc,
            } => Stmt::Match {
                scrutinee: scrutinee.clone(),
                arms: arms.iter().map(MatchArm::strip_spans).collect(),
                loc: loc.strip_spans(),
            },
            Stmt::Select { arms, loc } => Stmt::Select {
                arms: arms.iter().map(SelectArm::strip_spans).collect(),
                loc: loc.strip_spans(),
            },
            Stmt::Scope { tasks, loc } => Stmt::Scope {
                tasks: tasks.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::Join { handle, loc } => Stmt::Join {
                handle: handle.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::Await { target, loc } => Stmt::Await {
                target: target.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::Hole(h) => Stmt::Hole(h.strip_spans()),
            Stmt::Emit { milestone, loc } => Stmt::Emit {
                milestone: milestone.clone(),
                loc: loc.strip_spans(),
            },
            Stmt::Return { value, loc } => Stmt::Return {
                value: value.clone(),
                loc: loc.strip_spans(),
            },
        }
    }
}

impl MemoryEffectInterface for Stmt {
    fn memory_effects(&self) -> Vec<Effect> {
        let mut out = Vec::new();
        match self {
            Stmt::Lock { resource, .. } => {
                let name = resource.join("::");
                out.push(Effect::Acquire(name));
                out.push(Effect::MayBlock);
            }
            Stmt::Unlock { guard, .. } => out.push(Effect::Release(guard.clone())),
            Stmt::WaitWhile { condvar, cond, .. } => {
                for r in cond.referenced_roots() {
                    out.push(Effect::Read(r));
                }
                out.push(Effect::Acquire(condvar.clone()));
                out.push(Effect::MayBlock);
            }
            Stmt::Notify { condvar, .. } => out.push(Effect::Write(condvar.clone())),
            Stmt::SemOp {
                resource, acquire, ..
            } => {
                if *acquire {
                    out.push(Effect::Acquire(resource.clone()));
                    out.push(Effect::MayBlock);
                } else {
                    out.push(Effect::Release(resource.clone()));
                }
            }
            Stmt::Send { channel, value, .. } => {
                for r in value.referenced_roots() {
                    out.push(Effect::Read(r));
                }
                out.push(Effect::Write(channel.clone()));
                out.push(Effect::MayBlock);
            }
            Stmt::AtomicStore {
                resource, value, ..
            } => {
                for r in value.referenced_roots() {
                    out.push(Effect::Read(r));
                }
                out.push(Effect::Write(resource.clone()));
            }
            Stmt::Let { init, .. } => match init {
                LetInit::Expr(e) => {
                    for r in e.referenced_roots() {
                        out.push(Effect::Read(r));
                    }
                }
                LetInit::Recv { channel } => {
                    out.push(Effect::Read(channel.clone()));
                    out.push(Effect::Write(channel.clone()));
                    out.push(Effect::MayBlock);
                }
                LetInit::Spawn { args, .. } | LetInit::Call { args, .. } => {
                    for arg in args {
                        for r in arg.referenced_roots() {
                            out.push(Effect::Read(r));
                        }
                    }
                }
                LetInit::AtomicLoad { resource, .. } => {
                    out.push(Effect::Read(resource.clone()));
                }
                LetInit::AtomicCas {
                    resource,
                    expected,
                    desired,
                    ..
                } => {
                    for r in expected.referenced_roots() {
                        out.push(Effect::Read(r));
                    }
                    for r in desired.referenced_roots() {
                        out.push(Effect::Read(r));
                    }
                    out.push(Effect::Read(resource.clone()));
                    out.push(Effect::Write(resource.clone()));
                }
            },
            Stmt::CallStmt { args, .. } => {
                for arg in args {
                    for r in arg.referenced_roots() {
                        out.push(Effect::Read(r));
                    }
                }
            }
            Stmt::Assign { target, value, .. } => {
                for r in value.referenced_roots() {
                    out.push(Effect::Read(r));
                }
                for r in target.referenced_roots() {
                    out.push(Effect::Write(r));
                }
            }
            Stmt::If { cond, .. } | Stmt::While { cond, .. } => {
                for r in cond.referenced_roots() {
                    out.push(Effect::Read(r));
                }
            }
            Stmt::Match { scrutinee, .. } => {
                for r in scrutinee.referenced_roots() {
                    out.push(Effect::Read(r));
                }
            }
            Stmt::Select { arms, .. } => {
                for arm in arms {
                    match arm {
                        SelectArm::Recv { channel, .. } => {
                            out.push(Effect::Read(channel.clone()));
                            out.push(Effect::Write(channel.clone()));
                            out.push(Effect::MayBlock);
                        }
                        SelectArm::Wait { condvar, cond, .. } => {
                            for r in cond.referenced_roots() {
                                out.push(Effect::Read(r));
                            }
                            out.push(Effect::Acquire(condvar.clone()));
                            out.push(Effect::MayBlock);
                        }
                        SelectArm::Acquire { semaphore, .. } => {
                            out.push(Effect::Acquire(semaphore.clone()));
                            out.push(Effect::MayBlock);
                        }
                        SelectArm::Default { .. } => {}
                    }
                }
            }
            Stmt::Await { target, .. } => {
                if let AwaitTarget::Call { args, .. } = target {
                    for arg in args {
                        for r in arg.referenced_roots() {
                            out.push(Effect::Read(r));
                        }
                    }
                }
                out.push(Effect::Yield);
                out.push(Effect::MayBlock);
            }
            Stmt::Join { .. } | Stmt::Scope { .. } => out.push(Effect::MayBlock),
            Stmt::Hole(h) => {
                for eff in &h.effects {
                    for r in eff.target.referenced_roots() {
                        match eff.kind {
                            HoleEffectKind::Reads => out.push(Effect::Read(r)),
                            HoleEffectKind::Writes => out.push(Effect::Write(r)),
                        }
                    }
                }
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    for r in v.referenced_roots() {
                        out.push(Effect::Read(r));
                    }
                }
            }
            Stmt::Emit { .. } => {}
        }
        out
    }
}

impl ObservableActionInterface for Stmt {
    fn observable_action(&self) -> ActionLabel {
        match self {
            Stmt::Emit { milestone, .. } => ActionLabel::Milestone(milestone.clone()),
            Stmt::Hole(h) => match &h.emit {
                Some(ms) => ActionLabel::Milestone(ms.clone()),
                None => ActionLabel::Tau,
            },
            Stmt::Lock { resource, .. } => ActionLabel::Sync {
                op: "lock".to_string(),
                resource: resource.join("::"),
            },
            Stmt::Unlock { guard, .. } => ActionLabel::Sync {
                op: "unlock".to_string(),
                resource: guard.clone(),
            },
            Stmt::WaitWhile { condvar, .. } => ActionLabel::Sync {
                op: "wait".to_string(),
                resource: condvar.clone(),
            },
            Stmt::Notify { condvar, all, .. } => ActionLabel::Sync {
                op: if *all { "notify_all" } else { "notify" }.to_string(),
                resource: condvar.clone(),
            },
            Stmt::SemOp {
                resource, acquire, ..
            } => ActionLabel::Sync {
                op: if *acquire { "acquire" } else { "release" }.to_string(),
                resource: resource.clone(),
            },
            Stmt::Send { channel, .. } => ActionLabel::Sync {
                op: "send".to_string(),
                resource: channel.clone(),
            },
            Stmt::Let {
                init: LetInit::Recv { channel },
                ..
            } => ActionLabel::Sync {
                op: "recv".to_string(),
                resource: channel.clone(),
            },
            _ => ActionLabel::Tau,
        }
    }
}

/// Top-level `design Name [refines Spec] { ... }` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignDecl {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refines: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<ResourceDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glues: Vec<GlueDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<FnDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifies: Vec<VerifyBlock>,
    #[serde(default)]
    pub loc: Location,
}

impl DesignDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            name: self.name.clone(),
            refines: self.refines.clone(),
            resources: self
                .resources
                .iter()
                .map(ResourceDecl::strip_spans)
                .collect(),
            glues: self.glues.iter().map(GlueDecl::strip_spans).collect(),
            tasks: self.tasks.iter().map(TaskDecl::strip_spans).collect(),
            functions: self.functions.iter().map(FnDecl::strip_spans).collect(),
            verifies: self.verifies.iter().map(VerifyBlock::strip_spans).collect(),
            loc: self.loc.strip_spans(),
        }
    }
}

impl RepairableRegionInterface for DesignDecl {
    fn repair_layer(&self) -> RepairLayer {
        RepairLayer::Design
    }

    fn mutability(&self) -> Mutability {
        Mutability::Mutable
    }

    fn region_id(&self) -> Option<&str> {
        Some(&self.name)
    }

    fn location(&self) -> &Location {
        &self.loc
    }
}

impl concir_core::interfaces::DialectVerifier for DesignDecl {
    fn verify_dialect(&self) -> Vec<concir_core::verdict::Diagnostic> {
        crate::conc_verify::verify_design(self, None, None)
    }
}
