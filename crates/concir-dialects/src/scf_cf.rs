//! Structured control flow (`scf`) and canonical CFG (`cf`) intermediate dialects.

use std::collections::BTreeMap;

use concir_core::expr::CoreExpr;
use concir_core::interfaces::DialectVerifier;
use concir_core::loc::Location;
use concir_core::verdict::Diagnostic;
use serde::{Deserialize, Serialize};

use crate::conc::{LockMode, MemoryOrder};

/// Structured control-flow operations lowered from `conc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScfOp {
    Assign {
        target: CoreExpr,
        value: CoreExpr,
        #[serde(default)]
        loc: Location,
    },
    AcquireLock {
        resource: String,
        mode: LockMode,
        #[serde(default)]
        loc: Location,
    },
    ReleaseLock {
        resource: String,
        mode: LockMode,
        #[serde(default)]
        loc: Location,
    },
    CondvarWait {
        condvar: String,
        lock: String,
        #[serde(default)]
        loc: Location,
    },
    CondvarNotify {
        condvar: String,
        all: bool,
        #[serde(default)]
        loc: Location,
    },
    Semaphore {
        resource: String,
        acquire: bool,
        count: u32,
        #[serde(default)]
        loc: Location,
    },
    ChannelSend {
        channel: String,
        value: CoreExpr,
        #[serde(default)]
        loc: Location,
    },
    ChannelRecv {
        channel: String,
        dst: String,
        #[serde(default)]
        loc: Location,
    },
    AtomicOp {
        resource: String,
        op: String,
        ordering: MemoryOrder,
        #[serde(default)]
        loc: Location,
    },
    Emit {
        milestone: String,
        #[serde(default)]
        loc: Location,
    },
    If {
        cond: CoreExpr,
        then_ops: Vec<ScfOp>,
        else_ops: Vec<ScfOp>,
        #[serde(default)]
        loc: Location,
    },
    While {
        cond: CoreExpr,
        body: Vec<ScfOp>,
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

/// Canonical flat CFG operation (supports non-lexical lock acquire/release from Rust MIR).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CfOp {
    Assign {
        target: CoreExpr,
        value: CoreExpr,
        #[serde(default)]
        loc: Location,
    },
    LockAcquire {
        resource: String,
        mode: LockMode,
        #[serde(default)]
        loc: Location,
    },
    LockRelease {
        resource: String,
        mode: LockMode,
        #[serde(default)]
        loc: Location,
    },
    CondvarWait {
        condvar: String,
        lock: String,
        #[serde(default)]
        loc: Location,
    },
    CondvarNotify {
        condvar: String,
        all: bool,
        #[serde(default)]
        loc: Location,
    },
    Semaphore {
        resource: String,
        acquire: bool,
        count: u32,
        #[serde(default)]
        loc: Location,
    },
    ChannelSend {
        channel: String,
        value: CoreExpr,
        #[serde(default)]
        loc: Location,
    },
    ChannelRecv {
        channel: String,
        dst: String,
        #[serde(default)]
        loc: Location,
    },
    AtomicOp {
        resource: String,
        op: String,
        ordering: MemoryOrder,
        #[serde(default)]
        loc: Location,
    },
    Emit {
        milestone: String,
        #[serde(default)]
        loc: Location,
    },
    Call {
        func: String,
        #[serde(default)]
        args: Vec<CoreExpr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dst: Option<String>,
        #[serde(default)]
        loc: Location,
    },
}

/// Terminator of a canonical [`CfBlock`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CfTerminator {
    Br {
        target: u32,
    },
    CondBr {
        cond: CoreExpr,
        then_bb: u32,
        else_bb: u32,
    },
    Switch {
        scrutinee: CoreExpr,
        cases: BTreeMap<String, u32>,
        default: u32,
    },
    Return {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<CoreExpr>,
    },
}

/// One canonical basic block in the `cf` dialect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfBlock {
    #[serde(default)]
    pub ops: Vec<CfOp>,
    pub terminator: CfTerminator,
    #[serde(default)]
    pub loc: Location,
}

/// Lowered function body in canonical CFG form (`cf`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfFunction {
    pub name: String,
    pub is_async: bool,
    #[serde(default)]
    pub blocks: Vec<CfBlock>,
    #[serde(default)]
    pub loc: Location,
}

impl DialectVerifier for CfFunction {
    fn verify_dialect(&self) -> Vec<Diagnostic> {
        let mut diags = Vec::new();
        let len = self.blocks.len() as u32;
        if len == 0 {
            diags.push(Diagnostic::error(
                "CF001",
                format!("cf function '{}' has no basic blocks", self.name),
                self.loc.clone(),
            ));
            return diags;
        }
        for (idx, bb) in self.blocks.iter().enumerate() {
            let mut check_target = |target: u32| {
                if target >= len {
                    diags.push(Diagnostic::error(
                        "CF002",
                        format!(
                            "cf function '{}' bb{idx} references out-of-bounds block bb{target}",
                            self.name
                        ),
                        bb.loc.clone(),
                    ));
                }
            };
            match &bb.terminator {
                CfTerminator::Br { target } => check_target(*target),
                CfTerminator::CondBr {
                    then_bb, else_bb, ..
                } => {
                    check_target(*then_bb);
                    check_target(*else_bb);
                }
                CfTerminator::Switch { cases, default, .. } => {
                    for &t in cases.values() {
                        check_target(t);
                    }
                    check_target(*default);
                }
                CfTerminator::Return { .. } => {}
            }
        }
        diags
    }
}
