//! Unified Petri-net interchange IR (`unipn-ir/1`), bidirectional bridge to
//! `unipn::UniversalModel`, six external tool codecs (PNML, Tina, LoLA, Romeo,
//! TAPAAL, ORIS), layered structural/timed/backend model-checking operators,
//! bounded state-space exploration, obligation checking, and unified stuttering
//! refinement backed by `unipn`.
//!
//! # Narrow Waist and Profile Lattice
//!
//! [`PnModule`] (`unipn-ir/1`) is the single interchange layer connecting requirements (`N_req`),
//! concurrent designs (`N_design`), Rust MIR (`N_impl`), and external Petri-net tools:
//! - [`Profile::Pt`]: places, transitions, weighted/read/inhibitor/broadcast arcs, labels, spans.
//! - [`Profile::Color`]: colored thread/role tokens and invocation scope multiplicity.
//! - [`Profile::Data`]: bounded variable store, `CoreExpr` guards/updates, and RW footprints.
//! - [`Profile::Time`]: transition firing time windows.
//!
//! Each net carries a [`PnEnvelope`] holding projection rules (`AlphabetFilter`), state
//! gluing invariants (`GluingRule`), an explicit `DegradationReport`, and a `SoundnessBoundary`.
//!
//! # `UniversalModel` Bridge and External Formats
//!
//! [`to_universal_model`] and [`from_universal_model`] translate bidirectionally between
//! [`PnModule`] and `unipn::UniversalModel` while carrying [`UniversalProvenance`] so solver
//! witnesses map back to ConcIR `ActionLabel`s and source `Location`s. [`export_external`] and
//! [`import_external`] delegate to `unipn`'s six zero-dependency codecs (`Pnml`, `Tina`, `Lola`,
//! `Romeo`, `Tapaal`, `Oris`), and [`export_pnml`] / [`import_pnml`] reuse `unipn::PnmlCodec`.
//!
//! # Layered Model-Checking Operators
//!
//! - [`analyze_structural_invariants`]: Farkas P-/T-semiflows, proven place bounds, and
//!   structural conflict pairs via `unipn::analysis::invariants`.
//! - [`analyze_timed_state_classes`]: dense-time DBM state-class graph reachability and deadlock
//!   checking via `unipn::analysis::tpn` (compiled with `unipn`'s `timed` feature).
//! - [`run_pn_backend`] / [`resolve_backend_witness`]: uniform `unipn::PnBackend` dispatch with
//!   `IdMap -> Location` witness provenance resolution.
//!
//! # Explicit Degradation Contract
//!
//! Cross-profile conversion (such as [`strip_to_pt_profile`] or [`export_pnml`]) never drops
//! semantics silently: removed colors, variables, guards, updates, or time windows are appended
//! as `OverApprox` entries, while lossy broadcast-arc replacements are recorded as `Incomplete`.
//! Downstream verdicts pass through `Verdict::sound_pass`, so `OverApprox` may prove `Safety`
//! (not `DeadlockFree`/`Liveness`/`Relational`) and `Incomplete` always yields `Unknown`.
//!
//! # Unified Stuttering Refinement
//!
//! [`check_pn_refinement`] runs the same stuttering simulation engine (backed by `unipn`) for
//! both verification boundaries:
//! - **Stage 2 (`N_req <= N_design`)**: `AlphabetFilter::MilestoneOnly` plus `gluing` rules and
//!   milestone liveness to block vacuous pruning.
//! - **Stage 4 (`N_impl <= N_design`)**: `AlphabetFilter::SyncAndCompletion` forbidding new
//!   deadlocks and lock-holding silent divergence cycles.

pub mod convert;
pub mod explore;
pub mod model;
pub mod operators;
pub mod refine;
pub mod schema;
pub mod universal;
pub mod verify;

pub use convert::{export_dot, export_pnml, import_pnml, strip_to_pt_profile};
pub use explore::{
    explore_pn, ExplorationBounds, ExploredGraph, PnEdge, PnState, WitnessAnimation, WitnessStep,
};
pub use model::{
    AlphabetFilter, ArcDir, GluingRule, PlaceRole, PnArc, PnEnvelope, PnModule, PnPlace,
    PnTransition, PnUpdate, PnVarDecl, Profile, RwFootprint, UNIPN_IR_SCHEMA,
};
pub use operators::{
    analyze_structural_invariants, analyze_timed_higher_order, analyze_timed_state_classes,
    concir_allowed_terminal_places, concir_deadlock_query, concir_higher_order_backend,
    resolve_backend_witness, run_pn_backend, PSemiflowReport, ResolvedBackendReport,
    ResolvedWitnessStep, StructuralInvariantReport, TSemiflowReport, TimedAnalysisReport,
};
pub use refine::{check_pn_refinement, RefinementConfig, RefinementReport, RefinementViolation};
pub use schema::{
    concir_por_visible_for_blocks, concir_preserved_set, concir_visible_for_vars,
    concir_visible_transitions, explore_pn_with_por, lift_core_bool_expr, lift_core_expr,
    lift_core_updates, reduce_concir_net, ConcirBuiltinIndependence, ConcirGuard, ConcirGuardCtx,
    ConcirNet, ConcirNetSchema, ConcirPlaceMeta, ConcirStepEvent, ConcirTimedSchema,
    ConcirTransitionMeta, ConcirTransitionSystem, ConcirUpdate, ConcirUpdateCtx,
    ConcirUpdateError,
};
pub use universal::{
    concir_approx_to_unipn, export_external, from_universal_model, import_external,
    merge_unipn_degradations, to_universal_model, unipn_approx_to_concir, ExternalExport,
    ExternalFormat, ExternalImport, UniversalProvenance,
};
pub use verify::{
    verify_pn_obligations, verify_pn_obligations_with, PnAtomEvaluator, PnVerifyReport,
    RuleVerifyResult,
};
