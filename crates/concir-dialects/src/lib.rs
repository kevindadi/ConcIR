//! MLIR-style dialect definitions, static verifiers, and semantic requirement diffing.
//!
//! # Six-Dialect Matrix
//!
//! | Dialect | Layer | Core Entities | Primary Consumers |
//! | :--- | :--- | :--- | :--- |
//! | [`req`] | Requirement (lock-free) | `spec`, `state`, `milestone`, `role`, transitions | Self-check, witness animation, `N_req` bound |
//! | [`conc`] | Concurrent design | Owned `mutex`/`rwlock`/`condvar`/`channel`/`semaphore`/`atomic`/`var`, RAII `lock`/`read`/`write`/`wait`, `scope`/`select`/`await`, `@hole`, `opaque`, `glue` | Static verifier, lock-order repair, agent prompt emission, lowering |
//! | [`scf_cf`] | Control-flow mid-end | `scf.if`/`while`/`match`/`return` and canonical CFG `cf.*` with explicit acquire/release | Lock-order analysis, CFG lowering to `pn` |
//! | [`cs`] | Critical-section SSA | `CriticalSection`, `InitState`, `MirFacts` (`O1`, `O3`, `lock_across_await`, `toctou_splits`, `soundness_boundary`), exit kinds (`Normal`, `DropExit`, `Init`; MIR cleanup/panic/unwind/error-return paths excluded) | `concir-smt` (design-time and MIR code-time) |
//! | [`spec`] | Unified obligations | `deadlock_free`, `invariant`, `conserves`, `bounds`, `monotonic`, `precedence`, `response`, `before_completion`, `order`, `reachable`, `completes`, `ctl`, `ltl` | `concir-pn`, `concir-smt`, refinement, NL back-translation |
//! | `pn` (`concir-pn`) | Petri-net bus | `PnModule` (`unipn-ir/1`), profiles, arcs, `PnEnvelope` | `unipn`, refinement, DOT/PNML codecs |
//!
//! # Static Diagnostic Families
//!
//! - `U001`-`U006`: compilation unit / module duplicate declarations and type validation.
//! - `R001`-`R007`: requirement (`req`) dialect errors and conflicting specifications.
//! - `C101`-`C501`: ownership-first `conc` checks (unprotected field access, `wait` without
//!   lock, blocking lock held across `.await`, impure `@hole` containing sync/async ops).
//! - `S001`-`S003`: verification (`spec`) rule duplicates and malformed obligations.
//! - `CS001`-`CS002`: critical-section SSA basic-block integrity.
//!
//! # Requirement Preservation Diffing
//!
//! [`diff`] implements semantic comparison ([`diff_requirements`]) classifying every change
//! between baseline and candidate units as `Preserved`, `Strengthened`, `Weakened`, or `Dropped`.
//!
//! # Submodules
//!
//! - [`req`]: Abstract role state machines, bounded state variables, and milestones.
//! - [`conc`]: Ownership-first concurrent design dialect with lexical RAII lock regions and `@hole`.
//! - [`spec`]: Unified verification obligations (protocol temporal rules + domain SMT invariants).
//! - [`cs`]: Critical-section SSA, `InitState`, and static MIR facts.
//! - [`scf_cf`]: Structured control flow (`scf`) and canonical CFG (`cf`) lowering targets.
//! - [`diff`]: Semantic requirement comparison guarding automated and LLM-driven repair.

pub mod conc;
mod conc_verify;
pub mod cs;
pub mod diff;
pub mod req;
pub mod scf_cf;
pub mod spec;

use std::collections::HashSet;

use concir_core::interfaces::DialectVerifier;
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::Diagnostic;
use serde::{Deserialize, Serialize};

pub use diff::{diff_requirements, RequirementChange, RequirementChangeKind, RequirementDiffReport};

/// Import declaration: `use path` or `use path::{a, b}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UseDecl {
    pub path: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
    #[serde(default)]
    pub loc: Location,
}

