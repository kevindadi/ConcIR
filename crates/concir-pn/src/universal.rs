//! Bidirectional bridge between ConcIR's `unipn-ir/1` ([`PnModule`]) and
//! `unipn`'s [`UniversalModel`], plus multi-format external Petri-net codecs
//! (PNML, Tina, LoLA, Romeo, TAPAAL, ORIS) with explicit [`DegradationReport`]
//! and [`UniversalProvenance`] tracking.

use std::collections::{BTreeMap, BTreeSet};

use concir_core::expr::Value;
use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_core::verdict::{ApproximationKind, DegradationReport, Diagnostic};
use serde::{Deserialize, Serialize};
use unipn::{
    ArcDir as UnipnArcDir, CapacityPolicy, ClockPolicy, ColorSort, DataStoreSpec, DataVal,
    ExternalCodec, IdMap, Interval, JsonCodec, LolaCodec, OrisCodec, PlaceId, PlaceRoleTag,
    PnmlCodec, ProfileFlag, RomeoCodec, TapaalCodec, TinaCodec, TimingSpec, TransitionDataSpec,
    TransitionId, UniversalBuilder, UniversalModel, UniversalPlace, UniversalTransition,
    UpperBound,
};

use crate::explore::initial_state;
use crate::model::{ArcDir, PlaceRole, PnModule, Profile};

/// External Petri-net interchange formats supported through `unipn` codecs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalFormat {
    UnipnJson,
    Pnml,
    Tina,
    Lola,
    Romeo,
    Tapaal,
    Oris,
}

impl ExternalFormat {
    /// All supported external formats in canonical order.
    pub const ALL: &'static [ExternalFormat] = &[
        Self::UnipnJson,
        Self::Pnml,
        Self::Tina,
        Self::Lola,
        Self::Romeo,
        Self::Tapaal,
        Self::Oris,
    ];

    /// Parse a lowercase format identifier.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "unipn-json" => Some(Self::UnipnJson),
            "pnml" => Some(Self::Pnml),
            "tina" => Some(Self::Tina),
            "lola" => Some(Self::Lola),
            "romeo" => Some(Self::Romeo),
            "tapaal" => Some(Self::Tapaal),
            "oris" => Some(Self::Oris),
            _ => None,
        }
    }

    /// Canonical lowercase identifier for this format.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnipnJson => "unipn-json",
            Self::Pnml => "pnml",
            Self::Tina => "tina",
            Self::Lola => "lola",
            Self::Romeo => "romeo",
            Self::Tapaal => "tapaal",
            Self::Oris => "oris",
        }
    }
}

/// Map a `unipn` [`unipn::ApproximationKind`] into ConcIR's [`ApproximationKind`].
pub fn unipn_approx_to_concir(kind: unipn::ApproximationKind) -> ApproximationKind {
    match kind {
        unipn::ApproximationKind::Exact => ApproximationKind::Exact,
        unipn::ApproximationKind::Extension => ApproximationKind::Extension,
        unipn::ApproximationKind::OverApprox => ApproximationKind::OverApprox,
        unipn::ApproximationKind::UnderApprox => ApproximationKind::UnderApprox,
        unipn::ApproximationKind::Incomplete => ApproximationKind::Incomplete,
    }
}

/// Map a ConcIR [`ApproximationKind`] into `unipn`'s [`unipn::ApproximationKind`].
pub fn concir_approx_to_unipn(kind: ApproximationKind) -> unipn::ApproximationKind {
    match kind {
        ApproximationKind::Exact => unipn::ApproximationKind::Exact,
        ApproximationKind::Extension => unipn::ApproximationKind::Extension,
        ApproximationKind::OverApprox => unipn::ApproximationKind::OverApprox,
        ApproximationKind::UnderApprox => unipn::ApproximationKind::UnderApprox,
        ApproximationKind::Incomplete => unipn::ApproximationKind::Incomplete,
    }
}

/// Append every entry from a `unipn` degradation report into a ConcIR report.
pub fn merge_unipn_degradations(
    target: &mut DegradationReport,
    src: &unipn::DegradationReport,
    loc: Location,
) {
    for entry in &src.entries {
        target.push(
            entry.pass.clone(),
            unipn_approx_to_concir(entry.kind),
            entry.detail.clone(),
            loc.clone(),
        );
    }
}

