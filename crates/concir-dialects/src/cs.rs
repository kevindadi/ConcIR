//! Critical-section SSA, initialization snapshot, and MIR facts dialect (`cs`).

use std::collections::{BTreeMap, BTreeSet};

use concir_core::expr::CoreExpr;
use concir_core::interfaces::DialectVerifier;
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::{Diagnostic, SoundnessBoundary};
use serde::{Deserialize, Serialize};

/// Exit classification for a critical section or constructor initialization proof obligation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitKind {
    Normal,
    DropExit,
    Init,
}

/// Post-state assignments along one critical-section exit path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsExit {
    pub kind: ExitKind,
    #[serde(default)]
    pub post: BTreeMap<String, CoreExpr>,
    #[serde(default)]
    pub loc: Location,
}

/// Branching terminator inside a [`CsBlock`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CsTerminator {
    Goto {
        target: u32,
    },
    Assume {
        cond: CoreExpr,
        target: u32,
    },
    Branch {
        cond: CoreExpr,
        then_bb: u32,
        else_bb: u32,
    },
    Exit(CsExit),
}

/// Basic block in SSA form inside a [`CriticalSection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsBlock {
    #[serde(default)]
    pub bindings: Vec<(String, CoreExpr)>,
    pub terminator: CsTerminator,
}

/// Unified critical-section IR shared between design-time SMT and Rust MIR SMT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticalSection {
    pub function: String,
    #[serde(default)]
    pub locks: Vec<String>,
    #[serde(default)]
    pub inputs: BTreeMap<String, Type>,
    #[serde(default)]
    pub blocks: Vec<CsBlock>,
    pub complete: bool,
    #[serde(default)]
    pub loc: Location,
}

/// Constructor initialization snapshot (`Mutex::new` / `RwLock::new` / design resource init).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitState {
    pub function: String,
    pub lock: String,
    #[serde(default)]
    pub values: BTreeMap<String, CoreExpr>,
    pub complete: bool,
    #[serde(default)]
    pub loc: Location,
}

/// Access kind for `O3` data-guard checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessKind {
    Read,
    Write,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurityFact {
    pub hole_id: String,
    pub pure: bool,
    #[serde(default)]
    pub chain: Vec<String>,
    #[serde(default)]
    pub loc: Location,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataGuardFact {
    pub field: String,
    pub access_kind: AccessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_lock: Option<String>,
    #[serde(default)]
    pub definitely_held_locks: BTreeSet<String>,
    #[serde(default)]
    pub loc: Location,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwaitSuspensionFact {
    pub fn_name: String,
    pub held_guard_type: String,
    pub resource: String,
    #[serde(default)]
    pub loc: Location,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToctouSplitFact {
    pub fn_name: String,
    pub resource: String,
    pub carried_var: String,
    #[serde(default)]
    pub loc: Location,
}

/// Static MIR / design analysis facts attached alongside [`CriticalSection`]s.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirFacts {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub o1_purity: Vec<PurityFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub o3_data_guards: Vec<DataGuardFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lock_across_await: Vec<AwaitSuspensionFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub toctou_splits: Vec<ToctouSplitFact>,
    #[serde(default)]
    pub soundness_boundary: SoundnessBoundary,
}

/// Top-level `cs` dialect module consumed by `concir-smt` and `concir-repair`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsModule {
    #[serde(default)]
    pub sections: Vec<CriticalSection>,
    #[serde(default)]
    pub initializations: Vec<InitState>,
    #[serde(default)]
    pub facts: MirFacts,
}

impl DialectVerifier for CsModule {
    fn verify_dialect(&self) -> Vec<Diagnostic> {
        let mut diags = Vec::new();
        for section in &self.sections {
            if section.blocks.is_empty() {
                diags.push(Diagnostic::error(
                    "CS001",
                    format!("critical section '{}' has no basic blocks", section.function),
                    section.loc.clone(),
                ));
                continue;
            }
            let len = section.blocks.len() as u32;
            for (idx, bb) in section.blocks.iter().enumerate() {
                match bb.terminator {
                    CsTerminator::Goto { target } | CsTerminator::Assume { target, .. }
                        if target >= len =>
                    {
                        diags.push(Diagnostic::error(
                            "CS002",
                            format!(
                                "critical section '{}' bb{idx} jumps to out-of-bounds target bb{target}",
                                section.function
                            ),
                            section.loc.clone(),
                        ));
                    }
                    CsTerminator::Branch {
                        then_bb, else_bb, ..
                    } if then_bb >= len || else_bb >= len => {
                        diags.push(Diagnostic::error(
                            "CS002",
                            format!(
                                "critical section '{}' bb{idx} branches to out-of-bounds block",
                                section.function
                            ),
                            section.loc.clone(),
                        ));
                    }
                    _ => {}
                }
            }
        }
        diags
    }
}
