//! ConcIR v2 MLIR-style dialect definitions, verifiers, and semantic requirement diffing.
//!
//! Dialects included:
//! - [`req`]: Abstract role state machines, bounded state vars, and milestones.
//! - [`conc`]: Ownership-first concurrent design dialect with lexical RAII lock regions and `@hole`.
//! - [`spec`]: Unified verification obligations (protocol temporal rules + domain SMT invariants).
//! - [`cs`]: Critical-section SSA, `InitState`, and static MIR facts.
//! - [`scf_cf`]: Structured control flow (`scf`) and canonical CFG (`cf`) lowering targets.
//! - [`diff`]: Semantic requirement comparison (`diff_requirements`) guarding LLM & auto repair.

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
        match path {
            [name] => self.specs.iter().find(|s| s.name == *name),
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
            diags.extend(conc_verify::verify_design(d, Some(self)));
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
                diags.extend(conc_verify::verify_design(d, Some(unit)));
            }
            ModuleItem::Verify(v) => {
                diags.extend(v.verify_dialect());
            }
        }
    }
}