/// Side-table preserving ConcIR names, [`ActionLabel`]s, and source [`Location`]s
/// across `unipn` analyses and external solver witnesses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniversalProvenance {
    pub place_locs: Vec<Location>,
    pub place_names: Vec<String>,
    pub transition_locs: Vec<Location>,
    pub transition_names: Vec<String>,
    pub transition_labels: Vec<ActionLabel>,
}

impl UniversalProvenance {
    /// Look up the source location of a `unipn` [`PlaceId`].
    pub fn place_loc(&self, id: PlaceId) -> Location {
        self.place_locs
            .get(id.index())
            .cloned()
            .unwrap_or(Location::Unknown)
    }

    /// Look up the original name of a `unipn` [`PlaceId`].
    pub fn place_name(&self, id: PlaceId) -> Option<&str> {
        self.place_names.get(id.index()).map(String::as_str)
    }

    /// Look up the source location of a `unipn` [`TransitionId`].
    pub fn transition_loc(&self, id: TransitionId) -> Location {
        self.transition_locs
            .get(id.index())
            .cloned()
            .unwrap_or(Location::Unknown)
    }

    /// Look up the original name of a `unipn` [`TransitionId`].
    pub fn transition_name(&self, id: TransitionId) -> Option<&str> {
        self.transition_names.get(id.index()).map(String::as_str)
    }

    /// Look up the ConcIR [`ActionLabel`] of a `unipn` [`TransitionId`].
    pub fn transition_label(&self, id: TransitionId) -> Option<&ActionLabel> {
        self.transition_labels.get(id.index())
    }
}

/// Serialized external model together with its bidirectional [`IdMap`] and
/// accumulated [`DegradationReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalExport {
    pub format: ExternalFormat,
    pub content: String,
    pub id_map: IdMap,
    pub degradations: DegradationReport,
}

/// Imported external model lifted back into `unipn-ir/1` with its [`IdMap`] and
/// explicit [`DegradationReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalImport {
    pub format: ExternalFormat,
    pub module: PnModule,
    pub id_map: IdMap,
    pub degradations: DegradationReport,
}

