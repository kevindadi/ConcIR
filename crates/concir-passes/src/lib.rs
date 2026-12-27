//! MLIR-style progressive lowering passes for ConcIR v2:
//! - [`lower_req`]: `req` (`SpecDecl`) -> `pn` (`unipn-ir/1`)
//! - [`lower_conc`]: `conc` (`DesignDecl`) -> `pn` (`unipn-ir/1`) with `Broadcast` condvar arcs
//! - [`extract_cs`]: `conc` (`DesignDecl`) -> `cs` (`CsModule`) for design-time SMT proving

pub mod extract_cs;
pub mod lower_conc;
pub mod lower_req;

pub use extract_cs::extract_design_cs;
pub use lower_conc::lower_design_to_pn;
pub use lower_req::lower_req_to_pn;
