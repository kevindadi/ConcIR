//! Requirement dialect (`req`): abstract roles, bounded state vars, and milestones.

use std::collections::{BTreeMap, HashSet};

use concir_core::expr::{typecheck_expr, CoreExpr, TypeEnv};
use concir_core::interfaces::{
    DialectVerifier, Mutability, RepairLayer, RepairableRegionInterface,
};
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::Diagnostic;
use serde::{Deserialize, Serialize};

use crate::spec::VerifyBlock;

/// Top-level `spec Name { ... }` requirement model ($N_{\text{req}}$).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecDecl {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<StateVarDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub milestones: Vec<MilestoneDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<RoleDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifies: Vec<VerifyBlock>,
    #[serde(default)]
    pub loc: Location,
}

impl SpecDecl {
    pub fn has_milestone(&self, name: &str) -> bool {
        self.milestones.iter().any(|m| m.name == name)
    }

    pub fn has_state(&self, name: &str) -> bool {
        self.states.iter().any(|s| s.name == name)
    }

    pub fn strip_spans(&self) -> Self {
        Self {
            name: self.name.clone(),
            states: self.states.iter().map(StateVarDecl::strip_spans).collect(),
            milestones: self
                .milestones
                .iter()
                .map(MilestoneDecl::strip_spans)
                .collect(),
            roles: self.roles.iter().map(RoleDecl::strip_spans).collect(),
            verifies: self.verifies.iter().map(VerifyBlock::strip_spans).collect(),
            loc: self.loc.strip_spans(),
        }
    }
}

impl RepairableRegionInterface for SpecDecl {
    fn repair_layer(&self) -> RepairLayer {
        RepairLayer::Req
    }

    fn mutability(&self) -> Mutability {
        // Requirement specs are immutable baselines unless explicitly approved in Loop 3.
        Mutability::Frozen
    }

    fn region_id(&self) -> Option<&str> {
        Some(&self.name)
    }

    fn location(&self) -> &Location {
        &self.loc
    }
}

/// Abstract state variable in a `spec`: `state items: 0..=1 = 0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateVarDecl {
    pub name: String,
    pub ty: Type,
    pub init: CoreExpr,
    #[serde(default)]
    pub loc: Location,
}