/// Convert a ConcIR [`PnModule`] (`unipn-ir/1`) into a `unipn` [`UniversalModel`]
/// plus a [`UniversalProvenance`] table for mapping analysis results back to source.
pub fn to_universal_model(net: &PnModule) -> (UniversalModel, UniversalProvenance) {
    let mut builder = UniversalBuilder::new();
    let mut prov = UniversalProvenance::default();
    let mut extra_deg = unipn::DegradationReport::new();

    let mut place_ids: BTreeMap<usize, PlaceId> = BTreeMap::new();
    let has_color = net.profiles.contains(&Profile::Color);

    for p in &net.places {
        let mut kind = UniversalPlace::labeled(&p.name)
            .with_role(map_place_role_to_unipn(p.role))
            .with_capacity(p.capacity, CapacityPolicy::Reject);
        if has_color && let Some(scope) = &p.scope {
            kind = kind.with_color_sort(ColorSort::Named(scope.clone()));
        }
        kind.metadata
            .insert("concir.role".to_string(), place_role_key(p.role).to_string());
        if let Some(scope) = &p.scope {
            kind.metadata
                .insert("concir.scope".to_string(), scope.clone());
        }
        let pid = builder.add_marked_place(&p.name, kind, p.init_tokens);
        place_ids.insert(p.id, pid);
        prov.place_locs.push(p.loc.clone());
        prov.place_names.push(p.name.clone());
    }

    let mut tr_ids: BTreeMap<usize, TransitionId> = BTreeMap::new();
    for t in &net.transitions {
        let mut kind = UniversalTransition::labeled(format_action_label(&t.label));
        if let Ok(label_json) = serde_json::to_string(&t.label) {
            kind.metadata
                .insert("concir.action_label".to_string(), label_json);
        }
        if let Some((lo, hi)) = t.time_window {
            match Interval::new(lo, false, UpperBound::Finite { value: hi, open: false }) {
                Ok(iv) => {
                    kind = kind.with_timing(TimingSpec::interval(iv));
                }
                Err(_) => {
                    extra_deg.record(
                        "to_universal_model",
                        Some(ProfileFlag::Time),
                        unipn::ApproximationKind::Incomplete,
                        format!(
                            "transition '{}' has invalid time_window [{lo}, {hi}]",
                            t.name
                        ),
                    );
                }
            }
        }
        let data = TransitionDataSpec {
            guard: None,
            guard_expr: t.guard.as_ref().map(ToString::to_string),
            update: None,
            reads_vars: t.effects.reads.clone(),
            writes_vars: t.effects.writes.clone(),
        };
        if !data.is_empty() {
            kind = kind.with_data(data);
        }
        if !t.updates.is_empty()
            && let Ok(updates_json) = serde_json::to_string(&t.updates)
        {
            kind.metadata
                .insert("concir.updates".to_string(), updates_json);
        }
        let tid = builder.add_transition(&t.name, kind);
        tr_ids.insert(t.id, tid);
        prov.transition_locs.push(t.loc.clone());
        prov.transition_names.push(t.name.clone());
        prov.transition_labels.push(t.label.clone());
    }

    let mut bcast_in: BTreeMap<usize, Vec<PlaceId>> = BTreeMap::new();
    let mut bcast_out: BTreeMap<usize, Vec<PlaceId>> = BTreeMap::new();

    for arc in &net.arcs {
        let Some(&pid) = place_ids.get(&arc.place) else {
            extra_deg.record(
                "to_universal_model",
                None,
                unipn::ApproximationKind::Incomplete,
                format!("arc references unknown place id {}", arc.place),
            );
            continue;
        };
        let Some(&tid) = tr_ids.get(&arc.transition) else {
            extra_deg.record(
                "to_universal_model",
                None,
                unipn::ApproximationKind::Incomplete,
                format!("arc references unknown transition id {}", arc.transition),
            );
            continue;
        };
        match arc.dir {
            ArcDir::BroadcastIn => bcast_in.entry(arc.transition).or_default().push(pid),
            ArcDir::BroadcastOut => bcast_out.entry(arc.transition).or_default().push(pid),
            ArcDir::In | ArcDir::Out | ArcDir::Read | ArcDir::Inhibit => {
                if arc.weight == 0 {
                    extra_deg.record(
                        "to_universal_model",
                        None,
                        unipn::ApproximationKind::Incomplete,
                        format!(
                            "skipped weight-0 arc on place {} -> transition {}",
                            arc.place, arc.transition
                        ),
                    );
                    continue;
                }
                match arc.dir {
                    ArcDir::In => builder.add_input(pid, tid, arc.weight),
                    ArcDir::Out => builder.add_output(tid, pid, arc.weight),
                    ArcDir::Read => builder.add_read(pid, tid, arc.weight),
                    ArcDir::Inhibit => builder.add_inhibitor(pid, tid, arc.weight),
                    ArcDir::BroadcastIn | ArcDir::BroadcastOut => unreachable!(),
                }
            }
        }
    }

    let mut bcast_keys: BTreeSet<usize> = BTreeSet::new();
    bcast_keys.extend(bcast_in.keys().copied());
    bcast_keys.extend(bcast_out.keys().copied());
    for tr_key in bcast_keys {
        let Some(&tid) = tr_ids.get(&tr_key) else {
            continue;
        };
        let ins = bcast_in.remove(&tr_key).unwrap_or_default();
        let outs = bcast_out.remove(&tr_key).unwrap_or_default();
        if ins.len() != outs.len() {
            extra_deg.record(
                "to_universal_model",
                Some(ProfileFlag::ExtendedArcs),
                unipn::ApproximationKind::Incomplete,
                format!(
                    "unpaired broadcast endpoints on transition id {tr_key} (in={}, out={})",
                    ins.len(),
                    outs.len()
                ),
            );
        }
        for (wait_pid, reacq_pid) in ins.into_iter().zip(outs) {
            builder.add_broadcast(wait_pid, tid, reacq_pid);
        }
    }

    let init = initial_state(net);
    let mut store = DataStoreSpec::new();
    for v in &net.vars {
        let val = init
            .vars
            .get(&v.name)
            .map(value_to_data_val)
            .unwrap_or(DataVal::Unknown);
        store.init_vars.insert(v.name.clone(), val);
        if let Type::BoundedInt { lo, hi } = v.ty
            && lo <= hi
        {
            store.domains.insert(v.name.clone(), (lo, hi));
        }
    }

    let mut model = builder.build_model();
    if !store.is_empty() {
        model = model.with_data_store(store);
    }
    for prof in &net.profiles {
        match prof {
            Profile::Pt => model.profiles.insert(ProfileFlag::Pt),
            Profile::Color => model.profiles.insert(ProfileFlag::Color),
            Profile::Data => model.profiles.insert(ProfileFlag::Data),
            Profile::Time => model.profiles.insert(ProfileFlag::Time),
        }
    }
    for entry in &net.envelope.degradations.entries {
        model.degradations.record(
            entry.pass.clone(),
            None,
            concir_approx_to_unipn(entry.approx),
            entry.detail.clone(),
        );
    }
    model.degradations.extend(extra_deg);

    (model, prov)
}