impl UseDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            path: self.path.clone(),
            items: self.items.clone(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Named type declaration: `[pub] type Name = TypeExpr`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeDecl {
    #[serde(default)]
    pub is_pub: bool,
    pub name: String,
    pub ty: Type,
    #[serde(default)]
    pub loc: Location,
}

impl TypeDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            is_pub: self.is_pub,
            name: self.name.clone(),
            ty: self.ty.clone(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Item allowed inside a `mod Name { ... }` container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModuleItem {
    Use(UseDecl),
    Type(TypeDecl),
    Spec(req::SpecDecl),
    Design(conc::DesignDecl),
    Verify(spec::VerifyBlock),
}

impl ModuleItem {
    pub fn strip_spans(&self) -> Self {
        match self {
            ModuleItem::Use(u) => ModuleItem::Use(u.strip_spans()),
            ModuleItem::Type(t) => ModuleItem::Type(t.strip_spans()),
            ModuleItem::Spec(s) => ModuleItem::Spec(s.strip_spans()),
            ModuleItem::Design(d) => ModuleItem::Design(d.strip_spans()),
            ModuleItem::Verify(v) => ModuleItem::Verify(v.strip_spans()),
        }
    }
}

/// Module container: `mod Name { ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDecl {
    pub name: String,
    #[serde(default)]
    pub items: Vec<ModuleItem>,
    #[serde(default)]
    pub loc: Location,
}

impl ModuleDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            name: self.name.clone(),
            items: self.items.iter().map(ModuleItem::strip_spans).collect(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Top-level compilation unit corresponding to one `.cir` file (or serialized JSON AST).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcUnit {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<UseDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<TypeDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub specs: Vec<req::SpecDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub designs: Vec<conc::DesignDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifies: Vec<spec::VerifyBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<ModuleDecl>,
    #[serde(default)]
    pub loc: Location,
}

impl ConcUnit {
    /// Return a structural copy with positional spans stripped (retaining semantic `@req` tags).
    pub fn strip_spans(&self) -> Self {
        Self {
            uses: self.uses.iter().map(UseDecl::strip_spans).collect(),
            types: self.types.iter().map(TypeDecl::strip_spans).collect(),
            specs: self.specs.iter().map(req::SpecDecl::strip_spans).collect(),
            designs: self
                .designs
                .iter()
                .map(conc::DesignDecl::strip_spans)
                .collect(),
            verifies: self
                .verifies
                .iter()
                .map(spec::VerifyBlock::strip_spans)
                .collect(),
            modules: self.modules.iter().map(ModuleDecl::strip_spans).collect(),
            loc: self.loc.strip_spans(),
        }
    }

    /// Look up a `spec` declaration by short name (top-level or qualified `mod::Spec`).
    pub fn find_spec(&self, path: &[String]) -> Option<&req::SpecDecl> {
        self.find_spec_in_module(path, None)
    }

    /// Look up a `spec` declaration, checking sibling specs inside `current_mod` first for 1-segment paths.
    pub fn find_spec_in_module<'a>(
        &'a self,
        path: &[String],
        current_mod: Option<&'a ModuleDecl>,
    ) -> Option<&'a req::SpecDecl> {
        match path {
            [name] => {
                if let Some(m) = current_mod
                    && let Some(s) = m.items.iter().find_map(|item| match item {
                        ModuleItem::Spec(s) if s.name == *name => Some(s),
                        _ => None,
                    })
                {
                    return Some(s);
                }
                self.specs.iter().find(|s| s.name == *name)
            }
            [mod_name, spec_name] => self
                .modules
                .iter()
                .find(|m| m.name == *mod_name)
                .and_then(|m| {
                    m.items.iter().find_map(|item| match item {
                        ModuleItem::Spec(s) if s.name == *spec_name => Some(s),
                        _ => None,
                    })
                }),
            _ => None,
        }
    }
}

