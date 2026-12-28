//! Core `unipn-ir/1` profile-based Petri-net interchange model.

use std::collections::{BTreeSet, HashSet};

use concir_core::expr::CoreExpr;
use concir_core::interfaces::{ActionLabel, DialectVerifier};
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::{DegradationReport, Diagnostic, SoundnessBoundary};
use serde::{Deserialize, Serialize};

pub const UNIPN_IR_SCHEMA: &str = "unipn-ir/1";

/// Capability profile enabled on a [`PnModule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Pt,
    Color,
    Data,
    Time,
}

/// Semantic role of a place inside a [`PnModule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceRole {
    Control,
    ControlEnd,
    Mutex,
    RwLock,
    Semaphore,
    Channel,
    Wait,
    Reacquire,
    Data,
}

/// Arc direction (preserving UniPN's first-class `Broadcast` arcs for `notify_all`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArcDir {
    In,
    Out,
    Read,
    Inhibit,
    BroadcastIn,
    BroadcastOut,
}

/// One place in a [`PnModule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnPlace {
    pub id: usize,
    pub name: String,
    pub role: PlaceRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub init_tokens: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<usize>,
    #[serde(default)]
    pub loc: Location,
}

/// One modeled data variable stored in the net (`Profile::Data`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnVarDecl {
    pub name: String,
    pub ty: Type,
    pub init: CoreExpr,
    #[serde(default)]
    pub loc: Location,
}

/// One simultaneous state update applied when a transition fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnUpdate {
    pub target: String,
    pub expr: CoreExpr,
}

/// Read/write variable footprint attached to every transition (for POR & race analysis).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RwFootprint {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
}

/// One transition in a [`PnModule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnTransition {
    pub id: usize,
    pub name: String,
    pub label: ActionLabel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<CoreExpr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<PnUpdate>,
    #[serde(default)]
    pub effects: RwFootprint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_window: Option<(u64, u64)>,
    #[serde(default)]
    pub loc: Location,
}

/// One directed arc connecting a [`PnPlace`] and a [`PnTransition`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnArc {
    pub place: usize,
    pub transition: usize,
    pub dir: ArcDir,
    #[serde(default = "default_weight")]
    pub weight: usize,
}

fn default_weight() -> usize {
    1
}

/// Projection filter selecting which transition labels remain observable during refinement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlphabetFilter {
    #[default]
    MilestoneOnly,
    SyncAndCompletion,
    AllObservable,
}

/// Gluing invariant relating an abstract spec expression to a concrete design expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GluingRule {
    pub abstract_expr: CoreExpr,
    pub concrete_expr: CoreExpr,
    #[serde(default)]
    pub loc: Location,
}

/// Verification metadata envelope carried alongside the net graph itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnEnvelope {
    #[serde(default)]
    pub projection: AlphabetFilter,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gluing: Vec<GluingRule>,
    #[serde(default)]
    pub degradations: DegradationReport,
    #[serde(default)]
    pub soundness_boundary: SoundnessBoundary,
}

/// Top-level `unipn-ir/1` interchange Petri-net module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PnModule {
    pub schema: String,
    pub name: String,
    #[serde(default)]
    pub profiles: BTreeSet<Profile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vars: Vec<PnVarDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declared_milestones: Vec<String>,
    #[serde(default)]
    pub places: Vec<PnPlace>,
    #[serde(default)]
    pub transitions: Vec<PnTransition>,
    #[serde(default)]
    pub arcs: Vec<PnArc>,
    #[serde(default)]
    pub envelope: PnEnvelope,
}

impl PnModule {
    pub fn new(name: impl Into<String>, profiles: impl IntoIterator<Item = Profile>) -> Self {
        Self {
            schema: UNIPN_IR_SCHEMA.to_string(),
            name: name.into(),
            profiles: profiles.into_iter().collect(),
            vars: Vec::new(),
            declared_milestones: Vec::new(),
            places: Vec::new(),
            transitions: Vec::new(),
            arcs: Vec::new(),
            envelope: PnEnvelope::default(),
        }
    }

    pub fn add_place(
        &mut self,
        name: impl Into<String>,
        role: PlaceRole,
        scope: Option<String>,
        init_tokens: usize,
        capacity: Option<usize>,
        loc: Location,
    ) -> usize {
        let id = self.places.len();
        self.places.push(PnPlace {
            id,
            name: name.into(),
            role,
            scope,
            init_tokens,
            capacity,
            loc,
        });
        id
    }