/// Lift a `unipn` [`UniversalModel`] back into ConcIR's `unipn-ir/1` ([`PnModule`]),
/// recording every unrepresentable feature explicitly inside `envelope.degradations`.
pub fn from_universal_model(model: &UniversalModel, name: impl Into<String>) -> PnModule {
    let mut profiles = BTreeSet::new();
    profiles.insert(Profile::Pt);
    let mut module = PnModule::new(name, profiles);
    merge_unipn_degradations(
        &mut module.envelope.degradations,
        &model.degradations,
        Location::Unknown,
    );

    let mut place_map: BTreeMap<PlaceId, usize> = BTreeMap::new();
    for p in &model.net.places {
        let role = p
            .kind
            .metadata
            .get("concir.role")
            .and_then(|raw| parse_place_role_key(raw))
            .unwrap_or_else(|| map_place_role_from_unipn(p.kind.role));
        let scope = p.kind.metadata.get("concir.scope").cloned();
        let init_tokens = match model.initial.get(p.id) {
            Some(unipn::TokenInit::Symbolic(_)) => {
                module.envelope.degradations.push(
                    "from_universal_model",
                    ApproximationKind::Incomplete,
                    format!(
                        "symbolic initial marking on place '{}' cannot be represented in unipn-ir/1",
                        p.name
                    ),
                    Location::Unknown,
                );
                0
            }
            _ => model.initial.tokens(p.id),
        };
        if p.kind.capacity.is_some() && p.kind.capacity_policy == CapacityPolicy::Clamp {
            module.envelope.degradations.push(
                "from_universal_model",
                ApproximationKind::Incomplete,
                format!(
                    "CapacityPolicy::Clamp on place '{}' is not represented in unipn-ir/1 (would act as Reject)",
                    p.name
                ),
                Location::Unknown,
            );
        }
        let capacity = match p.kind.capacity {
            Some(cap) if init_tokens > cap => {
                module.envelope.degradations.push(
                    "from_universal_model",
                    ApproximationKind::Incomplete,
                    format!(
                        "dropped capacity ({cap}) on place '{}' because initial tokens ({init_tokens}) exceed it",
                        p.name
                    ),
                    Location::Unknown,
                );
                None
            }
            other => other,
        };
        let id = module.add_place(&p.name, role, scope, init_tokens, capacity, Location::Unknown);
        place_map.insert(p.id, id);
    }

    let mut tr_map: BTreeMap<TransitionId, usize> = BTreeMap::new();
    for tr in &model.net.transitions {
        let label = tr
            .kind
            .metadata
            .get("concir.action_label")
            .and_then(|raw| serde_json::from_str::<ActionLabel>(raw).ok())
            .unwrap_or(ActionLabel::Tau);
        let tid = module.add_transition(
            &tr.name,
            label,
            None,
            Vec::new(),
            Default::default(),
            Location::Unknown,
        );
        if let Some(ts) = &tr.kind.timing {
            match ts.interval {
                Interval {
                    lower,
                    lower_open: false,
                    upper:
                        UpperBound::Finite {
                            value: upper,
                            open: false,
                        },
                } if lower <= upper => {
                    module.profiles.insert(Profile::Time);
                    module.transitions[tid].time_window = Some((lower, upper));
                }
                iv if iv != Interval::unbounded(0) => {
                    module.envelope.degradations.push(
                        "from_universal_model",
                        ApproximationKind::OverApprox,
                        format!(
                            "non-closed or unbounded transition interval on '{}' relaxed when lifting to unipn-ir/1",
                            tr.name
                        ),
                        Location::Unknown,
                    );
                }
                _ => {}
            }
            if ts.param_interval.is_some() {
                module.envelope.degradations.push(
                    "from_universal_model",
                    ApproximationKind::Incomplete,
                    format!(
                        "parametric firing interval on '{}' is not represented in unipn-ir/1",
                        tr.name
                    ),
                    Location::Unknown,
                );
            }
            if ts.distribution.is_some() {
                module.envelope.degradations.push(
                    "from_universal_model",
                    ApproximationKind::OverApprox,
                    format!(
                        "stochastic firing distribution on '{}' relaxed when lifting to unipn-ir/1",
                        tr.name
                    ),
                    Location::Unknown,
                );
            }
            if ts.policy != ClockPolicy::EnablingMemory {
                module.envelope.degradations.push(
                    "from_universal_model",
                    ApproximationKind::Incomplete,
                    format!(
                        "non-enabling clock policy {:?} on '{}' not represented in unipn-ir/1",
                        ts.policy, tr.name
                    ),
                    Location::Unknown,
                );
            }
            if ts.core.is_some() {
                module.envelope.degradations.push(
                    "from_universal_model",
                    ApproximationKind::Incomplete,
                    format!(
                        "PTPN core binding on '{}' not represented in unipn-ir/1",
                        tr.name
                    ),
                    Location::Unknown,
                );
            }
            if ts.urgent {
                module.envelope.degradations.push(
                    "from_universal_model",
                    ApproximationKind::OverApprox,
                    format!(
                        "transition urgency flag on '{}' relaxed when lifting to unipn-ir/1",
                        tr.name
                    ),
                    Location::Unknown,
                );
            }
        }
        if tr.kind.priority != 0 {
            module.envelope.degradations.push(
                "from_universal_model",
                ApproximationKind::OverApprox,
                format!(
                    "transition preemption priority ({}) on '{}' relaxed when lifting to unipn-ir/1",
                    tr.kind.priority, tr.name
                ),
                Location::Unknown,
            );
        }
        if tr.kind.data.as_ref().is_some_and(|d| !d.is_empty()) {
            module.envelope.degradations.push(
                "from_universal_model",
                ApproximationKind::OverApprox,
                format!(
                    "UniPN transition data guards/updates on '{}' not parsed into CoreExpr",
                    tr.name
                ),
                Location::Unknown,
            );
        }
        if tr.kind.metadata.contains_key("concir.updates")
            && !tr.kind.data.as_ref().is_some_and(|d| !d.is_empty())
        {
            module.envelope.degradations.push(
                "from_universal_model",
                ApproximationKind::OverApprox,
                format!(
                    "concir.updates metadata on '{}' not lifted into CoreExpr updates",
                    tr.name
                ),
                Location::Unknown,
            );
        }
        tr_map.insert(tr.id, tid);
    }

    for arc in model.net.arcs() {
        let Some(&pid) = place_map.get(&arc.place) else {
            continue;
        };
        let Some(&tid) = tr_map.get(&arc.transition) else {
            continue;
        };
        if arc.kind.timing.as_ref().is_some_and(|at| at.age_interval.is_some()) {
            module.envelope.degradations.push(
                "from_universal_model",
                ApproximationKind::OverApprox,
                "arc age interval relaxed when lifting to unipn-ir/1",
                Location::Unknown,
            );
        }
        if arc.kind.data.as_ref().is_some_and(|d| !d.is_empty()) {
            module.envelope.degradations.push(
                "from_universal_model",
                ApproximationKind::OverApprox,
                "arc color/data inscription relaxed when lifting to unipn-ir/1",
                Location::Unknown,
            );
        }
        match arc.direction {
            UnipnArcDir::Broadcast { to } => {
                if let Some(&to_pid) = place_map.get(&to) {
                    module.add_arc(pid, tid, ArcDir::BroadcastIn, 0);
                    module.add_arc(to_pid, tid, ArcDir::BroadcastOut, 0);
                } else {
                    module.envelope.degradations.push(
                        "from_universal_model",
                        ApproximationKind::Incomplete,
                        format!("broadcast target place {} not found", to.index()),
                        Location::Unknown,
                    );
                }
            }
            UnipnArcDir::Reset => {
                module.envelope.degradations.push(
                    "from_universal_model",
                    ApproximationKind::Incomplete,
                    "reset arc is not representable in unipn-ir/1",
                    Location::Unknown,
                );
            }
            UnipnArcDir::Input | UnipnArcDir::Output | UnipnArcDir::Read | UnipnArcDir::Inhibitor => {
                if arc.weight == 0 {
                    module.envelope.degradations.push(
                        "from_universal_model",
                        ApproximationKind::Incomplete,
                        "weight-0 arc skipped when lifting to unipn-ir/1",
                        Location::Unknown,
                    );
                    continue;
                }
                let dir = match arc.direction {
                    UnipnArcDir::Input => ArcDir::In,
                    UnipnArcDir::Output => ArcDir::Out,
                    UnipnArcDir::Read => ArcDir::Read,
                    UnipnArcDir::Inhibitor => ArcDir::Inhibit,
                    UnipnArcDir::Broadcast { .. } | UnipnArcDir::Reset => unreachable!(),
                };
                module.add_arc(pid, tid, dir, arc.weight);
            }
        }
    }

    if !model.data_store.is_empty() || model.profiles.contains(ProfileFlag::Color) {
        module.envelope.degradations.push(
            "from_universal_model",
            ApproximationKind::OverApprox,
            "UniPN data_store or color sorts were not lifted into unipn-ir/1 vars",
            Location::Unknown,
        );
    }
    if model.profiles.contains(ProfileFlag::Parametric) || !model.param_spec.is_empty() {
        module.envelope.degradations.push(
            "from_universal_model",
            ApproximationKind::Incomplete,
            "parametric UniPN model specifications are not represented in unipn-ir/1",
            Location::Unknown,
        );
    }

    module
}

