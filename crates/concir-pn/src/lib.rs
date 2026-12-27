//! Unified Petri-net interchange IR (`unipn-ir/1`), cross-profile conversion,
//! PNML/DOT interoperability, bounded state-space exploration, obligation checking,
//! and unified stuttering refinement backed by `unipn`.

pub mod convert;
pub mod explore;
pub mod model;
pub mod refine;
pub mod verify;

pub use convert::{export_dot, export_pnml, import_pnml, strip_to_pt_profile};
pub use explore::{
    explore_pn, ExplorationBounds, ExploredGraph, PnEdge, PnState, WitnessAnimation, WitnessStep,
};
pub use model::{
    AlphabetFilter, ArcDir, GluingRule, PlaceRole, PnArc, PnEnvelope, PnModule, PnPlace,
    PnTransition, PnUpdate, PnVarDecl, Profile, RwFootprint, UNIPN_IR_SCHEMA,
};
pub use refine::{check_pn_refinement, RefinementConfig, RefinementReport, RefinementViolation};
pub use verify::{verify_pn_obligations, PnVerifyReport, RuleVerifyResult};