    pub fn add_transition(
        &mut self,
        name: impl Into<String>,
        label: ActionLabel,
        guard: Option<CoreExpr>,
        updates: Vec<PnUpdate>,
        effects: RwFootprint,
        loc: Location,
    ) -> usize {
        let id = self.transitions.len();
        self.transitions.push(PnTransition {
            id,
            name: name.into(),
            label,
            guard,
            updates,
            effects,
            time_window: None,
            loc,
        });
        id
    }

    pub fn add_arc(&mut self, place: usize, transition: usize, dir: ArcDir, weight: usize) {
        self.arcs.push(PnArc {
            place,
            transition,
            dir,
            weight,
        });
    }

    pub fn add_var(&mut self, name: impl Into<String>, ty: Type, init: CoreExpr, loc: Location) {
        self.vars.push(PnVarDecl {
            name: name.into(),
            ty,
            init,
            loc,
        });
    }
}

impl DialectVerifier for PnModule {
    fn verify_dialect(&self) -> Vec<Diagnostic> {
        let mut diags = Vec::new();
        if self.schema != UNIPN_IR_SCHEMA {
            diags.push(Diagnostic::error(
                "PN001",
                format!(
                    "unexpected PnModule schema '{}', expected '{UNIPN_IR_SCHEMA}'",
                    self.schema
                ),
                Location::Unknown,
            ));
        }

        let mut place_ids = HashSet::new();
        for (idx, p) in self.places.iter().enumerate() {
            if p.id != idx {
                diags.push(Diagnostic::error(
                    "PN002",
                    format!(
                        "non-canonical place id {} at index {idx} ('{}'); place ids must be dense 0..N",
                        p.id, p.name
                    ),
                    p.loc.clone(),
                ));
            }
            if !place_ids.insert(p.id) {
                diags.push(Diagnostic::error(
                    "PN002",
                    format!("duplicate place id {} ('{}')", p.id, p.name),
                    p.loc.clone(),
                ));
            }
            if let Some(cap) = p.capacity
                && p.init_tokens > cap
            {
                diags.push(Diagnostic::error(
                    "PN003",
                    format!(
                        "place '{}' initial tokens ({}) exceed capacity ({cap})",
                        p.name, p.init_tokens
                    ),
                    p.loc.clone(),
                ));
            }
        }

        let mut tr_ids = HashSet::new();
        for (idx, t) in self.transitions.iter().enumerate() {
            if t.id != idx {
                diags.push(Diagnostic::error(
                    "PN002",
                    format!(
                        "non-canonical transition id {} at index {idx} ('{}'); transition ids must be dense 0..N",
                        t.id, t.name
                    ),
                    t.loc.clone(),
                ));
            }
            if !tr_ids.insert(t.id) {
                diags.push(Diagnostic::error(
                    "PN002",
                    format!("duplicate transition id {} ('{}')", t.id, t.name),
                    t.loc.clone(),
                ));
            }
            if (t.guard.is_some() || !t.updates.is_empty())
                && !self.profiles.contains(&Profile::Data)
            {
                diags.push(Diagnostic::error(
                    "PN004",
                    format!(
                        "transition '{}' carries guard/updates without Profile::Data enabled",
                        t.name
                    ),
                    t.loc.clone(),
                ));
            }
            if t.time_window.is_some() && !self.profiles.contains(&Profile::Time) {
                diags.push(Diagnostic::error(
                    "PN004",
                    format!(
                        "transition '{}' carries time_window without Profile::Time enabled",
                        t.name
                    ),
                    t.loc.clone(),
                ));
            }
        }

        for arc in &self.arcs {
            if !place_ids.contains(&arc.place) {
                diags.push(Diagnostic::error(
                    "PN005",
                    format!("arc references unknown place id {}", arc.place),
                    Location::Unknown,
                ));
            }
            if !tr_ids.contains(&arc.transition) {
                diags.push(Diagnostic::error(
                    "PN005",
                    format!("arc references unknown transition id {}", arc.transition),
                    Location::Unknown,
                ));
            }
            if arc.weight == 0
                && !matches!(arc.dir, ArcDir::BroadcastIn | ArcDir::BroadcastOut)
            {
                diags.push(Diagnostic::error(
                    "PN006",
                    format!("arc on place {} -> transition {} has weight 0", arc.place, arc.transition),
                    Location::Unknown,
                ));
            }
        }

        diags
    }
}