/// Export a [`PnModule`] into any of the six external Petri-net formats via `unipn`.
pub fn export_external(
    net: &PnModule,
    format: ExternalFormat,
) -> Result<ExternalExport, Vec<Diagnostic>> {
    let (model, _) = to_universal_model(net);
    let codec = codec_for(format);
    let (content, id_map, raw_deg) = codec.export(&model).map_err(|e| {
        vec![Diagnostic::error(
            "PN201",
            format!("failed exporting '{}': {e}", format.as_str()),
            Location::Unknown,
        )]
    })?;
    let mut degradations = DegradationReport::empty();
    if matches!(format, ExternalFormat::UnipnJson) || raw_deg.entries.is_empty() {
        merge_unipn_degradations(&mut degradations, &model.degradations, Location::Unknown);
    }
    merge_unipn_degradations(&mut degradations, &raw_deg, Location::Unknown);
    Ok(ExternalExport {
        format,
        content,
        id_map,
        degradations,
    })
}

/// Import an external Petri-net model using `unipn`'s codecs and lift it into `unipn-ir/1`.
pub fn import_external(
    input: &str,
    format: ExternalFormat,
    net_name: Option<&str>,
) -> Result<ExternalImport, Vec<Diagnostic>> {
    let codec = codec_for(format);
    let (model, id_map, raw_deg) = codec.import(input).map_err(|e| {
        vec![Diagnostic::error(
            "PN202",
            format!("failed importing '{}': {e}", format.as_str()),
            Location::Unknown,
        )]
    })?;
    let fallback_name = format!("imported_{}", format.as_str());
    let mut module = from_universal_model(&model, net_name.unwrap_or(&fallback_name));
    let mut degradations = DegradationReport::empty();
    if matches!(format, ExternalFormat::UnipnJson) || raw_deg.entries.is_empty() {
        merge_unipn_degradations(&mut degradations, &model.degradations, Location::Unknown);
    }
    merge_unipn_degradations(&mut degradations, &raw_deg, Location::Unknown);
    let prior = std::mem::take(&mut module.envelope.degradations);
    degradations.merge(prior);
    module.envelope.degradations = degradations.clone();
    Ok(ExternalImport {
        format,
        module,
        id_map,
        degradations,
    })
}

