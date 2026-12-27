//! Concurrent system design dialect (`conc`): ownership-first resources,
//! lexical RAII lock regions, structured concurrency, and unified `@hole` sites.

use concir_core::expr::CoreExpr;
use concir_core::interfaces::{
    ActionLabel, Effect, MemoryEffectInterface, Mutability, ObservableActionInterface, RepairLayer,
    RepairableRegionInterface,
};
use concir_core::loc::Location;
use concir_core::ty::Type;
use serde::{Deserialize, Serialize};

use crate::spec::VerifyBlock;

/// Explicit atomic memory ordering matching `std::sync::atomic::Ordering`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryOrder {
    Relaxed,
    Acquire,
    Release,
    AcqRel,
    SeqCst,
}

/// Lock acquisition mode for `lock` / `read` / `write` regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
    Mutex,
    RwRead,
    RwWrite,
}

/// Owned field declaration inside `mutex` or `rwlock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldInit {
    pub name: String,
    pub ty: Type,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init: Option<CoreExpr>,
    #[serde(default)]
    pub loc: Location,
}

impl FieldInit {
    pub fn strip_spans(&self) -> Self {
        Self {
            name: self.name.clone(),
            ty: self.ty.clone(),
            init: self.init.clone(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Synchronization and shared-state resource kinds (eliminating redundant `kind`/`type` pairs
/// and the separate `protection` mapping table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceKind {
    Mutex {
        #[serde(default)]
        is_async: bool,
        fields: Vec<FieldInit>,
    },
    RwLock {
        #[serde(default)]
        is_async: bool,
        fields: Vec<FieldInit>,
    },
    Condvar {
        on_lock: Vec<String>,
    },
    Channel {
        elem_ty: Type,
        capacity: usize,
    },
    Semaphore {
        permits: u32,
    },
    Atomic {
        ty: Type,
        init: CoreExpr,
    },
    Var {
        ty: Type,
        init: CoreExpr,
    },
}

impl ResourceKind {
    pub fn is_lock(&self) -> bool {
        matches!(self, ResourceKind::Mutex { .. } | ResourceKind::RwLock { .. })
    }

    pub fn is_async_lock(&self) -> bool {
        matches!(
            self,
            ResourceKind::Mutex { is_async: true, .. }
                | ResourceKind::RwLock { is_async: true, .. }
        )
    }

    pub fn strip_spans(&self) -> Self {
        match self {
            ResourceKind::Mutex { is_async, fields } => ResourceKind::Mutex {
                is_async: *is_async,
                fields: fields.iter().map(FieldInit::strip_spans).collect(),
            },
            ResourceKind::RwLock { is_async, fields } => ResourceKind::RwLock {
                is_async: *is_async,
                fields: fields.iter().map(FieldInit::strip_spans).collect(),
            },
            other => other.clone(),
        }
    }
}

/// Named resource declaration inside a `design` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceDecl {
    #[serde(default)]
    pub is_pub: bool,
    pub name: String,
    pub kind: ResourceKind,
    #[serde(default)]
    pub loc: Location,
}

impl ResourceDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            is_pub: self.is_pub,
            name: self.name.clone(),
            kind: self.kind.strip_spans(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// State gluing invariant connecting a refined `spec` expression to a `design` expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlueDecl {
    pub expr: CoreExpr,
    #[serde(default)]
    pub loc: Location,
}

impl GlueDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            expr: self.expr.clone(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Effect annotation on an `@hole` site: `[reads(x), writes(y)]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoleEffectKind {
    Reads,
    Writes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoleEffect {
    pub kind: HoleEffectKind,
    pub target: CoreExpr,
}

/// Unified sequential fill site (`@hole id("desc") [effects] { modeled_body } emit ms`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoleSpec {
    pub id: String,
    pub desc: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<HoleEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modeled_body: Option<Block>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emit: Option<String>,
    #[serde(default)]
    pub loc: Location,
}

impl HoleSpec {
    pub fn strip_spans(&self) -> Self {
        Self {
            id: self.id.clone(),
            desc: self.desc.clone(),
            effects: self.effects.clone(),
            modeled_body: self.modeled_body.as_ref().map(Block::strip_spans),
            emit: self.emit.clone(),
            loc: self.loc.strip_spans(),
        }
    }
}

impl RepairableRegionInterface for HoleSpec {
    fn repair_layer(&self) -> RepairLayer {
        RepairLayer::Hole
    }

    fn mutability(&self) -> Mutability {
        Mutability::Mutable
    }

    fn region_id(&self) -> Option<&str> {
        Some(&self.id)
    }

    fn location(&self) -> &Location {
        &self.loc
    }
}

/// Concurrent task or entry declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDecl {
    #[serde(default)]
    pub is_pub: bool,
    #[serde(default)]
    pub is_async: bool,
    #[serde(default)]
    pub is_entry: bool,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound: Option<usize>,
    pub body: Block,
    #[serde(default)]
    pub loc: Location,
}

impl TaskDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            is_pub: self.is_pub,
            is_async: self.is_async,
            is_entry: self.is_entry,
            name: self.name.clone(),
            bound: self.bound,
            body: self.body.strip_spans(),
            loc: self.loc.strip_spans(),
        }
    }
}

impl RepairableRegionInterface for TaskDecl {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub ty: Type,
}

/// Body of a helper function: concrete block or function-level `@hole`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FnBody {
    Block(Block),
    Hole(HoleSpec),
}

impl FnBody {
    pub fn strip_spans(&self) -> Self {
        match self {
            FnBody::Block(b) => FnBody::Block(b.strip_spans()),
            FnBody::Hole(h) => FnBody::Hole(h.strip_spans()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FnDecl {
    #[serde(default)]
    pub is_pub: bool,
    #[serde(default)]
    pub is_async: bool,
    pub name: String,
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<Type>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_locks: Vec<String>,
    pub body: FnBody,
    #[serde(default)]
    pub loc: Location,
}

impl FnDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            is_pub: self.is_pub,
            is_async: self.is_async,
            name: self.name.clone(),
            params: self.params.clone(),
            returns: self.returns.clone(),
            requires_locks: self.requires_locks.clone(),
            body: self.body.strip_spans(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Lexical statement block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    #[serde(default)]
    pub stmts: Vec<Stmt>,
    #[serde(default)]
    pub loc: Location,
}

impl Block {
    pub fn strip_spans(&self) -> Self {
        Self {
            stmts: self.stmts.iter().map(Stmt::strip_spans).collect(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Right-hand side of a `let` binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LetInit {
    Expr(CoreExpr),
    Recv {
        channel: String,
    },
    Spawn {
        func: Vec<String>,
        #[serde(default)]
        args: Vec<CoreExpr>,
    },
    Call {
        func: Vec<String>,
        #[serde(default)]
        args: Vec<CoreExpr>,
    },
    AtomicLoad {
        resource: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ordering: Option<MemoryOrder>,
    },
    AtomicCas {
        resource: String,
        expected: CoreExpr,
        desired: CoreExpr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ordering: Option<MemoryOrder>,
    },
}

/// Target awaited by `await ...`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum AwaitTarget {
    Handle(String),
    Call {
        func: Vec<String>,
        #[serde(default)]
        args: Vec<CoreExpr>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum MatchPattern {
    Wildcard,
    Variant(String),
    Int(#[serde(with = "concir_core::arena::serde_i128")] i128),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchArm {
    pub pattern: MatchPattern,
    pub body: Block,
    #[serde(default)]
    pub loc: Location,
}

impl MatchArm {
    pub fn strip_spans(&self) -> Self {
        Self {
            pattern: self.pattern.clone(),
            body: self.body.strip_spans(),
            loc: self.loc.strip_spans(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SelectArm {
    Recv {
        channel: String,
        binding: String,
        body: Block,
        #[serde(default)]
        loc: Location,
    },
    Wait {
        condvar: String,
        cond: CoreExpr,
        body: Block,
        #[serde(default)]
        loc: Location,
    },
    Acquire {
        semaphore: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<u32>,
        body: Block,
        #[serde(default)]
        loc: Location,
    },
    Default {
        body: Block,
        #[serde(default)]
        loc: Location,
    },
}

impl SelectArm {
    pub fn strip_spans(&self) -> Self {
        match self {
            SelectArm::Recv {
                channel,
                binding,
                body,
                loc,
            } => SelectArm::Recv {
                channel: channel.clone(),
                binding: binding.clone(),
                body: body.strip_spans(),
                loc: loc.strip_spans(),
            },
            SelectArm::Wait {
                condvar,
                cond,
                body,
                loc,
            } => SelectArm::Wait {
                condvar: condvar.clone(),
                cond: cond.clone(),
                body: body.strip_spans(),
                loc: loc.strip_spans(),
            },
            SelectArm::Acquire {
                semaphore,
                count,
                body,
                loc,
            } => SelectArm::Acquire {
                semaphore: semaphore.clone(),
                count: *count,
                body: body.strip_spans(),
                loc: loc.strip_spans(),
            },
            SelectArm::Default { body, loc } => SelectArm::Default {
                body: body.strip_spans(),
                loc: loc.strip_spans(),
            },
        }
    }
}

mod stmt;
pub use stmt::*;
