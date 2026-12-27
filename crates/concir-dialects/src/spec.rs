//! Unified verification specification dialect (`spec`).

use std::collections::HashSet;

use concir_core::expr::CoreExpr;
use concir_core::interfaces::{DialectVerifier, VerifiableObligationInterface};
use concir_core::loc::Location;
use concir_core::verdict::Diagnostic;
use serde::de::{self, Deserializer};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};

/// Reusable action pattern for ordering rules: `op` or `op(target)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionPattern {
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// Fairness assumption attached to a `response` or `ltl` obligation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum FairnessSpec {
    Weak(CoreExpr),
    Strong { enabled: CoreExpr, taken: CoreExpr },
}

/// Unified CTL / LTL temporal formula AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemporalFormula {
    Atom(CoreExpr),
    Not(Box<TemporalFormula>),
    And(Vec<TemporalFormula>),
    Or(Vec<TemporalFormula>),
    Implies {
        lhs: Box<TemporalFormula>,
        rhs: Box<TemporalFormula>,
    },
    AG(Box<TemporalFormula>),
    AF(Box<TemporalFormula>),
    AX(Box<TemporalFormula>),
    EG(Box<TemporalFormula>),
    EF(Box<TemporalFormula>),
    EX(Box<TemporalFormula>),
    AU {
        lhs: Box<TemporalFormula>,
        rhs: Box<TemporalFormula>,
    },
    EU {
        lhs: Box<TemporalFormula>,
        rhs: Box<TemporalFormula>,
    },
    G(Box<TemporalFormula>),
    F(Box<TemporalFormula>),
    X(Box<TemporalFormula>),
    U {
        lhs: Box<TemporalFormula>,
        rhs: Box<TemporalFormula>,
    },
    W {
        lhs: Box<TemporalFormula>,
        rhs: Box<TemporalFormula>,
    },
}