fn codec_for(format: ExternalFormat) -> Box<dyn ExternalCodec> {
    match format {
        ExternalFormat::UnipnJson => Box::new(JsonCodec),
        ExternalFormat::Pnml => Box::new(PnmlCodec),
        ExternalFormat::Tina => Box::new(TinaCodec),
        ExternalFormat::Lola => Box::new(LolaCodec),
        ExternalFormat::Romeo => Box::new(RomeoCodec),
        ExternalFormat::Tapaal => Box::new(TapaalCodec),
        ExternalFormat::Oris => Box::new(OrisCodec),
    }
}

fn map_place_role_to_unipn(role: PlaceRole) -> PlaceRoleTag {
    match role {
        PlaceRole::Control => PlaceRoleTag::Control(unipn::ControlSub::BasicBlock),
        PlaceRole::ControlEnd => PlaceRoleTag::Control(unipn::ControlSub::FunctionEnd),
        PlaceRole::Mutex | PlaceRole::RwLock | PlaceRole::Semaphore | PlaceRole::Channel => {
            PlaceRoleTag::Resource
        }
        PlaceRole::Wait | PlaceRole::Reacquire => {
            PlaceRoleTag::Control(unipn::ControlSub::BasicBlock)
        }
        PlaceRole::Data => PlaceRoleTag::Resource,
    }
}