impl DialectVerifier for ConcUnit {
    fn verify_dialect(&self) -> Vec<Diagnostic> {
        let mut diags = Vec::new();

        let mut seen_types = HashSet::new();
        for ty_decl in &self.types {
            if !seen_types.insert(ty_decl.name.as_str()) {
                diags.push(Diagnostic::error(
                    "U001",
                    format!("duplicate type declaration '{}'", ty_decl.name),
                    ty_decl.loc.clone(),
                ));
            }
            if let Err(msg) = ty_decl.ty.validate() {
                diags.push(Diagnostic::error(
                    "U002",
                    format!("invalid type '{}': {msg}", ty_decl.name),
                    ty_decl.loc.clone(),
                ));
            }
        }

        let mut seen_specs = HashSet::new();
        for s in &self.specs {
            if !seen_specs.insert(s.name.as_str()) {
                diags.push(Diagnostic::error(
                    "U003",
                    format!("duplicate spec declaration '{}'", s.name),
                    s.loc.clone(),
                ));
            }
            diags.extend(s.verify_dialect());
        }

        let mut seen_designs = HashSet::new();
        for d in &self.designs {
            if !seen_designs.insert(d.name.as_str()) {
                diags.push(Diagnostic::error(
                    "U004",
                    format!("duplicate design declaration '{}'", d.name),
                    d.loc.clone(),
                ));
            }
            diags.extend(conc_verify::verify_design(d, Some(self), None));
        }

        let mut seen_verifies = HashSet::new();
        for v in &self.verifies {
            if let Some(name) = &v.name
                && !seen_verifies.insert(name.as_str())
            {
                diags.push(Diagnostic::error(
                    "U005",
                    format!("duplicate verify block '{name}'"),
                    v.loc.clone(),
                ));
            }
            diags.extend(v.verify_dialect());
        }

        let mut seen_mods = HashSet::new();
        for m in &self.modules {
            if !seen_mods.insert(m.name.as_str()) {
                diags.push(Diagnostic::error(
                    "U006",
                    format!("duplicate module '{}'", m.name),
                    m.loc.clone(),
                ));
            }
            verify_module(m, self, &mut diags);
        }

        diags
    }
}

fn verify_module(module: &ModuleDecl, unit: &ConcUnit, diags: &mut Vec<Diagnostic>) {
    let mut mod_types = HashSet::new();
    let mut mod_specs = HashSet::new();
    let mut mod_designs = HashSet::new();
    let mut mod_verifies = HashSet::new();
    for item in &module.items {
        match item {
            ModuleItem::Use(_) => {}
            ModuleItem::Type(t) => {
                if !mod_types.insert(t.name.as_str()) {
                    diags.push(Diagnostic::error(
                        "U001",
                        format!("duplicate type '{}' in module '{}'", t.name, module.name),
                        t.loc.clone(),
                    ));
                }
                if let Err(msg) = t.ty.validate() {
                    diags.push(Diagnostic::error(
                        "U002",
                        format!("invalid type '{}': {msg}", t.name),
                        t.loc.clone(),
                    ));
                }
            }
            ModuleItem::Spec(s) => {
                if !mod_specs.insert(s.name.as_str()) {
                    diags.push(Diagnostic::error(
                        "U003",
                        format!("duplicate spec '{}' in module '{}'", s.name, module.name),
                        s.loc.clone(),
                    ));
                }
                diags.extend(s.verify_dialect());
            }
            ModuleItem::Design(d) => {
                if !mod_designs.insert(d.name.as_str()) {
                    diags.push(Diagnostic::error(
                        "U004",
                        format!("duplicate design '{}' in module '{}'", d.name, module.name),
                        d.loc.clone(),
                    ));
                }
                diags.extend(conc_verify::verify_design(d, Some(unit), Some(module)));
            }
            ModuleItem::Verify(v) => {
                if let Some(name) = &v.name
                    && !mod_verifies.insert(name.as_str())
                {
                    diags.push(Diagnostic::error(
                        "U005",
                        format!("duplicate verify block '{name}' in module '{}'", module.name),
                        v.loc.clone(),
                    ));
                }
                diags.extend(v.verify_dialect());
            }
        }
    }
}