impl Serialize for TemporalFormula {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            TemporalFormula::Atom(expr) => {
                map.serialize_entry("op", "atom")?;
                map.serialize_entry("expr", expr)?;
            }
            TemporalFormula::Not(arg) => {
                map.serialize_entry("op", "not")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::And(args) => {
                map.serialize_entry("op", "and")?;
                map.serialize_entry("args", args)?;
            }
            TemporalFormula::Or(args) => {
                map.serialize_entry("op", "or")?;
                map.serialize_entry("args", args)?;
            }
            TemporalFormula::Implies { lhs, rhs } => {
                map.serialize_entry("op", "implies")?;
                map.serialize_entry("lhs", lhs)?;
                map.serialize_entry("rhs", rhs)?;
            }
            TemporalFormula::AG(arg) => {
                map.serialize_entry("op", "ag")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::AF(arg) => {
                map.serialize_entry("op", "af")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::AX(arg) => {
                map.serialize_entry("op", "ax")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::EG(arg) => {
                map.serialize_entry("op", "eg")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::EF(arg) => {
                map.serialize_entry("op", "ef")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::EX(arg) => {
                map.serialize_entry("op", "ex")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::AU { lhs, rhs } => {
                map.serialize_entry("op", "au")?;
                map.serialize_entry("lhs", lhs)?;
                map.serialize_entry("rhs", rhs)?;
            }
            TemporalFormula::EU { lhs, rhs } => {
                map.serialize_entry("op", "eu")?;
                map.serialize_entry("lhs", lhs)?;
                map.serialize_entry("rhs", rhs)?;
            }
            TemporalFormula::G(arg) => {
                map.serialize_entry("op", "g")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::F(arg) => {
                map.serialize_entry("op", "f")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::X(arg) => {
                map.serialize_entry("op", "x")?;
                map.serialize_entry("arg", arg)?;
            }
            TemporalFormula::U { lhs, rhs } => {
                map.serialize_entry("op", "u")?;
                map.serialize_entry("lhs", lhs)?;
                map.serialize_entry("rhs", rhs)?;
            }
            TemporalFormula::W { lhs, rhs } => {
                map.serialize_entry("op", "w")?;
                map.serialize_entry("lhs", lhs)?;
                map.serialize_entry("rhs", rhs)?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for TemporalFormula {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut obj = serde_json::Map::deserialize(deserializer)?;
        let op = obj
            .remove("op")
            .and_then(|v| v.as_str().map(str::to_string))
            .ok_or_else(|| de::Error::custom("temporal formula missing string field 'op'"))?;
        let take_arg = |m: &mut serde_json::Map<String, serde_json::Value>| {
            let v = m
                .remove("arg")
                .ok_or_else(|| de::Error::custom(format!("temporal '{op}' missing 'arg'")))?;
            serde_json::from_value(v).map(Box::new).map_err(de::Error::custom)
        };
        let take_pair = |m: &mut serde_json::Map<String, serde_json::Value>| {
            let lv = m
                .remove("lhs")
                .ok_or_else(|| de::Error::custom(format!("temporal '{op}' missing 'lhs'")))?;
            let rv = m
                .remove("rhs")
                .ok_or_else(|| de::Error::custom(format!("temporal '{op}' missing 'rhs'")))?;
            let lhs = serde_json::from_value(lv).map(Box::new).map_err(de::Error::custom)?;
            let rhs = serde_json::from_value(rv).map(Box::new).map_err(de::Error::custom)?;
            Ok((lhs, rhs))
        };
        match op.as_str() {
            "atom" => {
                let v = obj
                    .remove("expr")
                    .ok_or_else(|| de::Error::custom("temporal 'atom' missing 'expr'"))?;
                serde_json::from_value(v)
                    .map(TemporalFormula::Atom)
                    .map_err(de::Error::custom)
            }
            "not" => take_arg(&mut obj).map(TemporalFormula::Not),
            "and" => {
                let v = obj
                    .remove("args")
                    .ok_or_else(|| de::Error::custom("temporal 'and' missing 'args'"))?;
                serde_json::from_value(v)
                    .map(TemporalFormula::And)
                    .map_err(de::Error::custom)
            }
            "or" => {
                let v = obj
                    .remove("args")
                    .ok_or_else(|| de::Error::custom("temporal 'or' missing 'args'"))?;
                serde_json::from_value(v)
                    .map(TemporalFormula::Or)
                    .map_err(de::Error::custom)
            }
            "implies" => take_pair(&mut obj).map(|(lhs, rhs)| TemporalFormula::Implies { lhs, rhs }),
            "ag" => take_arg(&mut obj).map(TemporalFormula::AG),
            "af" => take_arg(&mut obj).map(TemporalFormula::AF),
            "ax" => take_arg(&mut obj).map(TemporalFormula::AX),
            "eg" => take_arg(&mut obj).map(TemporalFormula::EG),
            "ef" => take_arg(&mut obj).map(TemporalFormula::EF),
            "ex" => take_arg(&mut obj).map(TemporalFormula::EX),
            "au" => take_pair(&mut obj).map(|(lhs, rhs)| TemporalFormula::AU { lhs, rhs }),
            "eu" => take_pair(&mut obj).map(|(lhs, rhs)| TemporalFormula::EU { lhs, rhs }),
            "g" => take_arg(&mut obj).map(TemporalFormula::G),
            "f" => take_arg(&mut obj).map(TemporalFormula::F),
            "x" => take_arg(&mut obj).map(TemporalFormula::X),
            "u" => take_pair(&mut obj).map(|(lhs, rhs)| TemporalFormula::U { lhs, rhs }),
            "w" => take_pair(&mut obj).map(|(lhs, rhs)| TemporalFormula::W { lhs, rhs }),
            other => Err(de::Error::custom(format!("unknown temporal operator '{other}'"))),
        }
    }
}

/// A `verify [Name] { ... }` block usable in `spec`, `design`, `mod`, or standalone Track A files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyBlock {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub rules: Vec<VerifyRule>,
    #[serde(default)]
    pub loc: Location,
}

impl VerifyBlock {
    pub fn strip_spans(&self) -> Self {
        Self {
            name: self.name.clone(),
            rules: self.rules.iter().map(VerifyRule::strip_spans).collect(),
            loc: self.loc.strip_spans(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Single verification obligation with fused `@req` provenance and anti-vacuity flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: VerifyRuleKind,
    #[serde(default = "default_true")]
    pub non_vacuous: bool,
    #[serde(default)]
    pub loc: Location,
}

impl VerifyRule {
    pub fn stable_key(&self) -> String {
        if let Some(id) = &self.id {
            return format!("{}:{}", self.kind.variant_name(), id);
        }
        self.kind.variant_name().to_string()
    }

    pub fn strip_spans(&self) -> Self {
        Self {
            id: self.id.clone(),
            kind: self.kind.clone(),
            non_vacuous: self.non_vacuous,
            loc: self.loc.strip_spans(),
        }
    }
}

/// All supported verification rule forms across protocol checking, refinement, and domain SMT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum VerifyRuleKind {
    DeadlockFree,
    Invariant {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scope: Vec<String>,
        expr: CoreExpr,
    },
    Conserves {
        scope: Vec<String>,
        expr: CoreExpr,
    },
    Bounds {
        scope: Vec<String>,
        expr: CoreExpr,
    },
    Monotonic {
        scope: Vec<String>,
        expr: CoreExpr,
    },
    Precedence {
        effect: CoreExpr,
        cause: CoreExpr,
    },
    Response {
        cause: CoreExpr,
        effect: CoreExpr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fairness: Option<FairnessSpec>,
    },
    BeforeCompletion {
        witness: CoreExpr,
        completion: CoreExpr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        per_invocation: Option<Vec<String>>,
    },
    Order {
        steps: Vec<ActionPattern>,
    },
    Reachable {
        goals: Vec<CoreExpr>,
    },
    Completes {
        targets: Vec<Vec<String>>,
    },
    Ctl {
        formula: TemporalFormula,
    },
    Ltl {
        formula: TemporalFormula,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fairness: Vec<FairnessSpec>,
    },
}

impl VerifyRuleKind {
    pub fn variant_name(&self) -> &'static str {
        match self {
            VerifyRuleKind::DeadlockFree => "deadlock_free",
            VerifyRuleKind::Invariant { .. } => "invariant",
            VerifyRuleKind::Conserves { .. } => "conserves",
            VerifyRuleKind::Bounds { .. } => "bounds",
            VerifyRuleKind::Monotonic { .. } => "monotonic",
            VerifyRuleKind::Precedence { .. } => "precedence",
            VerifyRuleKind::Response { .. } => "response",
            VerifyRuleKind::BeforeCompletion { .. } => "before_completion",
            VerifyRuleKind::Order { .. } => "order",
            VerifyRuleKind::Reachable { .. } => "reachable",
            VerifyRuleKind::Completes { .. } => "completes",
            VerifyRuleKind::Ctl { .. } => "ctl",
            VerifyRuleKind::Ltl { .. } => "ltl",
        }
    }

    pub fn scope(&self) -> &[String] {
        match self {
            VerifyRuleKind::Invariant { scope, .. }
            | VerifyRuleKind::Conserves { scope, .. }
            | VerifyRuleKind::Bounds { scope, .. }
            | VerifyRuleKind::Monotonic { scope, .. } => scope,
            _ => &[],
        }
    }
}

impl VerifiableObligationInterface for VerifyRule {
    fn obligation_id(&self) -> &str {
        self.id.as_deref().unwrap_or(self.kind.variant_name())
    }

    fn explain_nl(&self) -> String {
        let id = self.obligation_id();
        match &self.kind {
            VerifyRuleKind::DeadlockFree => "No execution may reach a deadlock state.".to_string(),
            VerifyRuleKind::Invariant { scope, expr } => {
                if scope.is_empty() {
                    format!("Invariant '{id}': '{expr}' holds in every reachable state.")
                } else {
                    format!(
                        "Invariant '{id}' on ({}): '{expr}' holds in every reachable state.",
                        scope.join(", ")
                    )
                }
            }
            VerifyRuleKind::Conserves { scope, expr } => format!(
                "Conservation '{id}' on ({}): '{expr}' is preserved across every critical section.",
                scope.join(", ")
            ),
            VerifyRuleKind::Bounds { scope, expr } => format!(
                "Bounds '{id}' on ({}): '{expr}' holds initially and after every critical section.",
                scope.join(", ")
            ),
            VerifyRuleKind::Monotonic { scope, expr } => format!(
                "Monotonicity '{id}' on ({}): '{expr}' holds across every transition.",
                scope.join(", ")
            ),
            VerifyRuleKind::Precedence { effect, cause } => format!(
                "Precedence '{id}': '{effect}' may only occur after '{cause}' has occurred."
            ),
            VerifyRuleKind::Response { cause, effect, .. } => {
                format!("Response '{id}': whenever '{cause}' holds, '{effect}' eventually holds.")
            }
            VerifyRuleKind::BeforeCompletion {
                witness,
                completion,
                per_invocation,
            } => match per_invocation {
                Some(path) => format!(
                    "BeforeCompletion '{id}' per invocation of {}: '{witness}' must occur before '{completion}'.",
                    path.join("::")
                ),
                None => format!(
                    "BeforeCompletion '{id}': '{witness}' must occur before '{completion}'."
                ),
            },
            VerifyRuleKind::Order { steps } => {
                let parts: Vec<String> = steps
                    .iter()
                    .map(|p| match &p.target {
                        Some(t) => format!("{}({t})", p.op),
                        None => p.op.clone(),
                    })
                    .collect();
                format!("Order '{id}': actions follow sequence {}.", parts.join(" -> "))
            }
            VerifyRuleKind::Reachable { goals } => {
                let parts: Vec<String> = goals.iter().map(ToString::to_string).collect();
                format!("Reachable: each of [{}] is reachable.", parts.join(", "))
            }
            VerifyRuleKind::Completes { targets } => {
                let parts: Vec<String> = targets.iter().map(|p| p.join("::")).collect();
                format!("Completes: [{}] can all complete.", parts.join(", "))
            }
            VerifyRuleKind::Ctl { .. } => format!("CTL property '{id}' must hold."),
            VerifyRuleKind::Ltl { .. } => format!("LTL property '{id}' must hold."),
        }
    }

    fn req_tags(&self) -> Vec<&str> {
        self.loc.req_ids()
    }
}

impl DialectVerifier for VerifyBlock {
    fn verify_dialect(&self) -> Vec<Diagnostic> {
        let mut diags = Vec::new();
        let mut seen = HashSet::new();
        for rule in &self.rules {
            if let Some(id) = &rule.id {
                let key = (rule.kind.variant_name(), id.as_str());
                if !seen.insert(key) {
                    diags.push(Diagnostic::error(
                        "S001",
                        format!("duplicate verify rule '{id}' of kind '{}'", key.0),
                        rule.loc.clone(),
                    ));
                }
            }
            match &rule.kind {
                VerifyRuleKind::Order { steps } if steps.is_empty() => {
                    diags.push(Diagnostic::error(
                        "S002",
                        "order rule must contain at least one action step",
                        rule.loc.clone(),
                    ));
                }
                VerifyRuleKind::Reachable { goals } if goals.is_empty() => {
                    diags.push(Diagnostic::error(
                        "S003",
                        "reachable rule must specify at least one goal expression",
                        rule.loc.clone(),
                    ));
                }
                VerifyRuleKind::Completes { targets } if targets.is_empty() => {
                    diags.push(Diagnostic::error(
                        "S004",
                        "completes rule must specify at least one task or function",
                        rule.loc.clone(),
                    ));
                }
                VerifyRuleKind::Conserves { scope, .. }
                | VerifyRuleKind::Bounds { scope, .. }
                | VerifyRuleKind::Monotonic { scope, .. }
                    if scope.is_empty() =>
                {
                    diags.push(Diagnostic::error(
                        "S005",
                        format!(
                            "'{}' rule requires a non-empty 'on <scope>' target",
                            rule.kind.variant_name()
                        ),
                        rule.loc.clone(),
                    ));
                }
                _ => {}
            }
        }
        diags
    }
}