fn map_place_role_from_unipn(role: PlaceRoleTag) -> PlaceRole {
    match role {
        PlaceRoleTag::Control(unipn::ControlSub::FunctionEnd) => PlaceRole::ControlEnd,
        PlaceRoleTag::Resource => PlaceRole::Mutex,
        _ => PlaceRole::Control,
    }
}

fn place_role_key(role: PlaceRole) -> &'static str {
    match role {
        PlaceRole::Control => "control",
        PlaceRole::ControlEnd => "control_end",
        PlaceRole::Mutex => "mutex",
        PlaceRole::RwLock => "rw_lock",
        PlaceRole::Semaphore => "semaphore",
        PlaceRole::Channel => "channel",
        PlaceRole::Wait => "wait",
        PlaceRole::Reacquire => "reacquire",
        PlaceRole::Data => "data",
    }
}

fn parse_place_role_key(raw: &str) -> Option<PlaceRole> {
    match raw {
        "control" => Some(PlaceRole::Control),
        "control_end" => Some(PlaceRole::ControlEnd),
        "mutex" => Some(PlaceRole::Mutex),
        "rw_lock" => Some(PlaceRole::RwLock),
        "semaphore" => Some(PlaceRole::Semaphore),
        "channel" => Some(PlaceRole::Channel),
        "wait" => Some(PlaceRole::Wait),
        "reacquire" => Some(PlaceRole::Reacquire),
        "data" => Some(PlaceRole::Data),
        _ => None,
    }
}

fn format_action_label(label: &ActionLabel) -> String {
    match label {
        ActionLabel::Tau => String::new(),
        ActionLabel::Milestone(m) => format!("ms:{m}"),
        ActionLabel::Sync { op, resource } => format!("{op}:{resource}"),
        ActionLabel::FnComplete(f) => format!("complete:{f}"),
    }
}

fn value_to_data_val(value: &Value) -> DataVal {
    match value {
        Value::Bool(b) => DataVal::Bool(*b),
        Value::Int(n) => i64::try_from(*n).map_or(DataVal::Unknown, DataVal::Int),
        Value::Str(s) => DataVal::Str(s.clone()),
        Value::Enum(s) => DataVal::Enum(s.clone()),
        Value::Struct(fields) => DataVal::Struct(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), value_to_data_val(v)))
                .collect(),
        ),
        Value::Array(items) => DataVal::Array(items.iter().map(value_to_data_val).collect()),
        Value::Unit => DataVal::Unit,
        Value::Opaque => DataVal::Unknown,
    }
}