impl StateVarDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            name: self.name.clone(),
            ty: self.ty.clone(),
            init: self.init.clone(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Observable business milestone anchored between `req` and `conc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneDecl {
    pub name: String,
    #[serde(default)]
    pub loc: Location,
}

impl MilestoneDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            name: self.name.clone(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// One concurrent domain actor in `spec`: `role Worker[2] { ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleDecl {
    pub name: String,
    #[serde(default = "default_instances")]
    pub instances: usize,
    #[serde(default)]
    pub rules: Vec<RoleRule>,
    #[serde(default)]
    pub loc: Location,
}

fn default_instances() -> usize {
    1
}

impl RoleDecl {
    pub fn strip_spans(&self) -> Self {
        Self {
            name: self.name.clone(),
            instances: self.instances,
            rules: self.rules.iter().map(RoleRule::strip_spans).collect(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// One transition rule inside a role: `idle -> done when guard { ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleRule {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<CoreExpr>,
    #[serde(default)]
    pub body: Vec<RuleStmt>,
    #[serde(default)]
    pub loc: Location,
}

impl RoleRule {
    pub fn strip_spans(&self) -> Self {
        Self {
            from: self.from.clone(),
            to: self.to.clone(),
            guard: self.guard.clone(),
            body: self.body.iter().map(RuleStmt::strip_spans).collect(),
            loc: self.loc.strip_spans(),
        }
    }
}

/// Action inside a [`RoleRule`] body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuleStmt {
    Assign {
        target: String,
        expr: CoreExpr,
        #[serde(default)]
        loc: Location,
    },
    Emit {
        milestone: String,
        #[serde(default)]
        loc: Location,
    },
}

impl RuleStmt {
    pub fn strip_spans(&self) -> Self {
        match self {
            RuleStmt::Assign { target, expr, loc } => RuleStmt::Assign {
                target: target.clone(),
                expr: expr.clone(),
                loc: loc.strip_spans(),
            },
            RuleStmt::Emit { milestone, loc } => RuleStmt::Emit {
                milestone: milestone.clone(),
                loc: loc.strip_spans(),
            },
        }
    }
}

struct ReqTypeEnv<'a> {
    states: BTreeMap<&'a str, &'a Type>,
    milestones: HashSet<&'a str>,
    roles: HashSet<&'a str>,
}

impl TypeEnv for ReqTypeEnv<'_> {
    fn lookup_var(&self, name: &str) -> Option<Type> {
        self.states.get(name).map(|t| (*t).clone())
    }

    fn lookup_enum_variant(&self, name: &str) -> Option<Type> {
        for ty in self.states.values() {
            if let Type::Enum { variants } = ty
                && variants.iter().any(|v| v == name)
            {
                return Some((*ty).clone());
            }
        }
        None
    }

    fn is_known_milestone(&self, name: &str) -> bool {
        self.milestones.contains(name)
    }

    fn is_known_task(&self, name: &str) -> bool {
        self.roles.contains(name)
    }

    fn is_known_lock(&self, _name: &str) -> bool {
        false
    }

    fn is_known_channel(&self, _name: &str) -> bool {
        false
    }
}

impl DialectVerifier for SpecDecl {
    fn verify_dialect(&self) -> Vec<Diagnostic> {
        let mut diags = Vec::new();
        if self.name.trim().is_empty() {
            diags.push(Diagnostic::error(
                "R001",
                "spec name must not be empty",
                self.loc.clone(),
            ));
        }

        let mut init_enum_states = BTreeMap::new();
        let mut states_map = BTreeMap::new();
        for sv in &self.states {
            if states_map.contains_key(sv.name.as_str()) {
                diags.push(Diagnostic::error(
                    "R001",
                    format!("duplicate state '{}' in spec '{}'", sv.name, self.name),
                    sv.loc.clone(),
                ));
                continue;
            }
            if let Err(msg) = sv.ty.validate() {
                diags.push(Diagnostic::error(
                    "R003",
                    format!("invalid type for state '{}': {msg}", sv.name),
                    sv.loc.clone(),
                ));
            }
            if matches!(sv.ty, Type::Enum { .. }) {
                init_enum_states.insert(sv.name.as_str(), &sv.ty);
            }
            states_map.insert(sv.name.as_str(), &sv.ty);
        }

        // Validate every state variable initializer against its declared type.
        let init_env = ReqTypeEnv {
            states: init_enum_states,
            milestones: HashSet::new(),
            roles: HashSet::new(),
        };
        for sv in &self.states {
            let expr_ty = {
                // Use empty var map (init cannot reference runtime state) while keeping enum variants visible.
                struct InitEnv<'a>(&'a ReqTypeEnv<'a>);
                impl TypeEnv for InitEnv<'_> {
                    fn lookup_var(&self, _name: &str) -> Option<Type> {
                        None
                    }
                    fn lookup_enum_variant(&self, name: &str) -> Option<Type> {
                        self.0.lookup_enum_variant(name)
                    }
                    fn is_known_task(&self, _name: &str) -> bool {
                        false
                    }
                    fn is_known_lock(&self, _name: &str) -> bool {
                        false
                    }
                    fn is_known_milestone(&self, _name: &str) -> bool {
                        false
                    }
                    fn is_known_channel(&self, _name: &str) -> bool {
                        false
                    }
                }
                typecheck_expr(&sv.init, &InitEnv(&init_env))
            };
            match expr_ty {
                Ok(ty) => {
                    let compat = ty == sv.ty
                        || (ty.is_numeric() && sv.ty.is_numeric())
                        || matches!(sv.ty, Type::Opaque { .. });
                    if !compat {
                        diags.push(Diagnostic::error(
                            "R003",
                            format!(
                                "state '{}' initializer expects {}, got {ty}",
                                sv.name, sv.ty
                            ),
                            sv.loc.clone(),
                        ));
                    } else if let (
                        Type::BoundedInt { lo, hi },
                        concir_core::expr::CoreExpr::Lit(concir_core::expr::Literal::Int(n)),
                    ) = (&sv.ty, &sv.init)
                        && (*n < i128::from(*lo) || *n > i128::from(*hi))
                    {
                        diags.push(Diagnostic::error(
                            "R003",
                            format!(
                                "state '{}' initializer {n} is outside bounds {lo}..={hi}",
                                sv.name
                            ),
                            sv.loc.clone(),
                        ));
                    }
                }
                Err(msg) => diags.push(Diagnostic::error(
                    "R003",
                    format!("invalid initializer for state '{}': {msg}", sv.name),
                    sv.loc.clone(),
                )),
            }
        }

        let mut milestones = HashSet::new();
        for ms in &self.milestones {
            if !milestones.insert(ms.name.as_str()) {
                diags.push(Diagnostic::error(
                    "R001",
                    format!("duplicate milestone '{}' in spec '{}'", ms.name, self.name),
                    ms.loc.clone(),
                ));
            }
        }

        let mut role_names = HashSet::new();
        for role in &self.roles {
            if !role_names.insert(role.name.as_str()) {
                diags.push(Diagnostic::error(
                    "R001",
                    format!("duplicate role '{}' in spec '{}'", role.name, self.name),
                    role.loc.clone(),
                ));
            }
        }

        let env = ReqTypeEnv {
            states: states_map,
            milestones,
            roles: role_names,
        };

        for role in &self.roles {
            if role.instances == 0 {
                diags.push(Diagnostic::error(
                    "R002",
                    format!("role '{}' must have at least 1 instance", role.name),
                    role.loc.clone(),
                ));
            }
            if role.rules.is_empty() {
                diags.push(Diagnostic::error(
                    "R007",
                    format!("role '{}' must declare at least one transition rule", role.name),
                    role.loc.clone(),
                ));
            }
            for rule in &role.rules {
                if let Some(guard) = &rule.guard {
                    match typecheck_expr(guard, &env) {
                        Ok(Type::Bool) => {}
                        Ok(other) => diags.push(Diagnostic::error(
                            "R004",
                            format!(
                                "guard in role '{}' ({} -> {}) must be Bool, got {other}",
                                role.name, rule.from, rule.to
                            ),
                            rule.loc.clone(),
                        )),
                        Err(msg) => diags.push(Diagnostic::error(
                            "R004",
                            format!(
                                "invalid guard in role '{}' ({} -> {}): {msg}",
                                role.name, rule.from, rule.to
                            ),
                            rule.loc.clone(),
                        )),
                    }
                }
                for stmt in &rule.body {
                    match stmt {
                        RuleStmt::Assign { target, expr, loc } => {
                            let Some(target_ty) = env.states.get(target.as_str()).copied() else {
                                diags.push(Diagnostic::error(
                                    "R006",
                                    format!(
                                        "role '{}' assigns undeclared state '{target}'",
                                        role.name
                                    ),
                                    loc.clone(),
                                ));
                                continue;
                            };
                            match typecheck_expr(expr, &env) {
                                Ok(expr_ty) => {
                                    let compat = expr_ty == *target_ty
                                        || (expr_ty.is_numeric() && target_ty.is_numeric())
                                        || matches!(target_ty, Type::Opaque { .. });
                                    if !compat {
                                        diags.push(Diagnostic::error(
                                            "R006",
                                            format!(
                                                "state '{target}' expects {target_ty}, got {expr_ty}"
                                            ),
                                            loc.clone(),
                                        ));
                                    }
                                }
                                Err(msg) => diags.push(Diagnostic::error(
                                    "R006",
                                    format!("invalid expression assigned to '{target}': {msg}"),
                                    loc.clone(),
                                )),
                            }
                        }
                        RuleStmt::Emit { milestone, loc } => {
                            if !env.milestones.contains(milestone.as_str()) {
                                diags.push(Diagnostic::error(
                                    "R005",
                                    format!(
                                        "role '{}' emits undeclared milestone '{milestone}'",
                                        role.name
                                    ),
                                    loc.clone(),
                                ));
                            }
                        }
                    }
                }
            }
        }

        for vb in &self.verifies {
            diags.extend(vb.verify_dialect());
        }

        diags
    }
}
