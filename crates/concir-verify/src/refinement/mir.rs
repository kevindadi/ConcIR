//! Code-to-Model Branch-Pruning Stuttering Refinement Checker
//! (`concir-backend verify-refinement`, schema `concir-refinement-report/1`).
//!
//! Verifies $N_{\text{impl}} \preceq_{\text{ref}} N_{\text{spec}}$:
//! 1. `O1_purity` (`hole_purity`): zero `purity_violations` in `impl_sync_net.json`.
//! 2. `O2_weak_simulation` (`weak_simulation`): greatest fixed-point weak simulation
//!    over synchronization resource primitives $\Sigma_{\text{sync}}$ with shortest
//!    distinguishing witness trace on failure.
//! 3. `O2_deadlock_and_divergence` (`deadlock_free`, `lock_divergence_free`):
//!    no reachable deadlock state in $N_{\text{impl}}$ and no reachable $\tau$-cycle
//!    while holding locks (unless already present in spec).
//! 4. `O2_preserved_goals` (`preserved_goals`): every `function_completed` in
//!    `contract.preserved` appears in `impl_sync_net.completed_functions`, and
//!    non-triviality (if every spec run performs a sync op, impl must too).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use unipn::analysis::refinement::check_stuttering_refinement;

use concir_ir::ast::Program;
use concir_codegen::CodegenMap;
use crate::contract::{BeforeCompletionScope, ContractSpec, PredicateSpec, PreservedSpec, PropertySpec};
use crate::contract::spec::{ActionSequenceMode, ActionStepSpec};
use crate::model_check::explore;
use concir_ir::fqn;
use concir_engine::hln::{HlnState as NetState, RwState};
use concir_sem::ids::ResourceId;
use concir_sem::outcome::{AnalysisBounds, Phase};
use concir_sem::program::{self, ResKind, SemOp, SemProgram};
use concir_sem::system::TransitionSystem;

pub const IMPL_NET_SCHEMA: &str = "concir-impl-net/1";
pub const REFINEMENT_REPORT_SCHEMA: &str = "concir-refinement-report/1";

// ──────────────────── Input Schema (`concir-impl-net/1`) ────────────────────

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ImplPlace {
    pub id: usize,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub resource_kind: Option<String>,
    #[serde(default)]
    pub initial_tokens: usize,
    #[serde(default)]
    pub span: Option<String>,
}

fn default_arc_weight() -> usize {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ImplArc {
    Place(usize),
    Weighted {
        place: usize,
        #[serde(default = "default_arc_weight")]
        weight: usize,
    },
}

impl ImplArc {
    pub fn place(self) -> usize {
        match self {
            ImplArc::Place(p) => p,
            ImplArc::Weighted { place, .. } => place,
        }
    }

    pub fn weight(self) -> usize {
        match self {
            ImplArc::Place(_) => 1,
            ImplArc::Weighted { weight, .. } => weight,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ImplTransition {
    pub id: usize,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub observable: bool,
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub fn_def_path: Option<String>,
    #[serde(default)]
    pub bb: Option<usize>,
    #[serde(default)]
    pub span: Option<String>,
    #[serde(default)]
    pub hole_id: Option<String>,
    #[serde(default)]
    pub completes_functions: Vec<String>,
    #[serde(default)]
    pub joins_functions: Vec<String>,
    #[serde(default)]
    pub inputs: Vec<ImplArc>,
    #[serde(default)]
    pub outputs: Vec<ImplArc>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ImplLockHolder {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default)]
    pub function: String,
    #[serde(default)]
    pub held_locks: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ImplState {
    pub id: usize,
    #[serde(default)]
    pub initial: bool,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub deadlock: bool,
    #[serde(default)]
    pub held_locks: Option<Vec<String>>,
    #[serde(default)]
    pub lock_holders: Option<Vec<ImplLockHolder>>,
    #[serde(default)]
    pub at_end_functions: Vec<String>,
    #[serde(default)]
    pub completed_functions: Vec<String>,
    #[serde(default)]
    pub completed_function_counts: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ImplEdge {
    pub from: usize,
    pub to: usize,
    pub transition: usize,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ImplPurityViolation {
    #[serde(default)]
    pub hole_id: Option<String>,
    #[serde(default)]
    pub fn_def_path: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default)]
    pub span: Option<String>,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ImplNet {
    #[serde(default)]
    pub schema: String,
    #[serde(rename = "crate", default)]
    pub crate_name: String,
    #[serde(default)]
    pub entry_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_module: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub places: Vec<ImplPlace>,
    #[serde(default)]
    pub transitions: Vec<ImplTransition>,
    #[serde(default)]
    pub states: Vec<ImplState>,
    #[serde(default)]
    pub edges: Vec<ImplEdge>,
    #[serde(default)]
    pub purity_violations: Vec<ImplPurityViolation>,
    #[serde(default)]
    pub completed_functions: Vec<String>,
    #[serde(default)]
    pub extraction_warnings: Vec<String>,
    #[serde(default)]
    pub lock_attribution_complete: Option<bool>,
    #[serde(default)]
    pub single_instance_functions: Vec<String>,
    #[serde(default)]
    pub completion_semantics: Option<String>,
    #[serde(default)]
    pub tracked_functions: Vec<String>,
    #[serde(default)]
    pub completion_observable: Option<bool>,
}

// ──────────────────── Output Schema (`concir-refinement-report/1`) ────────────────────

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefinementChecks {
    pub hole_purity: bool,
    pub weak_simulation: bool,
    pub deadlock_free: bool,
    pub lock_divergence_free: bool,
    pub preserved_goals: bool,
    #[serde(default = "default_true")]
    pub data_guards: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WitnessStep {
    pub step: usize,
    pub op: String,
    pub resource: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefinementViolation {
    pub obligation: String,
    pub kind: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hole_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    #[serde(default)]
    pub req_clauses: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rust_span: Option<String>,
    #[serde(default)]
    pub witness_trace: Vec<WitnessStep>,
    #[serde(default)]
    pub expected_spec_ops: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefinementObligationResult {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub scope: String,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_states: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub witness_edges: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counterexample_states: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backward_reachable_product_states: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_product_states: Option<usize>,
}

impl RefinementObligationResult {
    #[allow(clippy::too_many_arguments)]
    fn simple(
        id: impl Into<String>,
        kind: impl Into<String>,
        status: impl Into<String>,
        scope: impl Into<String>,
        complete: bool,
        req: Vec<String>,
        evidence_ref: Option<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            status: status.into(),
            scope: scope.into(),
            complete,
            req,
            evidence_ref,
            detail: detail.into(),
            witness_states: Vec::new(),
            witness_edges: Vec::new(),
            counterexample_states: Vec::new(),
            backward_reachable_product_states: None,
            total_product_states: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefinementReport {
    pub schema: String,
    pub outcome: String,
    pub relation: String,
    pub checks: RefinementChecks,
    #[serde(default)]
    pub check_statuses: BTreeMap<String, String>,
    #[serde(default)]
    pub obligation_results: Vec<RefinementObligationResult>,
    #[serde(default)]
    pub verification_scope: BTreeMap<String, String>,
    #[serde(default)]
    pub extraction_warnings: Vec<String>,
    #[serde(default = "default_true")]
    pub impl_net_valid: bool,
    pub spec_states: usize,
    pub impl_states: usize,
    pub violations: Vec<RefinementViolation>,
}

// ──────────────────── Core Algorithm ────────────────────

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct SyncAction {
    op: String,
    resource: String,
}

impl SyncAction {
    fn display(&self) -> String {
        if self.resource.is_empty() {
            self.op.clone()
        } else {
            format!("{}({})", self.op, self.resource)
        }
    }
}

/// Thread lifecycle primitives that are projected to `tau` in the sync LTS
/// (thread completion is enforced by `preserved_goals`).
pub fn is_thread_lifecycle_op(op: &str) -> bool {
    matches!(op, "spawn" | "join" | "scope")
}

/// Synchronization resource primitives forming $\Sigma_{\text{sync}}$.
pub fn is_sync_resource_op(op: &str) -> bool {
    matches!(
        op,
        "mutex_lock"
            | "mutex_unlock"
            | "rwlock_read"
            | "rwlock_write"
            | "rwlock_unlock"
            | "rwlock_read_lock"
            | "rwlock_read_unlock"
            | "rwlock_write_lock"
            | "rwlock_write_unlock"
            | "condvar_wait"
            | "condvar_notify"
            | "condvar_notify_all"
            | "sem_acquire"
            | "sem_release"
            | "channel_send"
            | "channel_recv"
            | "atomic_load"
            | "atomic_store"
            | "atomic_cas"
    )
}

fn normalize_op_for_matching(
    op: &str,
    collapse_notify_all: bool,
    collapse_rwlock_unlock: bool,
) -> String {
    match op {
        "rwlock_read" | "rwlock_read_lock" => "rwlock_read_lock".to_string(),
        "rwlock_write" | "rwlock_write_lock" => "rwlock_write_lock".to_string(),
        "rwlock_read_unlock" | "rwlock_write_unlock" | "rwlock_unlock"
            if collapse_rwlock_unlock =>
        {
            "rwlock_unlock".to_string()
        }
        "condvar_notify_all" if collapse_notify_all => "condvar_notify".to_string(),
        other => other.to_string(),
    }
}

struct ModuleScope {
    mod_name: String,
    mod_id: concir_sem::ids::ModuleId,
    sanitized_mod: String,
    in_scope_resources: HashSet<String>,
    in_scope_fn_short: HashSet<String>,
}

impl ModuleScope {
    fn from_program(program: &Program, sem: &SemProgram, mod_name: &str) -> Result<Self, String> {
        let Some(ast_mod) = program.lookup_module(mod_name) else {
            return Err(format!("module '{mod_name}' not found in program"));
        };
        let Some(mod_id) = sem.module_id(mod_name) else {
            return Err(format!("module '{mod_name}' not found in lowered program"));
        };
        let mut in_scope_resources = HashSet::new();
        for r in &ast_mod.resources {
            in_scope_resources.insert(fqn::fqn(&ast_mod.name, &r.name));
        }
        let in_scope_fn_short: HashSet<String> = ast_mod
            .functions
            .iter()
            .map(|f| f.name.clone())
            .collect();
        Ok(ModuleScope {
            mod_name: mod_name.to_string(),
            mod_id,
            sanitized_mod: sanitize_ident(mod_name),
            in_scope_resources,
            in_scope_fn_short,
        })
    }

    fn fn_path_in_module(&self, fn_def_path: Option<&str>) -> bool {
        let Some(path) = fn_def_path else {
            return false;
        };
        let seg_mod = format!("::{}::", self.sanitized_mod);
        let seg_raw = format!("::{}::", self.mod_name);
        let prefix_mod = format!("{}::", self.sanitized_mod);
        let prefix_raw = format!("{}::", self.mod_name);
        path.contains(&seg_mod)
            || path.contains(&seg_raw)
            || path.starts_with(&prefix_mod)
            || path.starts_with(&prefix_raw)
    }

    fn impl_edge_in_scope(&self, resource_fqn: &str, fn_def_path: Option<&str>) -> bool {
        if self.in_scope_resources.contains(resource_fqn) {
            return true;
        }
        // Keep unauthorized/unknown sync operations inside this module visible!
        self.fn_path_in_module(fn_def_path)
    }

    fn spec_edge_in_scope(
        &self,
        resource_fqn: &str,
        origin_mod: concir_sem::ids::ModuleId,
    ) -> bool {
        self.in_scope_resources.contains(resource_fqn) || origin_mod == self.mod_id
    }

    fn fn_in_scope(&self, func_name: &str) -> bool {
        match fqn::split_fqn(func_name) {
            Some((m, e)) => m == self.mod_name && self.in_scope_fn_short.contains(e),
            None => self.in_scope_fn_short.contains(func_name),
        }
    }

    fn purity_violation_in_scope(
        &self,
        pv: &ImplPurityViolation,
        codegen_map: Option<&CodegenMap>,
    ) -> bool {
        if let (Some(hid), Some(cm)) = (pv.hole_id.as_deref(), codegen_map) {
            if let Some(h) = cm.holes.iter().find(|h| h.id == hid) {
                return h.module == self.mod_name;
            }
            if let Some(fh) = cm.fn_holes.iter().find(|fh| fh.id == hid) {
                return fh.module == self.mod_name;
            }
            if let Some(th) = cm.type_holes.iter().find(|th| th.id == hid) {
                return th.module == self.mod_name;
            }
        }
        if pv.fn_def_path.is_some() {
            return self.fn_path_in_module(pv.fn_def_path.as_deref());
        }
        true
    }
}

#[derive(Clone)]
struct EdgeMeta {
    span: Option<String>,
    hole_id: Option<String>,
}

struct Lts {
    num_states: usize,
    initial: usize,
    tau_edges: Vec<Vec<(usize, EdgeMeta)>>,
    obs_edges: Vec<Vec<(SyncAction, usize, EdgeMeta)>>,
    deadlock: Vec<bool>,
    terminal: Vec<bool>,
    holds_lock: Vec<bool>,
}

/// Run branch-pruning stuttering refinement checking across the whole program.
pub fn verify_refinement(
    program: &Program,
    impl_net: &ImplNet,
    contract: Option<&ContractSpec>,
    codegen_map: Option<&CodegenMap>,
) -> Result<RefinementReport, String> {
    verify_refinement_for_module(program, impl_net, contract, codegen_map, None)
}

/// Run branch-pruning stuttering refinement checking, optionally projected to a
/// single module (`--module <MOD>`) combined with `summarize_program` lock-order
/// cycle freedom verification.
pub fn verify_refinement_for_module(
    program: &Program,
    impl_net: &ImplNet,
    contract: Option<&ContractSpec>,
    codegen_map: Option<&CodegenMap>,
    module_filter: Option<&str>,
) -> Result<RefinementReport, String> {
    verify_refinement_with_project(
        program,
        impl_net,
        contract,
        codegen_map,
        module_filter,
        None,
    )
}

fn validate_impl_net(impl_net: &ImplNet) -> Vec<RefinementViolation> {
    let mut errs = Vec::new();
    let push_err = |errs: &mut Vec<RefinementViolation>, msg: String| {
        errs.push(RefinementViolation {
            obligation: "O2_refinement".to_string(),
            kind: "invalid_impl_net".to_string(),
            message: msg,
            hole_id: None,
            sid: None,
            req_clauses: Vec::new(),
            rust_span: None,
            witness_trace: Vec::new(),
            expected_spec_ops: Vec::new(),
        });
    };

    if (impl_net.places.is_empty() && impl_net.states.is_empty()) || impl_net.transitions.is_empty()
    {
        push_err(
            &mut errs,
            format!(
                "invalid or empty implementation net (places={}, states={}, transitions={})",
                impl_net.places.len(),
                impl_net.states.len(),
                impl_net.transitions.len()
            ),
        );
        return errs;
    }

    if !impl_net.places.is_empty() {
        let place_ids: HashSet<usize> = impl_net.places.iter().map(|p| p.id).collect();
        if impl_net.states.is_empty()
            && impl_net.places.iter().all(|p| p.initial_tokens == 0)
        {
            push_err(
                &mut errs,
                "invalid implementation Petri net: initial marking has zero tokens".to_string(),
            );
        }
        for tr in &impl_net.transitions {
            for arc in tr.inputs.iter().chain(tr.outputs.iter()) {
                if !place_ids.contains(&arc.place()) {
                    push_err(
                        &mut errs,
                        format!(
                            "transition '{}' (id={}) references non-existent place id {}",
                            tr.name,
                            tr.id,
                            arc.place()
                        ),
                    );
                    break;
                }
            }
        }
    }

    if !impl_net.states.is_empty() {
        let mut state_ids: HashSet<usize> = HashSet::new();
        for s in &impl_net.states {
            if !state_ids.insert(s.id) {
                push_err(
                    &mut errs,
                    format!("duplicate implementation state id {}", s.id),
                );
                break;
            }
            if let Some(holders) = s.lock_holders.as_ref() {
                let mut seen_iids: HashSet<&str> = HashSet::new();
                for h in holders {
                    if let Some(iid) = h.instance_id.as_deref().map(str::trim).filter(|id| !id.is_empty())
                        && !seen_iids.insert(iid)
                    {
                        push_err(
                            &mut errs,
                            format!(
                                "state {} contains duplicate lock_holders instance_id '{}'",
                                s.id, iid
                            ),
                        );
                        break;
                    }
                }
            }
        }
        let initial_count = impl_net.states.iter().filter(|s| s.initial).count();
        if initial_count != 1 {
            push_err(
                &mut errs,
                format!(
                    "implementation net must define exactly 1 initial state (found {initial_count})"
                ),
            );
        }
        let mut trans_ids: HashSet<usize> = HashSet::new();
        for t in &impl_net.transitions {
            if !trans_ids.insert(t.id) {
                push_err(
                    &mut errs,
                    format!("duplicate implementation transition id {}", t.id),
                );
                break;
            }
        }
        for edge in &impl_net.edges {
            if !state_ids.contains(&edge.from) || !state_ids.contains(&edge.to) {
                push_err(
                    &mut errs,
                    format!(
                        "edge ({} -> {}) references non-existent implementation state id",
                        edge.from, edge.to
                    ),
                );
                break;
            }
            if !trans_ids.contains(&edge.transition) {
                push_err(
                    &mut errs,
                    format!(
                        "edge ({} -> {}) references non-existent transition id {}",
                        edge.from, edge.to, edge.transition
                    ),
                );
                break;
            }
        }
    }
    errs
}

/// Run branch-pruning stuttering refinement checking plus `O3_data_guard` source-level
/// checks against `project_dir` when supplied (`--project-dir <DIR>`).
pub fn verify_refinement_with_project(
    program: &Program,
    impl_net: &ImplNet,
    contract: Option<&ContractSpec>,
    codegen_map: Option<&CodegenMap>,
    module_filter: Option<&str>,
    project_dir: Option<&std::path::Path>,
) -> Result<RefinementReport, String> {
    let owned;
    let program = if program.has_structured_bodies() {
        let mut lowered = program.clone();
        lowered.ensure_lowered()?;
        owned = lowered;
        &owned
    } else {
        program
    };

    let static_report = concir_ir::validate::validate(program);
    if !static_report.valid {
        let first = static_report
            .diagnostics
            .iter()
            .find(|d| d.severity == concir_ir::diagnostic::Severity::Error)
            .map(|d| format!("[{}] {}", d.code, d.message))
            .unwrap_or_else(|| "invalid CIR program".into());
        return Err(first);
    }

    let sem = program::lower(program).map_err(|e| e.to_string())?;
    let module_scope = match module_filter {
        Some(m) => Some(ModuleScope::from_program(program, &sem, m)?),
        None => None,
    };

    let mut extraction_warnings = impl_net.extraction_warnings.clone();
    let structural_errs = validate_impl_net(impl_net);
    if !structural_errs.is_empty() {
        let mut check_statuses = BTreeMap::new();
        check_statuses.insert("hole_purity".into(), "not_run".into());
        check_statuses.insert("weak_simulation".into(), "fail".into());
        check_statuses.insert("deadlock_free".into(), "not_run".into());
        check_statuses.insert("lock_divergence_free".into(), "not_run".into());
        check_statuses.insert("preserved_goals".into(), "not_run".into());
        check_statuses.insert("data_guards".into(), "not_run".into());
        let mut verification_scope = BTreeMap::new();
        verification_scope.insert("impl_structural_valid".into(), "fail".into());
        return Ok(RefinementReport {
            schema: REFINEMENT_REPORT_SCHEMA.to_string(),
            outcome: "invalid".to_string(),
            relation: "stuttering_refinement".to_string(),
            checks: RefinementChecks {
                hole_purity: impl_net.purity_violations.is_empty(),
                weak_simulation: false,
                deadlock_free: false,
                lock_divergence_free: false,
                preserved_goals: false,
                data_guards: false,
            },
            check_statuses,
            obligation_results: Vec::new(),
            verification_scope,
            extraction_warnings,
            impl_net_valid: false,
            spec_states: 0,
            impl_states: impl_net.states.len(),
            violations: structural_errs,
        });
    }

    let bounds = contract
        .map(|c| AnalysisBounds::from(&c.bounds))
        .unwrap_or_default();

    // 1. Explore specification Petri net.
    let engine = concir_engine::hln::UnipnEngine::new(&sem, bounds.clone());
    let spec_reach = explore(&engine, &bounds);
    let spec_lts = build_spec_lts(&sem, &engine, &spec_reach, module_scope.as_ref());

    // 2. Build (or explore) implementation LTS with canonicalized sync labels.
    let canon = ResourceCanonicalizer::new(&sem, codegen_map);
    let (impl_lts, impl_truncated, impl_anomalies) =
        build_impl_lts(impl_net, &canon, module_scope.as_ref());
    let any_truncated = impl_net.truncated || impl_truncated || spec_reach.truncated;

    let mut violations: Vec<RefinementViolation> = Vec::new();
    let has_impl_anomalies = !impl_anomalies.is_empty();
    for av in impl_anomalies {
        extraction_warnings.push(av.message.clone());
        violations.push(av);
    }

    // ── Check 1: O1 Hole Purity ──
    let mut relevant_purity_violations = 0usize;
    for pv in &impl_net.purity_violations {
        if let Some(scope) = module_scope.as_ref() {
            if !scope.purity_violation_in_scope(pv, codegen_map) {
                continue;
            }
        }
        relevant_purity_violations += 1;
        let (sid, req_clauses) = hole_metadata(pv.hole_id.as_deref(), codegen_map);
        violations.push(RefinementViolation {
            obligation: "O1_purity".to_string(),
            kind: "sync_in_hole".to_string(),
            message: if pv.message.is_empty() {
                format!(
                    "synchronization or forbidden construct '{}' found inside hole '{}'",
                    pv.op.as_deref().unwrap_or("unknown"),
                    pv.hole_id.as_deref().unwrap_or("?")
                )
            } else {
                pv.message.clone()
            },
            hole_id: pv.hole_id.clone(),
            sid,
            req_clauses,
            rust_span: pv.span.clone(),
            witness_trace: Vec::new(),
            expected_spec_ops: Vec::new(),
        });
    }
    let hole_purity = relevant_purity_violations == 0;

    // ── Checks 2 & 3: Delegate weak simulation, deadlock, and lock-divergence to UniPN ──
    let spec_has_lock_tau_cycle = has_lock_holding_tau_cycle(&spec_lts).is_some();
    let (weak_sim_violation, deadlock_violation, lock_div_violation) =
        run_unipn_refinement(&impl_lts, &spec_lts, spec_has_lock_tau_cycle, codegen_map);

    let weak_sim_clean = weak_sim_violation.is_none();
    let weak_simulation = weak_sim_clean && !has_impl_anomalies;
    if let Some(v) = weak_sim_violation {
        violations.push(v);
    }

    let mut deadlock_free = deadlock_violation.is_none();
    if let Some(v) = deadlock_violation {
        violations.push(v);
    }

    let lock_divergence_free = lock_div_violation.is_none();
    if let Some(v) = lock_div_violation {
        violations.push(v);
    }

    // ── Compositional lock-order cycle check when `--module <MOD>` is specified ──
    if let Some(mod_name) = module_filter {
        let summary = concir_ir::summarize::summarize_program(program, Some(mod_name))?;
        let mod_in_cycle = summary
            .modules
            .first()
            .map(|m| m.cross_module_lock_cycle)
            .unwrap_or(false)
            || summary.cross_module_lock_cycle;
        if mod_in_cycle {
            deadlock_free = false;
            let cycles_desc: Vec<String> = summary
                .lock_cycles
                .iter()
                .map(|c| format!("[{}]", c.join(" -> ")))
                .collect();
            violations.push(RefinementViolation {
                obligation: "O2_refinement".to_string(),
                kind: "cross_module_lock_cycle".to_string(),
                message: format!(
                    "module '{mod_name}' participates in a cross-module lock-order cycle: {}",
                    cycles_desc.join(", ")
                ),
                hole_id: None,
                sid: None,
                req_clauses: Vec::new(),
                rust_span: None,
                witness_trace: Vec::new(),
                expected_spec_ops: Vec::new(),
            });
        }
    }

    // ── Check 4: Preserved Goals, Contract Obligations & Non-Triviality ──
    let (preserved_violations, preserved_unknown, obligation_results, prop_unknown) =
        check_preserved_goals_and_obligations(
            &impl_lts,
            &spec_lts,
            impl_net,
            &canon,
            contract,
            module_scope.as_ref(),
            deadlock_free,
            any_truncated,
            &mut extraction_warnings,
        );
    let preserved_goals = preserved_violations.is_empty() && !preserved_unknown && !any_truncated;
    violations.extend(preserved_violations);

    // ── Check 5: O3 Data-Guard Obligations ──
    let o3_ran = codegen_map.is_some() && project_dir.is_some();
    let o3_violations = match (codegen_map, project_dir) {
        (Some(cm), Some(dir)) => check_o3_obligations(cm, dir, module_filter),
        _ => Vec::new(),
    };
    let data_guards = o3_violations.is_empty();
    violations.extend(o3_violations);

    let mut check_statuses = BTreeMap::new();
    check_statuses.insert(
        "hole_purity".into(),
        if hole_purity { "pass" } else { "fail" }.into(),
    );
    check_statuses.insert(
        "weak_simulation".into(),
        if !weak_sim_clean {
            "fail"
        } else if has_impl_anomalies || any_truncated {
            "unknown"
        } else {
            "pass"
        }
        .into(),
    );
    check_statuses.insert(
        "deadlock_free".into(),
        if !deadlock_free {
            "fail"
        } else if any_truncated {
            "unknown"
        } else {
            "pass"
        }
        .into(),
    );
    check_statuses.insert(
        "lock_divergence_free".into(),
        if !lock_divergence_free {
            "fail"
        } else if any_truncated {
            "unknown"
        } else {
            "pass"
        }
        .into(),
    );
    check_statuses.insert(
        "preserved_goals".into(),
        if !preserved_goals && !preserved_unknown {
            "fail"
        } else if preserved_unknown || any_truncated {
            "unknown"
        } else {
            "pass"
        }
        .into(),
    );
    check_statuses.insert(
        "data_guards".into(),
        if !o3_ran {
            "not_run"
        } else if data_guards {
            "pass"
        } else {
            "fail"
        }
        .into(),
    );

    let has_hard_fail = !hole_purity
        || !weak_sim_clean
        || !deadlock_free
        || !lock_divergence_free
        || violations
            .iter()
            .any(|v| v.kind == "missing_preserved_goal" || v.kind == "contract_property_failed")
        || (o3_ran && !data_guards);

    let outcome = if has_hard_fail {
        "fail"
    } else if any_truncated || has_impl_anomalies || preserved_unknown || prop_unknown {
        "unknown"
    } else {
        "pass"
    };

    let mut verification_scope = BTreeMap::new();
    verification_scope.insert("o1_hole_purity".into(), "impl_checked".into());
    verification_scope.insert("o2_weak_simulation_deadlock".into(), "impl_checked".into());
    verification_scope.insert(
        "preserved_goals".into(),
        if contract.is_some_and(|c| !c.preserved.is_empty()) {
            "impl_checked".into()
        } else {
            "no_preserved_clauses_in_contract".into()
        },
    );
    let prop_scope_label = if contract.is_none_or(|c| c.properties.is_empty()) {
        "none"
    } else if obligation_results
        .iter()
        .any(|o| !o.kind.starts_with("preserved_") && o.scope == "impl")
    {
        if obligation_results
            .iter()
            .any(|o| !o.kind.starts_with("preserved_") && o.scope == "model_only")
        {
            "partial_impl_checked"
        } else {
            "impl_checked"
        }
    } else {
        "model_only_not_checked_on_impl"
    };
    verification_scope.insert("contract_temporal_properties".into(), prop_scope_label.into());
    verification_scope.insert(
        "o3_data_guards".into(),
        if o3_ran { "impl_checked" } else { "not_run" }.into(),
    );

    Ok(RefinementReport {
        schema: REFINEMENT_REPORT_SCHEMA.to_string(),
        outcome: outcome.to_string(),
        relation: "stuttering_refinement".to_string(),
        checks: RefinementChecks {
            hole_purity,
            weak_simulation,
            deadlock_free,
            lock_divergence_free,
            preserved_goals,
            data_guards,
        },
        check_statuses,
        obligation_results,
        verification_scope,
        extraction_warnings,
        impl_net_valid: true,
        spec_states: spec_lts.num_states,
        impl_states: impl_lts.num_states,
        violations,
    })
}

fn strip_rust_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut in_str = false;
    let mut in_char = false;
    let mut line_comment = false;
    let mut block_depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if line_comment {
            if b == b'\n' {
                line_comment = false;
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if block_depth > 0 {
            if b == b'/' && next == Some(b'*') {
                block_depth += 1;
                i += 2;
                continue;
            }
            if b == b'*' && next == Some(b'/') {
                block_depth -= 1;
                out.push(' ');
                i += 2;
                continue;
            }
            if b == b'\n' {
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if in_str {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && next == Some(b'/') {
            line_comment = true;
            i += 2;
            continue;
        }
        if b == b'/' && next == Some(b'*') {
            block_depth = 1;
            i += 2;
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == b'\'' {
            in_char = true;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

fn contains_ident(haystack: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let ibytes = ident.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = 0usize;
    while let Some(found) = haystack[pos..].find(ident) {
        let start = pos + found;
        let end = start + ibytes.len();
        let left_ok = start == 0 || !is_word(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_word(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn resolve_o3_anchor_location(
    cm: &CodegenMap,
    anchor_id: &str,
) -> (String, Option<(usize, usize)>) {
    if let Some(r) = cm.fn_hole_ranges.get(anchor_id) {
        let f = if r.file.is_empty() { "src/main.rs".to_string() } else { r.file.clone() };
        return (f, Some((r.start_line, r.end_line)));
    }
    if let Some(r) = cm.hole_ranges.get(anchor_id) {
        let f = if r.file.is_empty() { "src/main.rs".to_string() } else { r.file.clone() };
        return (f, Some((r.start_line, r.end_line)));
    }
    if let Some(fh) = cm.fn_holes.iter().find(|fh| fh.id == anchor_id) {
        let f = if fh.file.is_empty() { "src/main.rs".to_string() } else { fh.file.clone() };
        return (f, Some((fh.start_line, fh.end_line)));
    }
    if let Some(h) = cm.holes.iter().find(|h| h.id == anchor_id) {
        let f = if h.file.is_empty() { "src/main.rs".to_string() } else { h.file.clone() };
        return (f, Some((h.line.max(1), h.line.max(1))));
    }
    ("src/main.rs".to_string(), None)
}

fn extract_anchor_slice(
    src: &str,
    anchor_id: &str,
    fallback_range: Option<(usize, usize)>,
) -> Option<(String, usize)> {
    let markers = [
        (format!("/* @fn_begin({anchor_id}) */"), format!("/* @fn_end({anchor_id}) */")),
        (format!("/* @hole_begin({anchor_id}) */"), format!("/* @hole_end({anchor_id}) */")),
    ];
    for (begin_tok, end_tok) in markers {
        if let Some(b_pos) = src.find(&begin_tok) {
            let after_b = b_pos + begin_tok.len();
            let start_line = src[..b_pos].bytes().filter(|&b| b == b'\n').count() + 1;
            if let Some(e_rel) = src[after_b..].find(&end_tok) {
                return Some((src[after_b..after_b + e_rel].to_string(), start_line));
            }
        }
    }
    if let Some((start_line, end_line)) = fallback_range {
        if start_line > 0 && end_line >= start_line {
            let lines: Vec<&str> = src.lines().collect();
            let s_idx = start_line.saturating_sub(1).min(lines.len());
            let e_idx = end_line.min(lines.len());
            if s_idx < e_idx {
                return Some((lines[s_idx..e_idx].join("\n"), start_line));
            }
        }
    }
    None
}

fn line_has_field_mutation(line: &str, field: &str) -> bool {
    if !contains_ident(line, field) {
        return false;
    }
    // Assignment operators `+=`, `-=`, `*=`, `/=`, or single `=` (not `==`, `!=`, `<=`, `>=`, `=>`).
    if line.contains("+=") || line.contains("-=") || line.contains("*=") || line.contains("/=") {
        return true;
    }
    for (idx, _) in line.match_indices('=') {
        let prev = idx.checked_sub(1).and_then(|p| line.as_bytes().get(p).copied());
        let next = line.as_bytes().get(idx + 1).copied();
        if !matches!(prev, Some(b'=') | Some(b'!') | Some(b'<') | Some(b'>'))
            && !matches!(next, Some(b'=') | Some(b'>'))
        {
            return true;
        }
    }
    [
        ".store(",
        ".fetch_add(",
        ".fetch_sub(",
        ".swap(",
        ".insert(",
        ".push(",
        ".remove(",
        ".clear(",
        "replace(",
    ]
    .iter()
    .any(|m| line.contains(m))
}

fn o3_polarity_matches(slice: &str, field: &str, modeled_expr: &str) -> bool {
    let expr = modeled_expr.trim();
    let mut relevant_lines = Vec::new();
    for line in slice.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !line_has_field_mutation(trimmed, field) {
            continue;
        }
        relevant_lines.push(trimmed);
    }
    if relevant_lines.is_empty() {
        return false;
    }
    let joined = relevant_lines.join(" ");
    let has_inc = joined.contains("+=")
        || joined.contains(" + ")
        || joined.contains("fetch_add")
        || joined.contains("saturating_add")
        || joined.contains("wrapping_add")
        || joined.contains("checked_add");
    let has_dec = joined.contains("-=")
        || joined.contains(" - ")
        || joined.contains("fetch_sub")
        || joined.contains("saturating_sub")
        || joined.contains("wrapping_sub")
        || joined.contains("checked_sub");

    let mentions_field = contains_ident(expr, field) || expr.contains(field);
    let is_inc_expr = mentions_field
        && (expr.contains(" + ") || expr.contains(&format!("{field} +")) || expr.contains(&format!("+ {field}")));
    let is_dec_expr = mentions_field
        && (expr.contains(" - ") || expr.contains(&format!("{field} -")));

    if is_inc_expr {
        return has_inc && !(has_dec && !has_inc);
    }
    if is_dec_expr {
        return has_dec && !(has_inc && !has_dec);
    }
    if expr == "true" {
        return relevant_lines.iter().any(|l| contains_ident(l, "true"));
    }
    if expr == "false" {
        return relevant_lines.iter().any(|l| contains_ident(l, "false"));
    }
    if let Ok(target_num) = expr.parse::<i64>() {
        let expected_rhs = format!("= {target_num}");
        if relevant_lines.iter().any(|l| l.contains(&expected_rhs)) {
            return true;
        }
        // Reject explicit constant assignments to a contradictory literal (e.g. `= 0` when `1` expected).
        for line in &relevant_lines {
            if let Some((_, rhs)) = line.split_once('=') {
                let rhs_num = rhs.trim().trim_end_matches(';').trim();
                if let Ok(n) = rhs_num.parse::<i64>() {
                    if n == target_num {
                        return true;
                    }
                    return false;
                }
            }
        }
    }
    true
}

fn check_o3_obligations(
    cm: &CodegenMap,
    project_dir: &std::path::Path,
    module_filter: Option<&str>,
) -> Vec<RefinementViolation> {
    if cm.mode != "anchor" {
        return Vec::new();
    }
    let mut violations = Vec::new();
    let mut file_cache: HashMap<String, Option<String>> = HashMap::new();

    for ob in &cm.o3_obligations {
        if let Some(m) = module_filter {
            if ob.module != m {
                continue;
            }
        }
        let (rel_file, fallback_range) = resolve_o3_anchor_location(cm, &ob.anchor_id);
        let src_opt = file_cache
            .entry(rel_file.clone())
            .or_insert_with(|| std::fs::read_to_string(project_dir.join(&rel_file)).ok());
        let Some(src) = src_opt.as_deref() else {
            violations.push(RefinementViolation {
                obligation: "O3_data_guard".to_string(),
                kind: "missing_or_contradictory_update".to_string(),
                message: format!(
                    "O3 obligation `{}` expected source file `{rel_file}` for anchor `{}`",
                    ob.id, ob.anchor_id
                ),
                hole_id: Some(ob.anchor_id.clone()),
                sid: Some(ob.sid.clone()),
                req_clauses: ob.req.clone(),
                rust_span: Some(rel_file.clone()),
                witness_trace: Vec::new(),
                expected_spec_ops: Vec::new(),
            });
            continue;
        };

        let Some((slice, start_line)) = extract_anchor_slice(src, &ob.anchor_id, fallback_range)
        else {
            violations.push(RefinementViolation {
                obligation: "O3_data_guard".to_string(),
                kind: "missing_or_contradictory_update".to_string(),
                message: format!(
                    "O3 obligation `{}` could not locate anchor `{}` in `{rel_file}`",
                    ob.id, ob.anchor_id
                ),
                hole_id: Some(ob.anchor_id.clone()),
                sid: Some(ob.sid.clone()),
                req_clauses: ob.req.clone(),
                rust_span: Some(rel_file.clone()),
                witness_trace: Vec::new(),
                expected_spec_ops: Vec::new(),
            });
            continue;
        };

        let code = strip_rust_comments(&slice);
        if !o3_polarity_matches(&code, &ob.target_field, &ob.expr) {
            violations.push(RefinementViolation {
                obligation: "O3_data_guard".to_string(),
                kind: "missing_or_contradictory_update".to_string(),
                message: format!(
                    "O3 data-guard `{}` in anchor `{}` (`{}::{}` sid `{}`) does not reflect `{}` := `{}`",
                    ob.id,
                    ob.anchor_id,
                    ob.module,
                    ob.function,
                    ob.sid,
                    ob.target_field,
                    ob.expr
                ),
                hole_id: Some(ob.anchor_id.clone()),
                sid: Some(ob.sid.clone()),
                req_clauses: ob.req.clone(),
                rust_span: Some(format!("{rel_file}:{start_line}")),
                witness_trace: Vec::new(),
                expected_spec_ops: Vec::new(),
            });
        }
    }
    violations
}

fn hole_metadata(
    hole_id: Option<&str>,
    codegen_map: Option<&CodegenMap>,
) -> (Option<String>, Vec<String>) {
    let (Some(hid), Some(cm)) = (hole_id, codegen_map) else {
        return (None, Vec::new());
    };
    if let Some(h) = cm.holes.iter().find(|h| h.id == hid) {
        let sid = if h.sid.is_empty() {
            None
        } else {
            Some(h.sid.clone())
        };
        return (sid, h.req.clone());
    }
    if let Some(fh) = cm.fn_holes.iter().find(|fh| fh.id == hid) {
        return (None, fh.req.clone());
    }
    if let Some(th) = cm.type_holes.iter().find(|th| th.id == hid) {
        return (None, th.req.clone());
    }
    (None, Vec::new())
}

// ──────────────────── Resource Name Canonicalizer ────────────────────

struct ResourceCanonicalizer {
    spec_fqns: Vec<String>,
    field_to_fqn: Vec<(String, String)>,
}

impl ResourceCanonicalizer {
    fn new(sem: &SemProgram, codegen_map: Option<&CodegenMap>) -> Self {
        let spec_fqns: Vec<String> = sem
            .resources()
            .iter()
            .map(|r| fqn::fqn(sem.module_name(r.module), &r.name))
            .collect();

        let mut field_to_fqn = Vec::new();
        if let Some(cm) = codegen_map {
            for r in &cm.resources {
                if !r.field.is_empty() && !r.fqn.is_empty() {
                    field_to_fqn.push((r.field.clone(), r.fqn.clone()));
                }
            }
        }
        // Also synthesize ConcIR default codegen field names `r_<mod>__<name>`
        // and `r<id>_<mod>_<name>` so matching works even without `--codegen-map`.
        for r in sem.resources() {
            let m = sem.module_name(r.module);
            let fqn_str = fqn::fqn(m, &r.name);
            let s_mod = sanitize_ident(m);
            let s_name = sanitize_ident(&r.name);
            field_to_fqn.push((format!("r_{s_mod}__{s_name}"), fqn_str.clone()));
            field_to_fqn.push((format!("r{}_{s_mod}_{s_name}", r.id.0), fqn_str));
        }

        // Prefer longer field names first to avoid prefix collisions.
        field_to_fqn.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));

        ResourceCanonicalizer {
            spec_fqns,
            field_to_fqn,
        }
    }

    fn canonicalize_checked(&self, raw: &str) -> Result<String, Vec<String>> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        // 1. Exact spec FQN match.
        if self.spec_fqns.iter().any(|f| f == trimmed) {
            return Ok(trimmed.to_string());
        }
        // 2. Codegen field name match (exact or substring like `shared.r_main__m`).
        for (field, fqn_str) in &self.field_to_fqn {
            if trimmed == field
                || trimmed.ends_with(&format!(".{field}"))
                || trimmed.ends_with(&format!("::{field}"))
                || trimmed.contains(field)
            {
                return Ok(fqn_str.clone());
            }
        }
        // 3. Suffix match on short resource name (must be unambiguous).
        let short_matches: Vec<String> = self
            .spec_fqns
            .iter()
            .filter(|f| {
                let short = f.rsplit("::").next().unwrap_or(f.as_str());
                trimmed == short
                    || trimmed.ends_with(&format!(".{short}"))
                    || trimmed.ends_with(&format!("::{short}"))
                    || trimmed.ends_with(&format!("__{short}"))
            })
            .cloned()
            .collect();
        if short_matches.len() == 1 {
            return Ok(short_matches[0].clone());
        }
        if short_matches.len() > 1 {
            return Err(short_matches);
        }
        // 4. Fallback: preserve raw name so unauthorized resources remain distinct.
        Ok(trimmed.to_string())
    }

    fn canonicalize(&self, raw: &str) -> String {
        self.canonicalize_checked(raw)
            .unwrap_or_else(|_| raw.trim().to_string())
    }
}

fn sanitize_ident(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

// ──────────────────── Spec LTS Construction ────────────────────

fn build_spec_lts(
    sem: &SemProgram,
    engine: &concir_engine::hln::UnipnEngine,
    reach: &crate::model_check::Reachability<NetState>,
    module_scope: Option<&ModuleScope>,
) -> Lts {
    let n = reach.states.len();
    let mut tau_edges: Vec<Vec<(usize, EdgeMeta)>> = vec![Vec::new(); n];
    let mut obs_edges: Vec<Vec<(SyncAction, usize, EdgeMeta)>> = vec![Vec::new(); n];
    let mut deadlock = vec![false; n];
    let mut terminal = vec![false; n];
    let mut holds_lock = vec![false; n];

    let empty_meta = EdgeMeta {
        span: None,
        hole_id: None,
    };

    for (u, state) in reach.states.iter().enumerate() {
        holds_lock[u] = spec_state_holds_lock(sem, engine, state);
        if reach.edges[u].is_empty() {
            if engine.is_finished(state) {
                terminal[u] = true;
            } else {
                deadlock[u] = true;
            }
        }
        for (v, label) in &reach.edges[u] {
            let dst_state = &reach.states[*v];
            if let Some(action) = classify_spec_edge(sem, engine, state, dst_state, label) {
                let keep = module_scope.map_or(true, |sc| {
                    sc.spec_edge_in_scope(&action.resource, label.origin.module)
                });
                if keep {
                    obs_edges[u].push((action, *v, empty_meta.clone()));
                } else {
                    tau_edges[u].push((*v, empty_meta.clone()));
                }
            } else {
                tau_edges[u].push((*v, empty_meta.clone()));
            }
        }
    }

    Lts {
        num_states: n,
        initial: 0,
        tau_edges,
        obs_edges,
        deadlock,
        terminal,
        holds_lock,
    }
}

fn spec_resource_fqn(sem: &SemProgram, r: ResourceId) -> String {
    let res = sem.resource(r);
    fqn::fqn(sem.module_name(res.module), &res.name)
}

fn spec_state_holds_lock(sem: &SemProgram, _engine: &concir_engine::hln::UnipnEngine, state: &NetState) -> bool {
    for r in sem.resources() {
        let rid = r.id.0 as usize;
        match r.kind {
            ResKind::Mutex => {
                if state.mutexes.get(&rid).copied().flatten().is_some() {
                    return true;
                }
            }
            ResKind::RwLock => {
                if matches!(
                    state.rwlocks.get(&rid),
                    Some(RwState::Reading(_) | RwState::Writing(_))
                ) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn classify_spec_edge(
    sem: &SemProgram,
    _engine: &concir_engine::hln::UnipnEngine,
    src: &NetState,
    dst: &NetState,
    label: &concir_sem::outcome::StepLabel,
) -> Option<SyncAction> {
    let fqn_of = |r: ResourceId| spec_resource_fqn(sem, r);
    let thread_blocked = |st: &NetState, tid: concir_sem::ids::ThreadId| -> bool {
        st.find_thread(tid.0 as u32)
            .is_some_and(|(_, tok)| tok.wait_tag.is_some())
    };

    match label.origin.phase {
        Phase::Statement => {
            let sid = label.origin.sid?;
            let stmt = sem.function(label.origin.function).body.get(sid)?;
            match &stmt.op {
                SemOp::MutexLock { resource } => {
                    // Only emit `mutex_lock` when the lock is actually acquired
                    // (Free -> Held), not when blocking into contend.
                    let rid = resource.0 as usize;
                    let was_free = src.mutexes.get(&rid).copied().flatten().is_none();
                    let now_held = dst.mutexes.get(&rid).copied().flatten().is_some();
                    if was_free && now_held {
                        Some(SyncAction {
                            op: "mutex_lock".into(),
                            resource: fqn_of(*resource),
                        })
                    } else {
                        None
                    }
                }
                SemOp::MutexUnlock { resource } => Some(SyncAction {
                    op: "mutex_unlock".into(),
                    resource: fqn_of(*resource),
                }),
                SemOp::RwLockRead { resource } => {
                    if let Some(tid) = label.thread
                        && thread_blocked(dst, tid)
                    {
                        return None;
                    }
                    Some(SyncAction {
                        op: "rwlock_read_lock".into(),
                        resource: fqn_of(*resource),
                    })
                }
                SemOp::RwLockWrite { resource } => {
                    if let Some(tid) = label.thread
                        && thread_blocked(dst, tid)
                    {
                        return None;
                    }
                    Some(SyncAction {
                        op: "rwlock_write_lock".into(),
                        resource: fqn_of(*resource),
                    })
                }
                SemOp::RwLockUnlock { resource } => {
                    let op = match src.rwlocks.get(&(resource.0 as usize)) {
                        Some(RwState::Writing(_)) => "rwlock_write_unlock",
                        Some(RwState::Reading(_)) => "rwlock_read_unlock",
                        _ => "rwlock_unlock",
                    };
                    Some(SyncAction {
                        op: op.into(),
                        resource: fqn_of(*resource),
                    })
                }
                SemOp::CondvarWait { condvar, .. } => Some(SyncAction {
                    op: "condvar_wait".into(),
                    resource: fqn_of(*condvar),
                }),
                SemOp::CondvarNotify { condvar } => Some(SyncAction {
                    op: "condvar_notify".into(),
                    resource: fqn_of(*condvar),
                }),
                SemOp::CondvarNotifyAll { condvar } => Some(SyncAction {
                    op: "condvar_notify_all".into(),
                    resource: fqn_of(*condvar),
                }),
                SemOp::SemaphoreAcquire { resource, .. } => {
                    let rid = resource.0 as usize;
                    let before = src.semaphores.get(&rid).copied().unwrap_or(0);
                    let after = dst.semaphores.get(&rid).copied().unwrap_or(0);
                    if after < before {
                        Some(SyncAction {
                            op: "sem_acquire".into(),
                            resource: fqn_of(*resource),
                        })
                    } else {
                        None
                    }
                }
                SemOp::SemaphoreRelease { resource, .. } => Some(SyncAction {
                    op: "sem_release".into(),
                    resource: fqn_of(*resource),
                }),
                SemOp::ChannelSend { channel, .. } => {
                    if let Some(tid) = label.thread
                        && thread_blocked(dst, tid)
                    {
                        return None;
                    }
                    Some(SyncAction {
                        op: "channel_send".into(),
                        resource: fqn_of(*channel),
                    })
                }
                SemOp::ChannelRecv { channel, .. } => {
                    if let Some(tid) = label.thread
                        && thread_blocked(dst, tid)
                    {
                        return None;
                    }
                    Some(SyncAction {
                        op: "channel_recv".into(),
                        resource: fqn_of(*channel),
                    })
                }
                SemOp::AtomicLoad { resource, .. } => Some(SyncAction {
                    op: "atomic_load".into(),
                    resource: fqn_of(*resource),
                }),
                SemOp::AtomicStore { resource, .. } => Some(SyncAction {
                    op: "atomic_store".into(),
                    resource: fqn_of(*resource),
                }),
                SemOp::AtomicCas { resource, .. } => Some(SyncAction {
                    op: "atomic_cas".into(),
                    resource: fqn_of(*resource),
                }),
                _ => None,
            }
        }
        Phase::Reacquire | Phase::Wake => {
            let frame_id = label.frame?;
            let frame = src.all_tokens().find_map(|(_, tok)| {
                tok.stack.iter().find(|fr| fr.frame_id as u64 == frame_id.0)
            })?;
            let stmt = sem
                .function(concir_sem::ids::FunctionId(frame.func as u32))
                .body
                .get(frame.pc)?;
            match &stmt.op {
                SemOp::MutexLock { resource } => Some(SyncAction {
                    op: "mutex_lock".into(),
                    resource: fqn_of(*resource),
                }),
                SemOp::RwLockRead { resource } => Some(SyncAction {
                    op: "rwlock_read_lock".into(),
                    resource: fqn_of(*resource),
                }),
                SemOp::RwLockWrite { resource } => Some(SyncAction {
                    op: "rwlock_write_lock".into(),
                    resource: fqn_of(*resource),
                }),
                // CondvarWait lock re-acquisition is internal to condvar_wait.
                SemOp::CondvarWait { .. } => None,
                SemOp::SemaphoreAcquire { resource, .. } => Some(SyncAction {
                    op: "sem_acquire".into(),
                    resource: fqn_of(*resource),
                }),
                SemOp::ChannelSend { channel, .. } => Some(SyncAction {
                    op: "channel_send".into(),
                    resource: fqn_of(*channel),
                }),
                SemOp::ChannelRecv { channel, .. } => Some(SyncAction {
                    op: "channel_recv".into(),
                    resource: fqn_of(*channel),
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

// ──────────────────── Impl LTS Construction ────────────────────

enum ClassifiedImplEdge {
    Obs(SyncAction),
    Tau,
}

fn classify_impl_transition(
    tr: &ImplTransition,
    canon: &ResourceCanonicalizer,
    module_scope: Option<&ModuleScope>,
    seen_anomalies: &mut BTreeSet<(String, String)>,
    anomalies: &mut Vec<RefinementViolation>,
) -> ClassifiedImplEdge {
    let op_trimmed = tr.op.trim();
    if op_trimmed.is_empty() || op_trimmed == "tau" || is_thread_lifecycle_op(op_trimmed) {
        return ClassifiedImplEdge::Tau;
    }
    if !is_sync_resource_op(op_trimmed) {
        let key = ("unknown_sync_op".to_string(), format!("{}:{}", tr.op, tr.name));
        if seen_anomalies.insert(key) {
            anomalies.push(RefinementViolation {
                obligation: "O2_refinement".to_string(),
                kind: "unknown_sync_op".to_string(),
                message: format!(
                    "unrecognized synchronization operation '{}' on transition '{}' (refusing silent tau erasure)",
                    tr.op, tr.name
                ),
                hole_id: tr.hole_id.clone(),
                sid: None,
                req_clauses: Vec::new(),
                rust_span: tr.span.clone(),
                witness_trace: Vec::new(),
                expected_spec_ops: Vec::new(),
            });
        }
        return ClassifiedImplEdge::Tau;
    }
    if !tr.observable {
        return ClassifiedImplEdge::Tau;
    }
    let res = match tr.resource.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw_r) => match canon.canonicalize_checked(raw_r) {
            Ok(r) => r,
            Err(cands) => {
                let key = ("ambiguous_resource".to_string(), raw_r.to_string());
                if seen_anomalies.insert(key) {
                    anomalies.push(RefinementViolation {
                        obligation: "O2_refinement".to_string(),
                        kind: "ambiguous_resource_mapping".to_string(),
                        message: format!(
                            "ambiguous resource '{}' on op '{}' matches multiple spec resources [{}]",
                            raw_r,
                            tr.op,
                            cands.join(", ")
                        ),
                        hole_id: tr.hole_id.clone(),
                        sid: None,
                        req_clauses: Vec::new(),
                        rust_span: tr.span.clone(),
                        witness_trace: Vec::new(),
                        expected_spec_ops: Vec::new(),
                    });
                }
                raw_r.to_string()
            }
        },
        None => {
            let key = ("missing_resource".to_string(), format!("{}:{}", tr.op, tr.name));
            if seen_anomalies.insert(key) {
                anomalies.push(RefinementViolation {
                    obligation: "O2_refinement".to_string(),
                    kind: "missing_resource_mapping".to_string(),
                    message: format!(
                        "observable synchronization operation '{}' on transition '{}' is missing its target resource mapping",
                        tr.op, tr.name
                    ),
                    hole_id: tr.hole_id.clone(),
                    sid: None,
                    req_clauses: Vec::new(),
                    rust_span: tr.span.clone(),
                    witness_trace: Vec::new(),
                    expected_spec_ops: Vec::new(),
                });
            }
            return ClassifiedImplEdge::Tau;
        }
    };
    let keep = module_scope.map_or(true, |sc| sc.impl_edge_in_scope(&res, tr.fn_def_path.as_deref()));
    if keep {
        ClassifiedImplEdge::Obs(SyncAction {
            op: tr.op.clone(),
            resource: res,
        })
    } else {
        ClassifiedImplEdge::Tau
    }
}

fn build_impl_lts(
    impl_net: &ImplNet,
    canon: &ResourceCanonicalizer,
    module_scope: Option<&ModuleScope>,
) -> (Lts, bool, Vec<RefinementViolation>) {
    if impl_net.states.is_empty() && !impl_net.places.is_empty() {
        return explore_impl_petri_net(impl_net, canon, module_scope);
    }

    let trans_by_id: HashMap<usize, &ImplTransition> =
        impl_net.transitions.iter().map(|t| (t.id, t)).collect();
    let state_idx_by_id: HashMap<usize, usize> = impl_net
        .states
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();

    let n = impl_net.states.len().max(1);
    let mut tau_edges: Vec<Vec<(usize, EdgeMeta)>> = vec![Vec::new(); n];
    let mut obs_edges: Vec<Vec<(SyncAction, usize, EdgeMeta)>> = vec![Vec::new(); n];
    let mut deadlock = vec![false; n];
    let mut terminal = vec![false; n];
    let mut holds_lock = vec![false; n];
    let mut anomalies = Vec::new();
    let mut seen_anomalies: BTreeSet<(String, String)> = BTreeSet::new();
    let mut initial = 0usize;

    for (i, st) in impl_net.states.iter().enumerate() {
        if st.initial {
            initial = i;
        }
        deadlock[i] = st.deadlock;
        terminal[i] = st.terminal;
        holds_lock[i] = st.held_locks.as_ref().is_some_and(|h| !h.is_empty())
            || st
                .lock_holders
                .as_ref()
                .is_some_and(|hs| hs.iter().any(|h| !h.held_locks.is_empty()));
    }

    for edge in &impl_net.edges {
        let Some(&u) = state_idx_by_id.get(&edge.from) else {
            continue;
        };
        let Some(&v) = state_idx_by_id.get(&edge.to) else {
            continue;
        };
        let t = trans_by_id.get(&edge.transition).copied();
        let meta = EdgeMeta {
            span: t.and_then(|tr| tr.span.clone()),
            hole_id: t.and_then(|tr| tr.hole_id.clone()),
        };
        if let Some(tr) = t {
            match classify_impl_transition(tr, canon, module_scope, &mut seen_anomalies, &mut anomalies) {
                ClassifiedImplEdge::Obs(act) => {
                    obs_edges[u].push((act, v, meta));
                    continue;
                }
                ClassifiedImplEdge::Tau => {}
            }
        }
        tau_edges[u].push((v, meta));
    }

    (
        Lts {
            num_states: n,
            initial,
            tau_edges,
            obs_edges,
            deadlock,
            terminal,
            holds_lock,
        },
        false,
        anomalies,
    )
}

/// Fallback Petri-net reachability exploration when `impl_sync_net.json`
/// supplies `places` + `transitions` without a pre-computed `states`/`edges` graph.
fn explore_impl_petri_net(
    impl_net: &ImplNet,
    canon: &ResourceCanonicalizer,
    module_scope: Option<&ModuleScope>,
) -> (Lts, bool, Vec<RefinementViolation>) {
    const MAX_IMPL_STATES: usize = 50_000;

    let place_idx: HashMap<usize, usize> = impl_net
        .places
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id, i))
        .collect();
    let num_places = impl_net.places.len();
    let init_marking: Vec<usize> = impl_net.places.iter().map(|p| p.initial_tokens).collect();

    let lock_places: Vec<usize> = impl_net
        .places
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            matches!(
                p.resource_kind.as_deref(),
                Some("Mutex" | "mutex" | "RwLock" | "rwlock" | "Lock" | "lock")
            ) || p.class == "lock"
        })
        .map(|(i, _)| i)
        .collect();

    let mut marking_to_id: HashMap<Vec<usize>, usize> = HashMap::new();
    let mut markings: Vec<Vec<usize>> = Vec::new();
    let mut tau_edges: Vec<Vec<(usize, EdgeMeta)>> = Vec::new();
    let mut obs_edges: Vec<Vec<(SyncAction, usize, EdgeMeta)>> = Vec::new();
    let mut deadlock: Vec<bool> = Vec::new();
    let mut terminal: Vec<bool> = Vec::new();
    let mut holds_lock: Vec<bool> = Vec::new();
    let mut queue = VecDeque::new();
    let mut truncated = false;
    let mut anomalies = Vec::new();
    let mut seen_anomalies: BTreeSet<(String, String)> = BTreeSet::new();

    marking_to_id.insert(init_marking.clone(), 0);
    markings.push(init_marking.clone());
    tau_edges.push(Vec::new());
    obs_edges.push(Vec::new());
    deadlock.push(false);
    terminal.push(false);
    holds_lock.push(false);
    queue.push_back(0usize);

    while let Some(u) = queue.pop_front() {
        let m = markings[u].clone();
        holds_lock[u] = lock_places
            .iter()
            .any(|&pi| m[pi] < init_marking[pi]);

        let mut fired_any = false;
        for tr in &impl_net.transitions {
            // Check input token requirements.
            let mut need: HashMap<usize, usize> = HashMap::new();
            let mut valid = true;
            for &arc in &tr.inputs {
                if let Some(&pi) = place_idx.get(&arc.place()) {
                    *need.entry(pi).or_insert(0) += arc.weight();
                } else {
                    valid = false;
                    break;
                }
            }
            if !valid || need.iter().any(|(&pi, &cnt)| m[pi] < cnt) {
                continue;
            }
            fired_any = true;
            let mut next_m = m.clone();
            for (&pi, &cnt) in &need {
                next_m[pi] -= cnt;
            }
            for &arc in &tr.outputs {
                if let Some(&pi) = place_idx.get(&arc.place()) {
                    next_m[pi] += arc.weight();
                }
            }

            let v = if let Some(&existing) = marking_to_id.get(&next_m) {
                existing
            } else {
                if markings.len() >= MAX_IMPL_STATES {
                    truncated = true;
                    break;
                }
                let id = markings.len();
                marking_to_id.insert(next_m.clone(), id);
                markings.push(next_m);
                tau_edges.push(Vec::new());
                obs_edges.push(Vec::new());
                deadlock.push(false);
                terminal.push(false);
                holds_lock.push(false);
                queue.push_back(id);
                id
            };

            let meta = EdgeMeta {
                span: tr.span.clone(),
                hole_id: tr.hole_id.clone(),
            };
            match classify_impl_transition(tr, canon, module_scope, &mut seen_anomalies, &mut anomalies) {
                ClassifiedImplEdge::Obs(act) => obs_edges[u].push((act, v, meta)),
                ClassifiedImplEdge::Tau => tau_edges[u].push((v, meta)),
            }
        }

        if !fired_any {
            // Deadlock if any lock is held or any non-end control place still has tokens.
            let non_end_active = (0..num_places).any(|pi| {
                m[pi] > 0
                    && impl_net.places[pi].class == "control"
                    && !impl_net.places[pi].name.contains("end")
            });
            if holds_lock[u] || non_end_active {
                deadlock[u] = true;
            } else {
                terminal[u] = true;
            }
        }
        if truncated {
            break;
        }
    }

    (
        Lts {
            num_states: markings.len(),
            initial: 0,
            tau_edges,
            obs_edges,
            deadlock,
            terminal,
            holds_lock,
        },
        truncated,
        anomalies,
    )
}

// ──────────────────── UniPN Stuttering Refinement Bridge ────────────────────

fn compute_tau_closure(lts: &Lts) -> Vec<BTreeSet<usize>> {
    let mut closures = vec![BTreeSet::new(); lts.num_states];
    for start in 0..lts.num_states {
        let mut seen = BTreeSet::new();
        let mut q = VecDeque::new();
        seen.insert(start);
        q.push_back(start);
        while let Some(u) = q.pop_front() {
            for (v, _) in &lts.tau_edges[u] {
                if seen.insert(*v) {
                    q.push_back(*v);
                }
            }
        }
        closures[start] = seen;
    }
    closures
}

fn compute_spec_weak_map(
    spec: &Lts,
    spec_tau: &[BTreeSet<usize>],
    collapse_notify_all: bool,
    collapse_rwlock_unlock: bool,
) -> Vec<BTreeMap<SyncAction, BTreeSet<usize>>> {
    let mut out = vec![BTreeMap::new(); spec.num_states];
    for q in 0..spec.num_states {
        let map = &mut out[q];
        for &q_mid in &spec_tau[q] {
            for (act, q_after, _) in &spec.obs_edges[q_mid] {
                let norm = SyncAction {
                    op: normalize_op_for_matching(
                        &act.op,
                        collapse_notify_all,
                        collapse_rwlock_unlock,
                    ),
                    resource: act.resource.clone(),
                };
                let entry = map.entry(norm).or_insert_with(BTreeSet::new);
                for &q_end in &spec_tau[*q_after] {
                    entry.insert(q_end);
                }
            }
        }
    }
    out
}

fn run_unipn_refinement(
    impl_lts: &Lts,
    spec_lts: &Lts,
    spec_has_lock_tau_cycle: bool,
    codegen_map: Option<&CodegenMap>,
) -> (
    Option<RefinementViolation>,
    Option<RefinementViolation>,
    Option<RefinementViolation>,
) {
    if impl_lts.num_states == 0 || spec_lts.num_states == 0 {
        return (None, None, None);
    }

    // Decide whether `spn`'s coarse notify or generic rwlock_unlock normalization applies.
    let impl_has_notify_all = impl_lts
        .obs_edges
        .iter()
        .flatten()
        .any(|(a, _, _)| a.op == "condvar_notify_all");
    let collapse_notify_all = !impl_has_notify_all;

    let impl_has_generic_rw_unlock = impl_lts
        .obs_edges
        .iter()
        .flatten()
        .any(|(a, _, _)| a.op == "rwlock_unlock");
    let collapse_rwlock_unlock = impl_has_generic_rw_unlock;

    let mut impl_edges: Vec<(usize, usize, Option<SyncAction>, usize)> = Vec::new();
    let mut impl_edge_info: Vec<(Option<SyncAction>, EdgeMeta)> = Vec::new();
    for u in 0..impl_lts.num_states {
        for (v, meta) in &impl_lts.tau_edges[u] {
            let tag = impl_edge_info.len();
            impl_edge_info.push((None, meta.clone()));
            impl_edges.push((u, *v, None, tag));
        }
        for (act, v, meta) in &impl_lts.obs_edges[u] {
            let tag = impl_edge_info.len();
            impl_edge_info.push((Some(act.clone()), meta.clone()));
            let norm = SyncAction {
                op: normalize_op_for_matching(
                    &act.op,
                    collapse_notify_all,
                    collapse_rwlock_unlock,
                ),
                resource: act.resource.clone(),
            };
            impl_edges.push((u, *v, Some(norm), tag));
        }
    }

    let mut spec_edges: Vec<(usize, usize, Option<SyncAction>)> = Vec::new();
    for u in 0..spec_lts.num_states {
        for (v, _) in &spec_lts.tau_edges[u] {
            spec_edges.push((u, *v, None));
        }
        for (act, v, _) in &spec_lts.obs_edges[u] {
            let norm = SyncAction {
                op: normalize_op_for_matching(
                    &act.op,
                    collapse_notify_all,
                    collapse_rwlock_unlock,
                ),
                resource: act.resource.clone(),
            };
            spec_edges.push((u, *v, Some(norm)));
        }
    }

    let res = check_stuttering_refinement(
        impl_lts.num_states,
        impl_lts.initial,
        &impl_edges,
        spec_lts.num_states,
        spec_lts.initial,
        &spec_edges,
        |s| impl_lts.deadlock[s],
        |s| spec_lts.deadlock[s],
        |s| impl_lts.holds_lock[s],
        spec_has_lock_tau_cycle,
    );

    // ── Map weak simulation violation ──
    let weak_sim_violation = if res.simulated {
        None
    } else {
        let spec_tau = compute_tau_closure(spec_lts);
        let spec_weak = compute_spec_weak_map(
            spec_lts,
            &spec_tau,
            collapse_notify_all,
            collapse_rwlock_unlock,
        );

        let mut witness_trace = Vec::new();
        let mut last_meta = EdgeMeta {
            span: None,
            hole_id: None,
        };
        let mut prefix_norm_actions: Vec<SyncAction> = Vec::new();

        if let Some(w) = &res.simulation_witness {
            for &tag in &w.impl_edge_tags {
                if let Some((act_opt, meta)) = impl_edge_info.get(tag) {
                    if let Some(act) = act_opt {
                        witness_trace.push(WitnessStep {
                            step: witness_trace.len(),
                            op: act.op.clone(),
                            resource: act.resource.clone(),
                            span: meta.span.clone(),
                        });
                        prefix_norm_actions.push(SyncAction {
                            op: normalize_op_for_matching(
                                &act.op,
                                collapse_notify_all,
                                collapse_rwlock_unlock,
                            ),
                            resource: act.resource.clone(),
                        });
                        last_meta = meta.clone();
                    }
                }
            }
        }

        // Compute the spec frontier right before the final failing action so we
        // report exact `expected_spec_ops`.
        let mut frontier: BTreeSet<usize> = spec_tau[spec_lts.initial].clone();
        let prefix_len = prefix_norm_actions.len().saturating_sub(1);
        for act in &prefix_norm_actions[..prefix_len] {
            let mut next_frontier = BTreeSet::new();
            for &q in &frontier {
                if let Some(dests) = spec_weak[q].get(act) {
                    next_frontier.extend(dests.iter().copied());
                }
            }
            if next_frontier.is_empty() {
                break;
            }
            frontier = next_frontier;
        }
        let mut expected: BTreeSet<String> = BTreeSet::new();
        for &q in &frontier {
            for spec_act in spec_weak[q].keys() {
                expected.insert(spec_act.display());
            }
        }

        let failed_display = res
            .simulation_witness
            .as_ref()
            .and_then(|w| w.failed_action.as_ref())
            .map(|a| a.display())
            .or_else(|| {
                witness_trace
                    .last()
                    .map(|s| format!("{}({})", s.op, s.resource))
            })
            .unwrap_or_else(|| "<step>".to_string());

        let (sid, req_clauses) = hole_metadata(last_meta.hole_id.as_deref(), codegen_map);
        Some(RefinementViolation {
            obligation: "O2_refinement".to_string(),
            kind: "unexpected_sync_step".to_string(),
            message: format!(
                "implementation performed unauthorized synchronization step '{failed_display}' after {} observable step(s)",
                witness_trace.len().saturating_sub(1)
            ),
            hole_id: last_meta.hole_id,
            sid,
            req_clauses,
            rust_span: last_meta.span,
            witness_trace,
            expected_spec_ops: expected.into_iter().collect(),
        })
    };

    // ── Map deadlock violation ──
    let deadlock_violation = if res.deadlocked_impl_states.is_empty() {
        None
    } else {
        let traces = reachable_states_with_trace(impl_lts);
        let mut dls = res.deadlocked_impl_states.clone();
        dls.sort_by_key(|&s| (traces.get(&s).map_or(usize::MAX, Vec::len), s));
        let dl = dls[0];
        let witness = traces.get(&dl).cloned().unwrap_or_default();
        Some(RefinementViolation {
            obligation: "O2_refinement".to_string(),
            kind: "deadlock_introduced".to_string(),
            message: format!(
                "implementation reaches a deadlock state (state {dl}) after {} observable step(s)",
                witness.len()
            ),
            hole_id: None,
            sid: None,
            req_clauses: Vec::new(),
            rust_span: witness.last().and_then(|s| s.span.clone()),
            witness_trace: witness,
            expected_spec_ops: Vec::new(),
        })
    };

    // ── Map lock-divergence violation ──
    let lock_div_violation = res.lock_divergences.first().map(|div| {
        let mut witness = Vec::new();
        for &tag in &div.prefix_edge_tags {
            if let Some((Some(act), meta)) = impl_edge_info.get(tag) {
                witness.push(WitnessStep {
                    step: witness.len(),
                    op: act.op.clone(),
                    resource: act.resource.clone(),
                    span: meta.span.clone(),
                });
            }
        }
        let mut chosen_meta = EdgeMeta {
            span: None,
            hole_id: None,
        };
        for &tag in &div.cycle_edge_tags {
            if let Some((_, meta)) = impl_edge_info.get(tag) {
                if meta.hole_id.is_some() {
                    chosen_meta = meta.clone();
                    break;
                }
                if chosen_meta.span.is_none() && meta.span.is_some() {
                    chosen_meta = meta.clone();
                }
            }
        }
        let cyc_state = div.cycle_states.first().copied().unwrap_or(0);
        let (sid, req_clauses) = hole_metadata(chosen_meta.hole_id.as_deref(), codegen_map);
        RefinementViolation {
            obligation: "O2_refinement".to_string(),
            kind: "lock_divergence".to_string(),
            message: format!(
                "reachable tau-cycle detected while holding lock(s) at implementation state {cyc_state}"
            ),
            hole_id: chosen_meta.hole_id,
            sid,
            req_clauses,
            rust_span: chosen_meta.span,
            witness_trace: witness,
            expected_spec_ops: Vec::new(),
        }
    });

    (weak_sim_violation, deadlock_violation, lock_div_violation)
}

// ──────────────────── Deadlock & Lock-Divergence Checks ────────────────────

fn reachable_states_with_trace(lts: &Lts) -> HashMap<usize, Vec<WitnessStep>> {
    let mut traces: HashMap<usize, Vec<WitnessStep>> = HashMap::new();
    let mut queue = VecDeque::new();
    traces.insert(lts.initial, Vec::new());
    queue.push_back(lts.initial);

    while let Some(u) = queue.pop_front() {
        let cur = traces[&u].clone();
        for (v, _) in &lts.tau_edges[u] {
            if !traces.contains_key(v) {
                traces.insert(*v, cur.clone());
                queue.push_back(*v);
            }
        }
        for (act, v, meta) in &lts.obs_edges[u] {
            if !traces.contains_key(v) {
                let mut next = cur.clone();
                next.push(WitnessStep {
                    step: next.len(),
                    op: act.op.clone(),
                    resource: act.resource.clone(),
                    span: meta.span.clone(),
                });
                traces.insert(*v, next);
                queue.push_back(*v);
            }
        }
    }
    traces
}

/// Returns `(cycle_state, optional_meta)` if the LTS has a reachable $\tau$-cycle
/// while holding at least one lock.
fn has_lock_holding_tau_cycle(lts: &Lts) -> Option<(usize, EdgeMeta)> {
    let traces = reachable_states_with_trace(lts);
    let nodes: Vec<usize> = traces
        .keys()
        .copied()
        .filter(|&s| lts.holds_lock[s])
        .collect();
    if nodes.is_empty() {
        return None;
    }
    let idx_of: HashMap<usize, usize> = nodes.iter().enumerate().map(|(i, &s)| (s, i)).collect();
    let n = nodes.len();
    let mut adj: Vec<Vec<(usize, EdgeMeta)>> = vec![Vec::new(); n];
    for (ui, &u) in nodes.iter().enumerate() {
        for (v, meta) in &lts.tau_edges[u] {
            if let Some(&vi) = idx_of.get(v) {
                adj[ui].push((vi, meta.clone()));
            }
        }
    }

    // Tarjan's SCC over lock-holding tau subgraph.
    struct State {
        index: usize,
        indices: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        sccs: Vec<Vec<usize>>,
    }
    fn strongconnect(v: usize, adj: &[Vec<(usize, EdgeMeta)>], st: &mut State) {
        st.indices[v] = Some(st.index);
        st.lowlink[v] = st.index;
        st.index += 1;
        st.stack.push(v);
        st.on_stack[v] = true;
        for (w, _) in &adj[v] {
            if st.indices[*w].is_none() {
                strongconnect(*w, adj, st);
                st.lowlink[v] = st.lowlink[v].min(st.lowlink[*w]);
            } else if st.on_stack[*w] {
                st.lowlink[v] = st.lowlink[v].min(st.indices[*w].unwrap());
            }
        }
        if st.lowlink[v] == st.indices[v].unwrap() {
            let mut scc = Vec::new();
            loop {
                let w = st.stack.pop().unwrap();
                st.on_stack[w] = false;
                scc.push(w);
                if w == v {
                    break;
                }
            }
            st.sccs.push(scc);
        }
    }

    let mut st = State {
        index: 0,
        indices: vec![None; n],
        lowlink: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    for v in 0..n {
        if st.indices[v].is_none() {
            strongconnect(v, &adj, &mut st);
        }
    }

    for scc in st.sccs {
        let scc_set: HashSet<usize> = scc.iter().copied().collect();
        let is_cycle = scc.len() >= 2
            || (scc.len() == 1 && adj[scc[0]].iter().any(|(w, _)| *w == scc[0]));
        if is_cycle {
            // Prefer an edge in the cycle carrying a hole_id or span.
            let mut chosen_meta = EdgeMeta {
                span: None,
                hole_id: None,
            };
            for &ui in &scc {
                for (vi, meta) in &adj[ui] {
                    if scc_set.contains(vi) {
                        if meta.hole_id.is_some() {
                            return Some((nodes[ui], meta.clone()));
                        }
                        if chosen_meta.span.is_none() && meta.span.is_some() {
                            chosen_meta = meta.clone();
                        }
                    }
                }
            }
            return Some((nodes[scc[0]], chosen_meta));
        }
    }

    None
}

// ──────────────────── Preserved Goals & Non-Triviality ────────────────────

fn collect_preserved_functions(pred: &PredicateSpec, out: &mut BTreeSet<String>) {
    match pred {
        PredicateSpec::FunctionCompleted { function }
        | PredicateSpec::FunctionCompletedAtLeast { function, .. } => {
            out.insert(function.clone());
        }
        PredicateSpec::And { predicates } | PredicateSpec::Or { predicates } => {
            for p in predicates {
                collect_preserved_functions(p, out);
            }
        }
        PredicateSpec::Not { predicate } => {
            collect_preserved_functions(predicate, out);
        }
        _ => {}
    }
}

#[cfg(test)]
fn completed_entry_matches(required: &str, candidate: &str) -> bool {
    completed_entry_matches_ext(required, candidate, "")
}

fn completed_entry_matches_ext(required: &str, candidate: &str, crate_name: &str) -> bool {
    if candidate == required {
        return true;
    }
    let req_parts: Vec<&str> = required.split("::").filter(|s| !s.is_empty()).collect();
    if req_parts.len() >= 2 {
        let mod_part = req_parts[req_parts.len() - 2];
        let fn_part = req_parts[req_parts.len() - 1];
        let cf_fn = format!("cf_{}", sanitize_ident(fn_part));
        let qualified = format!("{mod_part}::{fn_part}");
        let qualified_cf = format!("{mod_part}::{cf_fn}");
        if candidate == qualified
            || candidate == qualified_cf
            || candidate.ends_with(&format!("::{qualified}"))
            || candidate.ends_with(&format!("::{qualified_cf}"))
        {
            return true;
        }
        if mod_part == "main" {
            let cand_parts: Vec<&str> = candidate.split("::").filter(|s| !s.is_empty()).collect();
            if cand_parts.len() == 1 && (cand_parts[0] == fn_part || cand_parts[0] == cf_fn) {
                return true;
            }
            if cand_parts.len() == 2
                && (cand_parts[0] == "main"
                    || cand_parts[0] == "cir_generated"
                    || (!crate_name.is_empty() && cand_parts[0] == crate_name))
                && (cand_parts[1] == fn_part || cand_parts[1] == cf_fn)
            {
                return true;
            }
        }
        return false;
    }
    let cf_short = format!("cf_{}", sanitize_ident(required));
    candidate == required
        || candidate == cf_short
        || candidate.ends_with(&format!("::{required}"))
        || candidate.ends_with(&format!("::{cf_short}"))
}

fn predicate_uses_completed_functions(pred: &PredicateSpec) -> bool {
    match pred {
        PredicateSpec::FunctionCompleted { .. }
        | PredicateSpec::FunctionCompletedAtLeast { .. } => true,
        PredicateSpec::And { predicates } | PredicateSpec::Or { predicates } => {
            predicates.iter().any(predicate_uses_completed_functions)
        }
        PredicateSpec::Not { predicate } => predicate_uses_completed_functions(predicate),
        _ => false,
    }
}

fn is_positive_single_fn_or_disjunction(pred: &PredicateSpec) -> bool {
    match pred {
        PredicateSpec::FunctionCompleted { .. } => true,
        PredicateSpec::FunctionCompletedAtLeast { n, .. } => *n <= 1,
        PredicateSpec::Or { predicates } => {
            !predicates.is_empty() && predicates.iter().all(is_positive_single_fn_or_disjunction)
        }
        _ => false,
    }
}

fn push_unique_warning(warnings: &mut Vec<String>, msg: impl Into<String>) {
    let m = msg.into();
    if !warnings.contains(&m) {
        warnings.push(m);
    }
}

fn canonical_lock_set(locks: &[String], canon: &ResourceCanonicalizer) -> BTreeSet<String> {
    locks
        .iter()
        .map(|l| canon.canonicalize(l))
        .filter(|l| !l.is_empty())
        .collect()
}

#[derive(Debug, Clone, Default)]
struct StateLockAttribution {
    instance_holders: Option<Vec<ImplLockHolder>>,
    fn_upper_bounds: Option<BTreeMap<String, BTreeSet<String>>>,
}

impl StateLockAttribution {
    fn none() -> Self {
        Self {
            instance_holders: None,
            fn_upper_bounds: None,
        }
    }
}

/// Resolve per-state per-instance lock attribution (`instance_holders`) ONLY when explicitly
/// provided (`lock_holders` with valid IDs) or certified by `single_instance_functions`.
/// Separately compute sound per-function lock-set upper bounds (`fn_upper_bounds`) when
/// transitions are completely attributed by `fn_def_path` without conflicts.
fn resolve_state_lock_holders(
    impl_net: &ImplNet,
    canon: &ResourceCanonicalizer,
) -> Vec<StateLockAttribution> {
    let n = impl_net.states.len();
    if n == 0 {
        return Vec::new();
    }
    if impl_net.lock_attribution_complete == Some(false) {
        return vec![StateLockAttribution::none(); n];
    }

    let is_certified_single = |fn_name: &str| -> bool {
        impl_net
            .single_instance_functions
            .iter()
            .any(|sf| completed_entry_matches_ext(fn_name, sf, &impl_net.crate_name))
    };

    let mut inferred_upper: Vec<Option<BTreeMap<String, BTreeSet<String>>>> = vec![None; n];
    let state_idx_by_id: HashMap<usize, usize> = impl_net
        .states
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let trans_by_id: HashMap<usize, &ImplTransition> =
        impl_net.transitions.iter().map(|t| (t.id, t)).collect();

    if let Some(init_idx) = impl_net.states.iter().position(|s| s.initial) {
        let mut adj: Vec<Vec<(usize, Option<&ImplTransition>)>> = vec![Vec::new(); n];
        for e in &impl_net.edges {
            if let (Some(&u), Some(&v)) = (state_idx_by_id.get(&e.from), state_idx_by_id.get(&e.to)) {
                adj[u].push((v, trans_by_id.get(&e.transition).copied()));
            }
        }
        type HolderState = BTreeMap<String, BTreeMap<String, usize>>;
        let mut visited: Vec<Option<HolderState>> = vec![None; n];
        let mut invalid_states = vec![false; n];
        let mut queue = VecDeque::new();
        visited[init_idx] = Some(BTreeMap::new());
        queue.push_back(init_idx);

        while let Some(u) = queue.pop_front() {
            let cur_invalid = invalid_states[u];
            let Some(cur_map) = visited[u].clone() else {
                continue;
            };
            for &(v, opt_tr) in &adj[u] {
                let mut next_invalid = cur_invalid;
                let mut next_map = cur_map.clone();
                if !next_invalid
                    && let Some(tr) = opt_tr
                {
                    let is_acq = matches!(
                        tr.op.as_str(),
                        "mutex_lock" | "rwlock_read_lock" | "rwlock_write_lock"
                    );
                    let is_rel = matches!(
                        tr.op.as_str(),
                        "mutex_unlock" | "rwlock_read_unlock" | "rwlock_write_unlock"
                    );
                    if is_acq || is_rel {
                        let fn_name = tr
                            .fn_def_path
                            .as_deref()
                            .map(str::trim)
                            .unwrap_or("");
                        let res_raw = tr.resource.as_deref().map(str::trim).unwrap_or("");
                        let res_canon = if res_raw.is_empty() {
                            String::new()
                        } else {
                            canon.canonicalize(res_raw)
                        };
                        if fn_name.is_empty() || res_canon.is_empty() {
                            next_invalid = true;
                        } else if is_acq {
                            *next_map
                                .entry(fn_name.to_string())
                                .or_default()
                                .entry(res_canon)
                                .or_insert(0) += 1;
                        } else {
                            let mut removed = false;
                            if let Some(rmap) = next_map.get_mut(fn_name) {
                                if let Some(cnt) = rmap.get_mut(&res_canon)
                                    && *cnt > 0
                                {
                                    *cnt -= 1;
                                    removed = true;
                                    if *cnt == 0 {
                                        rmap.remove(&res_canon);
                                    }
                                }
                                if rmap.is_empty() {
                                    next_map.remove(fn_name);
                                }
                            }
                            if !removed {
                                next_invalid = true;
                            }
                        }
                    }
                }
                match &visited[v] {
                    None => {
                        visited[v] = Some(next_map);
                        invalid_states[v] = next_invalid;
                        queue.push_back(v);
                    }
                    Some(existing) => {
                        if next_invalid || *existing != next_map {
                            invalid_states[v] = true;
                        }
                    }
                }
            }
        }

        for (i, st) in impl_net.states.iter().enumerate() {
            if invalid_states[i] {
                continue;
            }
            let Some(hmap) = visited[i].as_ref() else {
                continue;
            };
            let mut ub: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut inferred_set: BTreeSet<String> = BTreeSet::new();
            for (func, rmap) in hmap {
                let held: BTreeSet<String> = rmap.keys().cloned().collect();
                for r in &held {
                    inferred_set.insert(r.clone());
                }
                if !held.is_empty() {
                    ub.insert(func.clone(), held);
                }
            }
            if let Some(global) = st.held_locks.as_ref() {
                if canonical_lock_set(global, canon) != inferred_set {
                    continue;
                }
            }
            inferred_upper[i] = Some(ub);
        }
    }

    (0..n)
        .map(|i| {
            let st = &impl_net.states[i];
            if let Some(explicit) = st.lock_holders.as_ref() {
                if let Some(global) = st.held_locks.as_ref() {
                    let mut exp_set = BTreeSet::new();
                    for h in explicit {
                        exp_set.extend(canonical_lock_set(&h.held_locks, canon));
                    }
                    if exp_set != canonical_lock_set(global, canon) {
                        return StateLockAttribution::none();
                    }
                }
                let valid_ids = explicit.iter().all(|h| {
                    h.instance_id
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|id| !id.is_empty())
                        || is_certified_single(&h.function)
                });
                let mut ub: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
                for h in explicit {
                    ub.entry(h.function.clone())
                        .or_default()
                        .extend(canonical_lock_set(&h.held_locks, canon));
                }
                StateLockAttribution {
                    instance_holders: valid_ids.then(|| explicit.clone()),
                    fn_upper_bounds: Some(ub),
                }
            } else if st.held_locks.is_some() {
                let Some(ub) = inferred_upper[i].clone() else {
                    return StateLockAttribution::none();
                };
                // Never synthesize instance IDs from function names unless every lock-holding
                // function in this state is explicitly certified single-instance.
                let can_certify = ub.is_empty() || ub.keys().all(|f| is_certified_single(f));
                let holders = if can_certify {
                    Some(
                        ub.iter()
                            .map(|(func, locks)| ImplLockHolder {
                                instance_id: Some(format!("single:{func}")),
                                function: func.clone(),
                                held_locks: locks.iter().cloned().collect(),
                            })
                            .collect(),
                    )
                } else {
                    None
                };
                StateLockAttribution {
                    instance_holders: holders,
                    fn_upper_bounds: Some(ub),
                }
            } else {
                StateLockAttribution::none()
            }
        })
        .collect()
}

fn state_global_held_locks(
    st: &ImplState,
    holders: Option<&[ImplLockHolder]>,
) -> Option<Vec<String>> {
    if let Some(hl) = st.held_locks.as_ref() {
        return Some(hl.clone());
    }
    holders.map(|hs| {
        hs.iter()
            .flat_map(|h| h.held_locks.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    })
}

fn eval_preserved_predicate_on_state(
    pred: &PredicateSpec,
    completed: &[String],
    completed_counts: &BTreeMap<String, usize>,
    held_locks: Option<&[String]>,
    lock_holders: Option<&[ImplLockHolder]>,
    fn_upper_bounds: Option<&BTreeMap<String, BTreeSet<String>>>,
    crate_name: &str,
    canon: &ResourceCanonicalizer,
    module_scope: Option<&ModuleScope>,
    warnings: &mut Vec<String>,
) -> Option<bool> {
    match pred {
        PredicateSpec::True => Some(true),
        PredicateSpec::False => Some(false),
        PredicateSpec::FunctionCompleted { function } => {
            if let Some(scope) = module_scope
                && !scope.fn_in_scope(function)
            {
                return Some(true);
            }
            let in_vec = completed
                .iter()
                .any(|c| completed_entry_matches_ext(function, c, crate_name));
            let in_counts = completed_counts
                .iter()
                .any(|(c, &cnt)| cnt > 0 && completed_entry_matches_ext(function, c, crate_name));
            Some(in_vec || in_counts)
        }
        PredicateSpec::FunctionCompletedAtLeast { function, n } => {
            if *n == 0 {
                return Some(true);
            }
            if let Some(scope) = module_scope
                && !scope.fn_in_scope(function)
            {
                return Some(true);
            }
            if !completed_counts.is_empty() {
                let total: usize = completed_counts
                    .iter()
                    .filter(|(c, _)| completed_entry_matches_ext(function, c, crate_name))
                    .map(|(_, &cnt)| cnt)
                    .sum();
                return Some(total >= *n);
            }
            let total_entries = completed
                .iter()
                .filter(|c| completed_entry_matches_ext(function, c, crate_name))
                .count();
            if total_entries >= *n {
                Some(true)
            } else if total_entries == 0 {
                Some(false)
            } else {
                push_unique_warning(
                    warnings,
                    format!(
                        "FunctionCompletedAtLeast(n={n}) for '{function}' cannot be verified from deduplicated completed_functions without completed_function_counts"
                    ),
                );
                None
            }
        }
        PredicateSpec::MutexHeld { resource } => {
            let Some(held) = held_locks else {
                push_unique_warning(
                    warnings,
                    format!(
                        "state omitted held_locks/lock_holders evidence; cannot check mutex_held('{resource}')"
                    ),
                );
                return None;
            };
            let target = canon.canonicalize(resource);
            Some(held.iter().any(|h| canon.canonicalize(h) == target))
        }
        PredicateSpec::MutexFree { resource } => {
            let Some(held) = held_locks else {
                push_unique_warning(
                    warnings,
                    format!(
                        "state omitted held_locks/lock_holders evidence; cannot check mutex_free('{resource}')"
                    ),
                );
                return None;
            };
            let target = canon.canonicalize(resource);
            Some(!held.iter().any(|h| canon.canonicalize(h) == target))
        }
        PredicateSpec::HoldsAll { function, resources } => {
            if let Some(scope) = module_scope
                && !scope.fn_in_scope(function)
            {
                return Some(true);
            }
            let Some(held) = held_locks else {
                push_unique_warning(
                    warnings,
                    format!(
                        "state omitted held_locks/lock_holders evidence; cannot check holds_all('{function}')"
                    ),
                );
                return None;
            };
            let global_canon: BTreeSet<String> = canonical_lock_set(held, canon);
            let req_canon: Vec<String> = resources.iter().map(|r| canon.canonicalize(r)).collect();
            if !req_canon.iter().all(|req| global_canon.contains(req)) {
                return Some(false);
            }
            if let Some(holders) = lock_holders {
                let matched = holders.iter().any(|holder| {
                    completed_entry_matches_ext(function, &holder.function, crate_name)
                        && {
                            let inst_canon = canonical_lock_set(&holder.held_locks, canon);
                            req_canon.iter().all(|req| inst_canon.contains(req))
                        }
                });
                return Some(matched);
            }
            // Sound upper-bound refutation when function union across all instances misses at least one lock.
            if let Some(ub) = fn_upper_bounds {
                let mut agg = BTreeSet::new();
                for (fn_path, locks) in ub {
                    if completed_entry_matches_ext(function, fn_path, crate_name) {
                        agg.extend(locks.iter().cloned());
                    }
                }
                if !req_canon.iter().all(|req| agg.contains(req)) {
                    return Some(false);
                }
            }
            push_unique_warning(
                warnings,
                format!(
                    "cannot attribute global held_locks to single instance of '{function}' without per-instance lock_holders or single-instance proof"
                ),
            );
            None
        }
        PredicateSpec::NeverHoldsAll { function, resources } => {
            if let Some(scope) = module_scope
                && !scope.fn_in_scope(function)
            {
                return Some(true);
            }
            let Some(held) = held_locks else {
                push_unique_warning(
                    warnings,
                    format!(
                        "state omitted held_locks/lock_holders evidence; cannot check never_holds_all('{function}')"
                    ),
                );
                return None;
            };
            let global_canon: BTreeSet<String> = canonical_lock_set(held, canon);
            let req_canon: Vec<String> = resources.iter().map(|r| canon.canonicalize(r)).collect();
            if !req_canon.iter().all(|req| global_canon.contains(req)) {
                return Some(true);
            }
            if let Some(holders) = lock_holders {
                let any_inst_holds_all = holders.iter().any(|holder| {
                    completed_entry_matches_ext(function, &holder.function, crate_name)
                        && {
                            let inst_canon = canonical_lock_set(&holder.held_locks, canon);
                            req_canon.iter().all(|req| inst_canon.contains(req))
                        }
                });
                return Some(!any_inst_holds_all);
            }
            // Sound upper-bound proof when aggregate function locks miss at least one required lock.
            if let Some(ub) = fn_upper_bounds {
                let mut agg = BTreeSet::new();
                for (fn_path, locks) in ub {
                    if completed_entry_matches_ext(function, fn_path, crate_name) {
                        agg.extend(locks.iter().cloned());
                    }
                }
                if !req_canon.iter().all(|req| agg.contains(req)) {
                    return Some(true);
                }
            }
            push_unique_warning(
                warnings,
                format!(
                    "cannot rule out single-instance holds_all for '{function}' without per-instance lock_holders or single-instance proof"
                ),
            );
            None
        }
        PredicateSpec::And { predicates } => {
            let mut saw_unknown = false;
            for p in predicates {
                match eval_preserved_predicate_on_state(
                    p,
                    completed,
                    completed_counts,
                    held_locks,
                    lock_holders,
                    fn_upper_bounds,
                    crate_name,
                    canon,
                    module_scope,
                    warnings,
                ) {
                    Some(false) => return Some(false),
                    None => saw_unknown = true,
                    Some(true) => {}
                }
            }
            if saw_unknown {
                None
            } else {
                Some(true)
            }
        }
        PredicateSpec::Or { predicates } => {
            let mut saw_unknown = false;
            for p in predicates {
                match eval_preserved_predicate_on_state(
                    p,
                    completed,
                    completed_counts,
                    held_locks,
                    lock_holders,
                    fn_upper_bounds,
                    crate_name,
                    canon,
                    module_scope,
                    warnings,
                ) {
                    Some(true) => return Some(true),
                    None => saw_unknown = true,
                    Some(false) => {}
                }
            }
            if saw_unknown {
                None
            } else {
                Some(false)
            }
        }
        PredicateSpec::Not { predicate } => eval_preserved_predicate_on_state(
            predicate,
            completed,
            completed_counts,
            held_locks,
            lock_holders,
            fn_upper_bounds,
            crate_name,
            canon,
            module_scope,
            warnings,
        )
        .map(|b| !b),
        other => {
            push_unique_warning(
                warnings,
                format!("preserved predicate kind '{other:?}' cannot be evaluated on sync-only ImplNet"),
            );
            None
        }
    }
}

fn predicate_supported_on_impl(pred: &PredicateSpec) -> bool {
    match pred {
        PredicateSpec::True
        | PredicateSpec::False
        | PredicateSpec::FunctionCompleted { .. }
        | PredicateSpec::FunctionCompletedAtLeast { .. }
        | PredicateSpec::MutexFree { .. }
        | PredicateSpec::MutexHeld { .. }
        | PredicateSpec::HoldsAll { .. }
        | PredicateSpec::NeverHoldsAll { .. } => true,
        PredicateSpec::Not { predicate } => predicate_supported_on_impl(predicate),
        PredicateSpec::And { predicates } | PredicateSpec::Or { predicates } => {
            predicates.iter().all(predicate_supported_on_impl)
        }
        _ => false,
    }
}

fn norm_impl_op(op: &str) -> &str {
    match op {
        "rwlock_read_lock" => "rwlock_read",
        "rwlock_write_lock" => "rwlock_write",
        "rwlock_read_unlock" | "rwlock_write_unlock" => "rwlock_unlock",
        other => other,
    }
}

fn action_step_supported_on_impl(step: &ActionStepSpec) -> bool {
    matches!(
        step.op.trim().to_ascii_lowercase().as_str(),
        "mutex_lock"
            | "mutex_unlock"
            | "rwlock_read"
            | "rwlock_write"
            | "rwlock_unlock"
            | "channel_send"
            | "channel_recv"
            | "condvar_wait"
            | "condvar_notify"
            | "condvar_notify_all"
            | "function_completed"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Seen3 {
    No = 0,
    Maybe = 1,
    Yes = 2,
}

impl Seen3 {
    fn from_opt(v: Option<bool>) -> Self {
        match v {
            Some(true) => Seen3::Yes,
            None => Seen3::Maybe,
            Some(false) => Seen3::No,
        }
    }

    fn join(self, other: Self) -> Self {
        if (other as u8) > (self as u8) {
            other
        } else {
            self
        }
    }
}

fn collect_completion_caps_from_pred(pred: &PredicateSpec, out: &mut BTreeMap<String, usize>) {
    match pred {
        PredicateSpec::FunctionCompleted { function } => {
            let e = out.entry(function.clone()).or_insert(0);
            *e = (*e).max(1);
        }
        PredicateSpec::FunctionCompletedAtLeast { function, n } => {
            let e = out.entry(function.clone()).or_insert(0);
            *e = (*e).max(*n);
        }
        PredicateSpec::And { predicates } | PredicateSpec::Or { predicates } => {
            for p in predicates {
                collect_completion_caps_from_pred(p, out);
            }
        }
        PredicateSpec::Not { predicate } => collect_completion_caps_from_pred(predicate, out),
        _ => {}
    }
}

fn collect_contract_completion_caps(contract: &ContractSpec) -> Vec<(String, usize)> {
    let mut map = BTreeMap::new();
    for p in &contract.preserved {
        match p {
            PreservedSpec::Reachable { goal, .. } => collect_completion_caps_from_pred(goal, &mut map),
            PreservedSpec::Always { invariant, .. } => collect_completion_caps_from_pred(invariant, &mut map),
        }
    }
    for prop in &contract.properties {
        match prop {
            PropertySpec::Safety { invariant, .. } => collect_completion_caps_from_pred(invariant, &mut map),
            PropertySpec::Unreachable { bad, .. } => collect_completion_caps_from_pred(bad, &mut map),
            PropertySpec::Reachability { goal, .. }
            | PropertySpec::AlwaysReachable { goal, .. } => collect_completion_caps_from_pred(goal, &mut map),
            PropertySpec::BeforeCompletion { witness, completion, function, .. } => {
                collect_completion_caps_from_pred(witness, &mut map);
                if let Some(c) = completion {
                    collect_completion_caps_from_pred(c, &mut map);
                } else if let Some(f) = function.as_ref().filter(|s| !s.trim().is_empty()) {
                    let e = map.entry(f.clone()).or_insert(0);
                    *e = (*e).max(1);
                }
            }
            PropertySpec::ActionSequence { completion, .. } => {
                if let Some(c) = completion {
                    collect_completion_caps_from_pred(c, &mut map);
                }
            }
            _ => {}
        }
    }
    map.into_iter().filter(|(_, cap)| *cap > 0).collect()
}

fn state_has_end_marker(st: &ImplState, target_fn: &str, crate_name: &str) -> bool {
    st.at_end_functions
        .iter()
        .chain(st.completed_functions.iter())
        .any(|c| completed_entry_matches_ext(target_fn, c, crate_name))
        || st
            .completed_function_counts
            .iter()
            .any(|(c, &cnt)| cnt > 0 && completed_entry_matches_ext(target_fn, c, crate_name))
}

fn format_path_ids(ids: &[usize], limit: usize) -> String {
    if ids.len() <= limit {
        format!("{ids:?}")
    } else {
        let head: Vec<String> = ids.iter().take(limit - 2).map(|x| x.to_string()).collect();
        let last = ids.last().copied().unwrap_or(0);
        format!("[{}, ..., {last}] (len={})", head.join(", "), ids.len())
    }
}

fn reconstruct_raw_path(parent: &[Option<usize>], target: usize, raw_of: impl Fn(usize) -> usize) -> Vec<usize> {
    let mut rev = Vec::new();
    let mut cur = target;
    let mut guard = 0usize;
    loop {
        rev.push(raw_of(cur));
        match parent.get(cur).copied().flatten() {
            Some(p) if guard <= parent.len() => {
                cur = p;
                guard += 1;
            }
            _ => break,
        }
    }
    rev.reverse();
    rev
}

struct ImplCompletionProduct {
    nodes: Vec<(usize, Vec<usize>)>,
    adj: Vec<Vec<(usize, Option<usize>)>>, // (next_prod_idx, raw_transition_id)
    parent: Vec<Option<usize>>,
    tracked: Vec<(String, usize)>,
    use_transition_returns: bool,
    accumulate_history: bool,
    has_completion_observability: bool,
}

impl ImplCompletionProduct {
    fn build(
        impl_net: &ImplNet,
        impl_adj: &[Vec<(usize, Option<&ImplTransition>)>],
        init_state_idx: Option<usize>,
        tracked: Vec<(String, usize)>,
    ) -> Self {
        let has_ret_transitions = impl_net.completion_semantics.is_some()
            || impl_net.transitions.iter().any(|t| {
                !t.completes_functions.is_empty()
                    || matches!(t.op.as_str(), "function_return" | "return")
            });
        let has_at_end_markers = impl_net.states.iter().any(|s| !s.at_end_functions.is_empty());
        // Legacy ImplNet snapshots that provide only per-state `completed_functions` (with no
        // `completion_semantics`, no return transitions, and no `at_end_functions`) represent
        // explicit per-state completion sets; do NOT union across states in that legacy mode.
        let accumulate_history = has_ret_transitions || has_at_end_markers;
        let has_state_obs = impl_net.states.iter().any(|s| {
            !s.at_end_functions.is_empty()
                || !s.completed_functions.is_empty()
                || !s.completed_function_counts.is_empty()
        });
        let has_completion_observability = impl_net.completion_observable != Some(false)
            && (impl_net.completion_semantics.is_some()
                || !impl_net.tracked_functions.is_empty()
                || has_ret_transitions
                || has_state_obs
                || !impl_net.completed_functions.is_empty());

        let Some(init_i) = init_state_idx else {
            return Self {
                nodes: Vec::new(),
                adj: Vec::new(),
                parent: Vec::new(),
                tracked,
                use_transition_returns: has_ret_transitions,
                accumulate_history,
                has_completion_observability,
            };
        };

        let k = tracked.len();
        let init_st = &impl_net.states[init_i];
        let mut init_counts = vec![0usize; k];
        if accumulate_history {
            for (idx, (fn_name, cap)) in tracked.iter().enumerate() {
                let sum_cnt: usize = init_st
                    .completed_function_counts
                    .iter()
                    .filter(|(c, _)| completed_entry_matches_ext(fn_name, c, &impl_net.crate_name))
                    .map(|(_, &v)| v)
                    .sum();
                if sum_cnt > 0 {
                    init_counts[idx] = sum_cnt.min(*cap);
                } else if state_has_end_marker(init_st, fn_name, &impl_net.crate_name) {
                    init_counts[idx] = 1usize.min(*cap);
                }
            }
        }

        let mut id_of: HashMap<(usize, Vec<usize>), usize> = HashMap::new();
        let mut nodes: Vec<(usize, Vec<usize>)> = vec![(init_i, init_counts.clone())];
        let mut adj: Vec<Vec<(usize, Option<usize>)>> = vec![Vec::new()];
        let mut parent: Vec<Option<usize>> = vec![None];
        id_of.insert((init_i, init_counts), 0);
        let mut queue = VecDeque::new();
        queue.push_back(0usize);

        while let Some(pid) = queue.pop_front() {
            let (u, cur_counts) = nodes[pid].clone();
            let u_st = &impl_net.states[u];
            for &(v, opt_tr) in &impl_adj[u] {
                let v_st = &impl_net.states[v];
                let mut next_counts = if accumulate_history { cur_counts.clone() } else { vec![0usize; k] };
                if accumulate_history {
                    for (idx, (fn_name, cap)) in tracked.iter().enumerate() {
                        if has_ret_transitions {
                            let mut delta = 0usize;
                            if let Some(tr) = opt_tr {
                                if !tr.completes_functions.is_empty() {
                                    delta = tr
                                        .completes_functions
                                        .iter()
                                        .filter(|cf| completed_entry_matches_ext(fn_name, cf, &impl_net.crate_name))
                                        .count();
                                } else if matches!(tr.op.as_str(), "function_return" | "return")
                                    && tr.fn_def_path.as_deref().is_some_and(|fp| {
                                        completed_entry_matches_ext(fn_name, fp, &impl_net.crate_name)
                                    })
                                {
                                    delta = 1;
                                }
                            }
                            if delta > 0 {
                                next_counts[idx] = (next_counts[idx] + delta).min(*cap);
                            }
                        } else if !v_st.completed_function_counts.is_empty() {
                            let v_cnt: usize = v_st
                                .completed_function_counts
                                .iter()
                                .filter(|(c, _)| completed_entry_matches_ext(fn_name, c, &impl_net.crate_name))
                                .map(|(_, &cnt)| cnt)
                                .sum();
                            next_counts[idx] = next_counts[idx].max(v_cnt).min(*cap);
                        } else {
                            let u_at = state_has_end_marker(u_st, fn_name, &impl_net.crate_name);
                            let v_at = state_has_end_marker(v_st, fn_name, &impl_net.crate_name);
                            if !u_at && v_at {
                                next_counts[idx] = (next_counts[idx] + 1).min(*cap);
                            }
                        }
                    }
                }
                let key = (v, next_counts.clone());
                let next_pid = if let Some(&ex) = id_of.get(&key) {
                    ex
                } else {
                    let nid = nodes.len();
                    nodes.push((v, next_counts));
                    adj.push(Vec::new());
                    parent.push(Some(pid));
                    id_of.insert(key, nid);
                    queue.push_back(nid);
                    nid
                };
                adj[pid].push((next_pid, opt_tr.map(|t| t.id)));
            }
        }

        Self {
            nodes,
            adj,
            parent,
            tracked,
            use_transition_returns: has_ret_transitions,
            accumulate_history,
            has_completion_observability,
        }
    }

    fn synthesized_completion(&self, st: &ImplState, counts: &[usize]) -> (Vec<String>, BTreeMap<String, usize>) {
        if !self.accumulate_history {
            return (st.completed_functions.clone(), st.completed_function_counts.clone());
        }
        let mut comp_vec = Vec::new();
        let mut comp_counts = BTreeMap::new();
        for (idx, (fn_name, cap)) in self.tracked.iter().enumerate() {
            let cnt = counts.get(idx).copied().unwrap_or(0);
            if cnt > 0 {
                comp_vec.push(fn_name.clone());
            }
            let exact_enough = self.use_transition_returns
                || !st.completed_function_counts.is_empty()
                || *cap <= 1
                || cnt >= *cap;
            if exact_enough {
                comp_counts.insert(fn_name.clone(), cnt);
            }
        }
        (comp_vec, comp_counts)
    }
}

#[allow(clippy::too_many_arguments)]
fn check_preserved_goals_and_obligations(
    impl_lts: &Lts,
    spec_lts: &Lts,
    impl_net: &ImplNet,
    canon: &ResourceCanonicalizer,
    contract: Option<&ContractSpec>,
    module_scope: Option<&ModuleScope>,
    deadlock_free: bool,
    any_truncated: bool,
    warnings: &mut Vec<String>,
) -> (Vec<RefinementViolation>, bool, Vec<RefinementObligationResult>, bool) {
    let mut violations = Vec::new();
    let mut saw_unknown = false;
    let mut obligations: Vec<RefinementObligationResult> = Vec::new();
    let mut prop_unknown = false;

    if let Some(c) = contract {
        let impl_reach = reachable_states_with_trace(impl_lts);
        let state_attrs = resolve_state_lock_holders(impl_net, canon);
        let reachable_states: Vec<(usize, &ImplState)> = if impl_net.states.is_empty() {
            Vec::new()
        } else {
            impl_net
                .states
                .iter()
                .enumerate()
                .filter(|(idx, _)| impl_reach.contains_key(idx))
                .collect()
        };

        let state_idx_by_id: HashMap<usize, usize> = impl_net
            .states
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id, i))
            .collect();
        let trans_by_id: HashMap<usize, &ImplTransition> =
            impl_net.transitions.iter().map(|t| (t.id, t)).collect();
        let mut impl_adj: Vec<Vec<(usize, Option<&ImplTransition>)>> = vec![Vec::new(); impl_net.states.len()];
        for e in &impl_net.edges {
            if let (Some(&u), Some(&v)) = (state_idx_by_id.get(&e.from), state_idx_by_id.get(&e.to)) {
                impl_adj[u].push((v, trans_by_id.get(&e.transition).copied()));
            }
        }
        let init_state_idx = impl_net.states.iter().position(|s| s.initial);

        let tracked_caps = collect_contract_completion_caps(c);
        let prod = ImplCompletionProduct::build(impl_net, &impl_adj, init_state_idx, tracked_caps);
        let has_per_state_completed = prod.has_completion_observability
            && (prod.use_transition_returns
                || !impl_net.tracked_functions.is_empty()
                || reachable_states.iter().any(|(_, s)| {
                    !s.at_end_functions.is_empty()
                        || !s.completed_functions.is_empty()
                        || !s.completed_function_counts.is_empty()
                }));
        if !has_per_state_completed && !c.preserved.is_empty() {
            push_unique_warning(
                warnings,
                "impl_net omitted per-state completed_functions or return transitions; global summary only valid for positive single/disjunctive function reachability",
            );
        }
        if !prod.has_completion_observability {
            push_unique_warning(
                warnings,
                "impl_net lacks function completion observability (no return transitions, tracked_functions, or end-place markers)",
            );
        }

        let eval_at_prod = |pred: &PredicateSpec, pidx: usize, warns: &mut Vec<String>| -> Option<bool> {
            let (st_idx, counts) = prod.nodes.get(pidx)?;
            let st = &impl_net.states[*st_idx];
            if predicate_uses_completed_functions(pred) && !prod.has_completion_observability {
                return None;
            }
            let (synth_comp, synth_counts) = prod.synthesized_completion(st, counts);
            let attr = state_attrs.get(*st_idx);
            let st_holders = attr.and_then(|a| a.instance_holders.as_deref());
            let st_ub = attr.and_then(|a| a.fn_upper_bounds.as_ref());
            let st_held = state_global_held_locks(st, st_holders);
            eval_preserved_predicate_on_state(
                pred,
                &synth_comp,
                &synth_counts,
                st_held.as_deref(),
                st_holders,
                st_ub,
                &impl_net.crate_name,
                canon,
                module_scope,
                warns,
            )
        };

        let eval_at_state = |pred: &PredicateSpec, st_idx: usize, st: &ImplState, warns: &mut Vec<String>| -> Option<bool> {
            let attr = state_attrs.get(st_idx);
            let st_holders = attr.and_then(|a| a.instance_holders.as_deref());
            let st_ub = attr.and_then(|a| a.fn_upper_bounds.as_ref());
            let st_held = state_global_held_locks(st, st_holders);
            eval_preserved_predicate_on_state(
                pred,
                &st.completed_functions,
                &st.completed_function_counts,
                st_held.as_deref(),
                st_holders,
                st_ub,
                &impl_net.crate_name,
                canon,
                module_scope,
                warns,
            )
        };

        let raw_id_of_prod = |pidx: usize| -> usize {
            prod.nodes
                .get(pidx)
                .map(|(si, _)| impl_net.states[*si].id)
                .unwrap_or(0)
        };

        let is_certified_single_fn = |fn_name: &str| -> bool {
            impl_net
                .single_instance_functions
                .iter()
                .any(|sf| completed_entry_matches_ext(fn_name, sf, &impl_net.crate_name))
        };

        for p in &c.preserved {
            match p {
                PreservedSpec::Reachable { id, description, goal, req } => {
                    let ob_id = id.clone().unwrap_or_else(|| description.clone());
                    let mut referenced = BTreeSet::new();
                    collect_preserved_functions(goal, &mut referenced);
                    if let Some(scope) = module_scope
                        && !referenced.is_empty()
                        && referenced.iter().all(|f| !scope.fn_in_scope(f))
                    {
                        obligations.push(RefinementObligationResult::simple(
                            ob_id,
                            "preserved_reachable",
                            "pass",
                            "impl",
                            !any_truncated,
                            req.clone(),
                            Some("impl:out_of_module_scope".into()),
                            "out of module filter scope",
                        ));
                        continue;
                    }
                    let supported = predicate_supported_on_impl(goal);
                    let needs_fn_state = predicate_uses_completed_functions(goal);
                    let mut witness_path: Vec<usize> = Vec::new();
                    let eval_res = if !supported {
                        None
                    } else if !prod.nodes.is_empty() && (!needs_fn_state || has_per_state_completed) {
                        let mut any_unknown = false;
                        let mut found_pidx = None;
                        for pidx in 0..prod.nodes.len() {
                            match eval_at_prod(goal, pidx, warnings) {
                                Some(true) => {
                                    found_pidx = Some(pidx);
                                    break;
                                }
                                None => any_unknown = true,
                                Some(false) => {}
                            }
                        }
                        if let Some(wp) = found_pidx {
                            witness_path = reconstruct_raw_path(&prod.parent, wp, raw_id_of_prod);
                            Some(true)
                        } else if any_unknown {
                            None
                        } else {
                            Some(false)
                        }
                    } else if !needs_fn_state {
                        let mut any_unknown = false;
                        let mut found_si = None;
                        for (st_idx, st) in &reachable_states {
                            match eval_at_state(goal, *st_idx, st, warnings) {
                                Some(true) => {
                                    found_si = Some(st.id);
                                    break;
                                }
                                None => any_unknown = true,
                                Some(false) => {}
                            }
                        }
                        if let Some(sid) = found_si {
                            witness_path = vec![sid];
                            Some(true)
                        } else if reachable_states.is_empty() || any_unknown {
                            None
                        } else {
                            Some(false)
                        }
                    } else if prod.has_completion_observability && is_positive_single_fn_or_disjunction(goal) {
                        let empty_counts = BTreeMap::new();
                        eval_preserved_predicate_on_state(
                            goal,
                            &impl_net.completed_functions,
                            &empty_counts,
                            None,
                            None,
                            None,
                            &impl_net.crate_name,
                            canon,
                            module_scope,
                            warnings,
                        )
                    } else {
                        push_unique_warning(
                            warnings,
                            format!(
                                "cannot verify compound/counted preserved goal '{description}' without completion observability"
                            ),
                        );
                        None
                    };
                    let (ob_status, ob_detail, ev_ref) = match eval_res {
                        Some(true) => {
                            let r = if witness_path.is_empty() {
                                "impl:global_completed_summary".to_string()
                            } else {
                                format!("impl:witness_path(states={})", format_path_ids(&witness_path, 12))
                            };
                            ("pass", format!("preserved reachable goal '{description}' witnessed in implementation net"), Some(r))
                        }
                        None if !supported => {
                            saw_unknown = true;
                            ("unsupported", format!("preserved goal '{description}' uses predicates not representable on sync ImplNet"), None)
                        }
                        None => {
                            saw_unknown = true;
                            ("unknown", format!("preserved reachable goal '{description}' inconclusive due to missing/ambiguous evidence"), Some("impl:inconclusive".into()))
                        }
                        Some(false) if any_truncated => {
                            saw_unknown = true;
                            push_unique_warning(
                                warnings,
                                format!(
                                    "preserved reachable goal '{description}' had no witness before truncation (reported unknown)"
                                ),
                            );
                            ("unknown", format!("preserved reachable goal '{description}' had no witness before truncation"), Some("impl:truncated".into()))
                        }
                        Some(false) => {
                            violations.push(RefinementViolation {
                                obligation: "O2_refinement".to_string(),
                                kind: "missing_preserved_goal".to_string(),
                                message: format!(
                                    "preserved reachable goal '{description}' failed across reachable implementation states"
                                ),
                                hole_id: None,
                                sid: None,
                                req_clauses: req.clone(),
                                rust_span: None,
                                witness_trace: Vec::new(),
                                expected_spec_ops: Vec::new(),
                            });
                            ("fail", format!("preserved reachable goal '{description}' failed across reachable implementation states"), Some(format!("impl:exhaustive_absence(product_states={})", prod.nodes.len())))
                        }
                    };
                    let mut ob = RefinementObligationResult::simple(
                        ob_id,
                        "preserved_reachable",
                        ob_status,
                        if supported { "impl" } else { "model_only" },
                        !any_truncated && ob_status != "unknown" && ob_status != "unsupported",
                        req.clone(),
                        ev_ref,
                        ob_detail,
                    );
                    ob.witness_states = witness_path;
                    ob.total_product_states = (!prod.nodes.is_empty()).then_some(prod.nodes.len());
                    obligations.push(ob);
                }
                PreservedSpec::Always { id, description, invariant, req } => {
                    let ob_id = id.clone().unwrap_or_else(|| description.clone());
                    let supported = predicate_supported_on_impl(invariant);
                    let needs_fn_state = predicate_uses_completed_functions(invariant);
                    let mut ce_path: Vec<usize> = Vec::new();
                    let eval_res = if !supported {
                        None
                    } else if !prod.nodes.is_empty() && (!needs_fn_state || has_per_state_completed) {
                        let mut res = Some(true);
                        for pidx in 0..prod.nodes.len() {
                            match eval_at_prod(invariant, pidx, warnings) {
                                Some(false) => {
                                    ce_path = reconstruct_raw_path(&prod.parent, pidx, raw_id_of_prod);
                                    res = Some(false);
                                    break;
                                }
                                None => res = None,
                                Some(true) => {}
                            }
                        }
                        res
                    } else if !needs_fn_state && !reachable_states.is_empty() {
                        let mut res = Some(true);
                        for (st_idx, st) in &reachable_states {
                            match eval_at_state(invariant, *st_idx, st, warnings) {
                                Some(false) => {
                                    ce_path = vec![st.id];
                                    res = Some(false);
                                    break;
                                }
                                None => res = None,
                                Some(true) => {}
                            }
                        }
                        res
                    } else {
                        push_unique_warning(
                            warnings,
                            format!(
                                "cannot verify preserved invariant '{description}' involving completion without completion observability"
                            ),
                        );
                        None
                    };
                    let (ob_status, ob_detail, ev_ref) = match eval_res {
                        Some(true) if !any_truncated => ("pass", format!("preserved invariant '{description}' held across all reachable states"), Some(format!("impl:invariant_all(product_states={})", prod.nodes.len()))),
                        Some(true) => {
                            saw_unknown = true;
                            ("unknown", format!("preserved invariant '{description}' held on explored fragment before truncation"), Some("impl:truncated".into()))
                        }
                        None if !supported => {
                            saw_unknown = true;
                            ("unsupported", format!("preserved invariant '{description}' uses predicates not representable on sync ImplNet"), None)
                        }
                        None => {
                            saw_unknown = true;
                            ("unknown", format!("preserved invariant '{description}' inconclusive due to missing/ambiguous evidence"), Some("impl:inconclusive".into()))
                        }
                        Some(false) => {
                            violations.push(RefinementViolation {
                                obligation: "O2_refinement".to_string(),
                                kind: "missing_preserved_goal".to_string(),
                                message: format!(
                                    "preserved invariant '{description}' failed in implementation net"
                                ),
                                hole_id: None,
                                sid: None,
                                req_clauses: req.clone(),
                                rust_span: None,
                                witness_trace: Vec::new(),
                                expected_spec_ops: Vec::new(),
                            });
                            ("fail", format!("preserved invariant '{description}' failed in implementation net"), Some(format!("impl:counterexample_path(states={})", format_path_ids(&ce_path, 12))))
                        }
                    };
                    let mut ob = RefinementObligationResult::simple(
                        ob_id,
                        "preserved_always",
                        ob_status,
                        if supported { "impl" } else { "model_only" },
                        !any_truncated && ob_status != "unknown" && ob_status != "unsupported",
                        req.clone(),
                        ev_ref,
                        ob_detail,
                    );
                    ob.counterexample_states = ce_path;
                    ob.total_product_states = (!prod.nodes.is_empty()).then_some(prod.nodes.len());
                    obligations.push(ob);
                }
            }
        }

        // Evaluate contract.properties directly on ImplNet / ImplCompletionProduct when supported.
        for prop in &c.properties {
            let ob = match prop {
                PropertySpec::DeadlockFree { id, req } => {
                    let st = if !deadlock_free {
                        "fail"
                    } else if any_truncated {
                        prop_unknown = true;
                        "unknown"
                    } else {
                        "pass"
                    };
                    let dl_states: Vec<usize> = impl_net
                        .states
                        .iter()
                        .filter(|s| s.deadlock)
                        .map(|s| s.id)
                        .collect();
                    let mut o = RefinementObligationResult::simple(
                        id.clone(),
                        "deadlock_free",
                        st,
                        "impl",
                        !any_truncated && st != "unknown",
                        req.clone(),
                        Some(if dl_states.is_empty() {
                            format!("impl:check_deadlock_free(states={})", reachable_states.len())
                        } else {
                            format!("impl:deadlock_states(states={})", format_path_ids(&dl_states, 10))
                        }),
                        match st {
                            "pass" => "no reachable deadlock state in implementation net",
                            "fail" => "implementation net contains reachable deadlock",
                            _ => "implementation net exploration truncated",
                        },
                    );
                    o.counterexample_states = dl_states;
                    o
                }
                PropertySpec::Safety { id, invariant, req } => {
                    evaluate_impl_invariant_prop(
                        id,
                        "safety",
                        invariant,
                        req,
                        &reachable_states,
                        &eval_at_state,
                        any_truncated,
                        has_per_state_completed,
                        &mut violations,
                        &mut prop_unknown,
                        warnings,
                    )
                }
                PropertySpec::Unreachable { id, bad, req } => {
                    let inv = PredicateSpec::Not {
                        predicate: Box::new(bad.clone()),
                    };
                    evaluate_impl_invariant_prop(
                        id,
                        "unreachable",
                        &inv,
                        req,
                        &reachable_states,
                        &eval_at_state,
                        any_truncated,
                        has_per_state_completed,
                        &mut violations,
                        &mut prop_unknown,
                        warnings,
                    )
                }
                PropertySpec::Reachability { id, goal, req } => {
                    if !predicate_supported_on_impl(goal) {
                        RefinementObligationResult::simple(
                            id.clone(),
                            "reachability",
                            "unsupported",
                            "model_only",
                            false,
                            req.clone(),
                            None,
                            "predicate relies on data/channel state not modeled in sync ImplNet",
                        )
                    } else if predicate_uses_completed_functions(goal) && !has_per_state_completed {
                        prop_unknown = true;
                        RefinementObligationResult::simple(
                            id.clone(),
                            "reachability",
                            "unknown",
                            "impl",
                            false,
                            req.clone(),
                            Some("impl:missing_completion_observability".into()),
                            "impl_net lacks function completion observability",
                        )
                    } else if prod.nodes.is_empty() {
                        prop_unknown = true;
                        RefinementObligationResult::simple(
                            id.clone(),
                            "reachability",
                            "unknown",
                            "impl",
                            false,
                            req.clone(),
                            Some("impl:no_initial_state".into()),
                            "impl_net missing initial state",
                        )
                    } else {
                        let mut found_pidx = None;
                        let mut any_unk = false;
                        for pidx in 0..prod.nodes.len() {
                            match eval_at_prod(goal, pidx, warnings) {
                                Some(true) => {
                                    found_pidx = Some(pidx);
                                    break;
                                }
                                None => any_unk = true,
                                Some(false) => {}
                            }
                        }
                        let (st, wpath, ev_ref) = if let Some(wp) = found_pidx {
                            let path = reconstruct_raw_path(&prod.parent, wp, raw_id_of_prod);
                            ("pass", path.clone(), format!("impl:witness_path(states={})", format_path_ids(&path, 12)))
                        } else if any_truncated || any_unk {
                            prop_unknown = true;
                            ("unknown", Vec::new(), format!("impl:inconclusive(product_states={})", prod.nodes.len()))
                        } else {
                            violations.push(RefinementViolation {
                                obligation: "O2_refinement".into(),
                                kind: "contract_property_failed".into(),
                                message: format!("contract property '{id}' (reachability) failed on implementation net"),
                                hole_id: None,
                                sid: None,
                                req_clauses: req.clone(),
                                rust_span: None,
                                witness_trace: Vec::new(),
                                expected_spec_ops: Vec::new(),
                            });
                            ("fail", Vec::new(), format!("impl:exhaustive_absence(product_states={})", prod.nodes.len()))
                        };
                        let mut o = RefinementObligationResult::simple(
                            id.clone(),
                            "reachability",
                            st,
                            "impl",
                            !any_truncated && st != "unknown",
                            req.clone(),
                            Some(ev_ref),
                            format!("impl reachability status={st}"),
                        );
                        o.witness_states = wpath;
                        o.total_product_states = Some(prod.nodes.len());
                        o
                    }
                }
                PropertySpec::AlwaysReachable { id, goal, req } => {
                    if !predicate_supported_on_impl(goal) {
                        RefinementObligationResult::simple(
                            id.clone(),
                            "always_reachable",
                            "unsupported",
                            "model_only",
                            false,
                            req.clone(),
                            None,
                            "predicate relies on data/channel state not modeled in sync ImplNet",
                        )
                    } else if any_truncated || prod.nodes.is_empty() || (predicate_uses_completed_functions(goal) && !has_per_state_completed) {
                        prop_unknown = true;
                        RefinementObligationResult::simple(
                            id.clone(),
                            "always_reachable",
                            "unknown",
                            "impl",
                            false,
                            req.clone(),
                            Some("impl:missing_completion_or_truncated".into()),
                            "impl exploration truncated, empty, or lacks completion observability",
                        )
                    } else {
                        let mut goal_nodes = Vec::new();
                        let mut any_unk = false;
                        for pidx in 0..prod.nodes.len() {
                            match eval_at_prod(goal, pidx, warnings) {
                                Some(true) => goal_nodes.push(pidx),
                                None => any_unk = true,
                                Some(false) => {}
                            }
                        }
                        if any_unk {
                            prop_unknown = true;
                            RefinementObligationResult::simple(
                                id.clone(),
                                "always_reachable",
                                "unknown",
                                "impl",
                                false,
                                req.clone(),
                                Some(format!("impl:inconclusive(product_states={})", prod.nodes.len())),
                                "goal inconclusive at some reachable product state",
                            )
                        } else {
                            let n_prod = prod.nodes.len();
                            let mut rev_adj: Vec<Vec<usize>> = vec![Vec::new(); n_prod];
                            for (u, edges) in prod.adj.iter().enumerate() {
                                for &(v, _) in edges {
                                    rev_adj[v].push(u);
                                }
                            }
                            let mut can_reach: HashSet<usize> = goal_nodes.iter().copied().collect();
                            let mut q: VecDeque<usize> = goal_nodes.iter().copied().collect();
                            while let Some(cur) = q.pop_front() {
                                for &prev in &rev_adj[cur] {
                                    if can_reach.insert(prev) {
                                        q.push_back(prev);
                                    }
                                }
                            }
                            let first_bad = (0..n_prod).find(|idx| !can_reach.contains(idx));
                            let mut witness_raw_ids: Vec<usize> = goal_nodes
                                .iter()
                                .map(|&gi| raw_id_of_prod(gi))
                                .collect::<BTreeSet<_>>()
                                .into_iter()
                                .take(8)
                                .collect();
                            let (st, ce_path, ev_ref) = if let Some(bad_p) = first_bad {
                                let ce = reconstruct_raw_path(&prod.parent, bad_p, raw_id_of_prod);
                                violations.push(RefinementViolation {
                                    obligation: "O2_refinement".into(),
                                    kind: "contract_property_failed".into(),
                                    message: format!(
                                        "contract property '{id}' (always_reachable) failed on implementation net at state {}",
                                        raw_id_of_prod(bad_p)
                                    ),
                                    hole_id: None,
                                    sid: None,
                                    req_clauses: req.clone(),
                                    rust_span: None,
                                    witness_trace: Vec::new(),
                                    expected_spec_ops: Vec::new(),
                                });
                                let r = format!(
                                    "impl:counterexample_path(states={},covered={}/{})",
                                    format_path_ids(&ce, 12),
                                    can_reach.len(),
                                    n_prod
                                );
                                ("fail", ce, r)
                            } else {
                                let r = format!(
                                    "impl:backward_bfs(goal_states={},covered={}/{})",
                                    format_path_ids(&witness_raw_ids, 8),
                                    can_reach.len(),
                                    n_prod
                                );
                                ("pass", Vec::new(), r)
                            };
                            if st == "fail" {
                                witness_raw_ids.clear();
                            }
                            let mut o = RefinementObligationResult::simple(
                                id.clone(),
                                "always_reachable",
                                st,
                                "impl",
                                true,
                                req.clone(),
                                Some(ev_ref),
                                format!(
                                    "impl always_reachable status={st} (covered {}/{n_prod} product states)",
                                    can_reach.len()
                                ),
                            );
                            o.witness_states = witness_raw_ids;
                            o.counterexample_states = ce_path;
                            o.backward_reachable_product_states = Some(can_reach.len());
                            o.total_product_states = Some(n_prod);
                            o
                        }
                    }
                }
                PropertySpec::BeforeCompletion {
                    id,
                    witness,
                    completion,
                    function,
                    scope,
                    req,
                } => {
                    let comp_pred = completion.clone().or_else(|| {
                        function
                            .as_ref()
                            .filter(|s| !s.trim().is_empty())
                            .map(|f| PredicateSpec::FunctionCompleted { function: f.clone() })
                    });
                    let supported = comp_pred.as_ref().is_some_and(predicate_supported_on_impl)
                        && predicate_supported_on_impl(witness);
                    if !supported {
                        RefinementObligationResult::simple(
                            id.clone(),
                            "before_completion",
                            "unsupported",
                            "model_only",
                            false,
                            req.clone(),
                            None,
                            "before_completion references predicates unsupported on sync ImplNet",
                        )
                    } else if prod.nodes.is_empty()
                        || (predicate_uses_completed_functions(comp_pred.as_ref().unwrap()) && !has_per_state_completed)
                    {
                        prop_unknown = true;
                        RefinementObligationResult::simple(
                            id.clone(),
                            "before_completion",
                            "unknown",
                            "impl",
                            false,
                            req.clone(),
                            Some("impl:missing_initial_or_completion_observability".into()),
                            "missing initial state or completion observability",
                        )
                    } else if *scope == BeforeCompletionScope::PerInvocation {
                        let target_fn = function.as_deref().or_else(|| match comp_pred.as_ref() {
                            Some(PredicateSpec::FunctionCompleted { function: f }) => Some(f.as_str()),
                            _ => None,
                        });
                        let can_track_per_inv = target_fn.is_some_and(|tf| is_certified_single_fn(tf) && prod.use_transition_returns);
                        if !can_track_per_inv {
                            prop_unknown = true;
                            push_unique_warning(
                                warnings,
                                format!("before_completion '{id}' with scope='per_invocation' requires certified single-instance function and return transitions on ImplNet"),
                            );
                            RefinementObligationResult::simple(
                                id.clone(),
                                "before_completion",
                                "unknown",
                                "impl",
                                false,
                                req.clone(),
                                Some("impl:per_invocation_unobservable".into()),
                                "per-invocation identity unobservable on ImplNet without single-instance proof and return transitions",
                            )
                        } else {
                            let tf = target_fn.unwrap();
                            // Track tri-valued Seen3 reset on every return transition of `tf`.
                            let n_prod = prod.nodes.len();
                            let mut vis = vec![false; n_prod * 3];
                            let mut parent_p: Vec<Option<usize>> = vec![None; n_prod * 3];
                            let init_s = Seen3::from_opt(eval_at_prod(witness, 0, warnings));
                            let mut q = VecDeque::new();
                            let init_k = init_s as usize;
                            vis[init_k] = true;
                            q.push_back((0usize, init_s));
                            let mut def_viol_key: Option<usize> = None;
                            let mut saw_maybe_viol = false;
                            let mut pass_comp_key: Option<usize> = None;
                            while let Some((p_i, seen)) = q.pop_front() {
                                for &(nxt, tr_id_opt) in &prod.adj[p_i] {
                                    let is_ret = tr_id_opt
                                        .and_then(|tid| trans_by_id.get(&tid))
                                        .is_some_and(|tr| {
                                            tr.completes_functions.iter().any(|cf| completed_entry_matches_ext(tf, cf, &impl_net.crate_name))
                                                || (matches!(tr.op.as_str(), "function_return" | "return")
                                                    && tr.fn_def_path.as_deref().is_some_and(|fp| completed_entry_matches_ext(tf, fp, &impl_net.crate_name)))
                                        });
                                    let key_src = p_i * 3 + (seen as usize);
                                    if is_ret {
                                        match seen {
                                            Seen3::No => {
                                                let nxt_k = nxt * 3;
                                                if parent_p[nxt_k].is_none() && nxt_k != init_k {
                                                    parent_p[nxt_k] = Some(key_src);
                                                }
                                                def_viol_key = Some(nxt_k);
                                                break;
                                            }
                                            Seen3::Maybe => saw_maybe_viol = true,
                                            Seen3::Yes => {
                                                if pass_comp_key.is_none() {
                                                    pass_comp_key = Some(key_src);
                                                }
                                            }
                                        }
                                    }
                                    let w_nxt = Seen3::from_opt(eval_at_prod(witness, nxt, warnings));
                                    let nxt_seen = if is_ret { w_nxt } else { seen.join(w_nxt) };
                                    let nxt_k = nxt * 3 + (nxt_seen as usize);
                                    if !vis[nxt_k] {
                                        vis[nxt_k] = true;
                                        parent_p[nxt_k] = Some(key_src);
                                        q.push_back((nxt, nxt_seen));
                                    }
                                }
                                if def_viol_key.is_some() {
                                    break;
                                }
                            }
                            let (st, wpath, ce_path, ev_ref) = if let Some(vk) = def_viol_key {
                                let ce = reconstruct_raw_path(&parent_p, vk, |k| raw_id_of_prod(k / 3));
                                violations.push(RefinementViolation {
                                    obligation: "O2_refinement".into(),
                                    kind: "contract_property_failed".into(),
                                    message: format!("contract property '{id}' (before_completion per_invocation) violated on implementation net"),
                                    hole_id: None,
                                    sid: None,
                                    req_clauses: req.clone(),
                                    rust_span: None,
                                    witness_trace: Vec::new(),
                                    expected_spec_ops: Vec::new(),
                                });
                                ("fail", Vec::new(), ce.clone(), format!("impl:counterexample_path(states={})", format_path_ids(&ce, 12)))
                            } else if any_truncated || saw_maybe_viol {
                                prop_unknown = true;
                                ("unknown", Vec::new(), Vec::new(), format!("impl:ambiguous_per_invocation(product_states={n_prod})"))
                            } else if let Some(pk) = pass_comp_key {
                                let wp = reconstruct_raw_path(&parent_p, pk, |k| raw_id_of_prod(k / 3));
                                ("pass", wp.clone(), Vec::new(), format!("impl:witness_path(states={})", format_path_ids(&wp, 12)))
                            } else {
                                violations.push(RefinementViolation {
                                    obligation: "O2_refinement".into(),
                                    kind: "contract_property_failed".into(),
                                    message: format!("contract property '{id}' (before_completion per_invocation) failed non-vacuity"),
                                    hole_id: None,
                                    sid: None,
                                    req_clauses: req.clone(),
                                    rust_span: None,
                                    witness_trace: Vec::new(),
                                    expected_spec_ops: Vec::new(),
                                });
                                ("fail", Vec::new(), Vec::new(), format!("impl:vacuous(product_states={n_prod})"))
                            };
                            let mut o = RefinementObligationResult::simple(
                                id.clone(),
                                "before_completion",
                                st,
                                "impl",
                                !any_truncated && st != "unknown",
                                req.clone(),
                                Some(ev_ref),
                                format!("impl before_completion(per_invocation) status={st}"),
                            );
                            o.witness_states = wpath;
                            o.counterexample_states = ce_path;
                            o.total_product_states = Some(n_prod);
                            o
                        }
                    } else {
                        // Tri-valued Seen3 (`No`, `Maybe`, `Yes`) product monitor over ImplCompletionProduct.
                        let comp = comp_pred.as_ref().unwrap();
                        let n_prod = prod.nodes.len();
                        let mut vis = vec![false; n_prod * 3];
                        let mut parent_p: Vec<Option<usize>> = vec![None; n_prod * 3];
                        let mut q = VecDeque::new();
                        let start_seen = Seen3::from_opt(eval_at_prod(witness, 0, warnings));
                        let init_k = start_seen as usize;
                        vis[init_k] = true;
                        q.push_back((0usize, start_seen));
                        let mut def_viol_key: Option<usize> = None;
                        let mut saw_maybe_viol = false;
                        let mut saw_maybe_comp = false;
                        let mut pass_comp_key: Option<usize> = None;
                        let mut maybe_path_key: Option<usize> = None;

                        while let Some((p_i, seen)) = q.pop_front() {
                            let cur_k = p_i * 3 + (seen as usize);
                            match eval_at_prod(comp, p_i, warnings) {
                                Some(true) => match seen {
                                    Seen3::No => {
                                        def_viol_key = Some(cur_k);
                                        break;
                                    }
                                    Seen3::Maybe => {
                                        saw_maybe_viol = true;
                                        if maybe_path_key.is_none() {
                                            maybe_path_key = Some(cur_k);
                                        }
                                    }
                                    Seen3::Yes => {
                                        if pass_comp_key.is_none() {
                                            pass_comp_key = Some(cur_k);
                                        }
                                    }
                                },
                                None => {
                                    saw_maybe_comp = true;
                                    if seen != Seen3::Yes {
                                        saw_maybe_viol = true;
                                        if maybe_path_key.is_none() {
                                            maybe_path_key = Some(cur_k);
                                        }
                                    }
                                }
                                Some(false) => {}
                            }
                            for &(nxt, _) in &prod.adj[p_i] {
                                let w = Seen3::from_opt(eval_at_prod(witness, nxt, warnings));
                                let n_seen = seen.join(w);
                                let key = nxt * 3 + (n_seen as usize);
                                if !vis[key] {
                                    vis[key] = true;
                                    parent_p[key] = Some(cur_k);
                                    q.push_back((nxt, n_seen));
                                }
                            }
                        }
                        let (st, wpath, ce_path, ev_ref) = if let Some(vk) = def_viol_key {
                            let ce = reconstruct_raw_path(&parent_p, vk, |k| raw_id_of_prod(k / 3));
                            violations.push(RefinementViolation {
                                obligation: "O2_refinement".into(),
                                kind: "contract_property_failed".into(),
                                message: format!("contract property '{id}' (before_completion) violated on implementation net"),
                                hole_id: None,
                                sid: None,
                                req_clauses: req.clone(),
                                rust_span: None,
                                witness_trace: Vec::new(),
                                expected_spec_ops: Vec::new(),
                            });
                            ("fail", Vec::new(), ce.clone(), format!("impl:counterexample_path(states={})", format_path_ids(&ce, 12)))
                        } else if any_truncated || saw_maybe_viol {
                            prop_unknown = true;
                            let mp = maybe_path_key
                                .map(|mk| reconstruct_raw_path(&parent_p, mk, |k| raw_id_of_prod(k / 3)))
                                .unwrap_or_default();
                            ("unknown", Vec::new(), mp.clone(), format!("impl:ambiguous_path(states={})", format_path_ids(&mp, 12)))
                        } else if let Some(pk) = pass_comp_key {
                            let wp = reconstruct_raw_path(&parent_p, pk, |k| raw_id_of_prod(k / 3));
                            ("pass", wp.clone(), Vec::new(), format!("impl:witness_path(states={})", format_path_ids(&wp, 12)))
                        } else if saw_maybe_comp {
                            prop_unknown = true;
                            ("unknown", Vec::new(), Vec::new(), format!("impl:ambiguous_completion(product_states={n_prod})"))
                        } else {
                            violations.push(RefinementViolation {
                                obligation: "O2_refinement".into(),
                                kind: "contract_property_failed".into(),
                                message: format!("contract property '{id}' (before_completion) failed non-vacuity on implementation net"),
                                hole_id: None,
                                sid: None,
                                req_clauses: req.clone(),
                                rust_span: None,
                                witness_trace: Vec::new(),
                                expected_spec_ops: Vec::new(),
                            });
                            ("fail", Vec::new(), Vec::new(), format!("impl:vacuous(product_states={n_prod})"))
                        };
                        let mut o = RefinementObligationResult::simple(
                            id.clone(),
                            "before_completion",
                            st,
                            "impl",
                            !any_truncated && st != "unknown",
                            req.clone(),
                            Some(ev_ref),
                            format!("impl before_completion status={st}"),
                        );
                        o.witness_states = wpath;
                        o.counterexample_states = ce_path;
                        o.total_product_states = Some(n_prod);
                        o
                    }
                }
                PropertySpec::ActionSequence {
                    id,
                    steps,
                    mode,
                    completion,
                    req,
                } => {
                    let supported = !steps.is_empty()
                        && steps.iter().all(action_step_supported_on_impl)
                        && completion.as_ref().is_none_or(predicate_supported_on_impl);
                    if !supported {
                        RefinementObligationResult::simple(
                            id.clone(),
                            "action_sequence",
                            "unsupported",
                            "model_only",
                            false,
                            req.clone(),
                            None,
                            "action_sequence uses operations unsupported on sync ImplNet",
                        )
                    } else if prod.nodes.is_empty() || (completion.as_ref().is_some_and(predicate_uses_completed_functions) && !has_per_state_completed) {
                        prop_unknown = true;
                        RefinementObligationResult::simple(
                            id.clone(),
                            "action_sequence",
                            "unknown",
                            "impl",
                            false,
                            req.clone(),
                            Some("impl:missing_initial_or_completion_observability".into()),
                            "missing initial state or completion observability",
                        )
                    } else {
                        // Exact 3-valued powerset ActionSequence over (prod_idx, possible_ok_phases, can_strict_violate).
                        let k = steps.len();
                        let n_prod = prod.nodes.len();
                        type SeqKey = (usize, BTreeSet<usize>, bool);
                        let init_phases: BTreeSet<usize> = BTreeSet::from([0usize]);
                        let init_key: SeqKey = (0, init_phases, false);
                        let mut id_of: HashMap<SeqKey, usize> = HashMap::new();
                        let mut nodes_s: Vec<SeqKey> = vec![init_key.clone()];
                        let mut parent_p: Vec<Option<usize>> = vec![None];
                        id_of.insert(init_key, 0);
                        let mut q = VecDeque::new();
                        q.push_back(0usize);

                        let mut def_viol_key: Option<usize> = None;
                        let mut saw_unc_incomplete = false;
                        let mut maybe_path_key: Option<usize> = None;
                        let mut saw_chk_unknown = false;
                        let mut any_def_full_key: Option<usize> = None;

                        let matches_fn_comp = |opt_tr: &ImplTransition, f: &str| -> bool {
                            opt_tr.completes_functions.iter().any(|cf| completed_entry_matches_ext(f, cf, &impl_net.crate_name))
                                || (matches!(opt_tr.op.as_str(), "function_return" | "return")
                                    && opt_tr.fn_def_path.as_deref().is_some_and(|fp| completed_entry_matches_ext(f, fp, &impl_net.crate_name)))
                        };

                        while let Some(cur_nid) = q.pop_front() {
                            let (p_i, cur_phases, cur_can_viol) = nodes_s[cur_nid].clone();
                            let is_chk = match completion {
                                Some(cp) => match eval_at_prod(cp, p_i, warnings) {
                                    Some(b) => b,
                                    None => {
                                        saw_chk_unknown = true;
                                        false
                                    }
                                },
                                None => prod.adj[p_i].is_empty(),
                            };
                            if is_chk {
                                if !cur_phases.contains(&k) {
                                    def_viol_key = Some(cur_nid);
                                    break;
                                }
                                if cur_can_viol || cur_phases.iter().any(|&ph| ph < k) {
                                    saw_unc_incomplete = true;
                                    if maybe_path_key.is_none() {
                                        maybe_path_key = Some(cur_nid);
                                    }
                                } else if any_def_full_key.is_none() {
                                    any_def_full_key = Some(cur_nid);
                                }
                            }
                            for &(nxt, tr_id_opt) in &prod.adj[p_i] {
                                let mut next_phases: BTreeSet<usize> = BTreeSet::new();
                                let mut next_can_viol = cur_can_viol;
                                if let Some(opt_tr) = tr_id_opt.and_then(|tid| trans_by_id.get(&tid).copied()) {
                                    let op_n = norm_impl_op(opt_tr.op.as_str());
                                    let op_in_steps = steps.iter().any(|s| s.op.eq_ignore_ascii_case(op_n));
                                    for &ph in &cur_phases {
                                        if ph < k {
                                            let stp = &steps[ph];
                                            if stp.op.eq_ignore_ascii_case("function_completed") {
                                                let fired = stp
                                                    .function
                                                    .as_ref()
                                                    .is_some_and(|f| matches_fn_comp(opt_tr, f));
                                                if fired {
                                                    next_phases.insert(ph + 1);
                                                } else if *mode == ActionSequenceMode::Strict && op_in_steps {
                                                    next_can_viol = true;
                                                } else {
                                                    next_phases.insert(ph);
                                                }
                                                continue;
                                            }
                                            let op_match = stp.op.eq_ignore_ascii_case(op_n);
                                            let fn_m = match &stp.function {
                                                None => Seen3::Yes,
                                                Some(f) => match opt_tr.fn_def_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                                                    Some(fp) => {
                                                        if completed_entry_matches_ext(f, fp, &impl_net.crate_name) {
                                                            Seen3::Yes
                                                        } else {
                                                            Seen3::No
                                                        }
                                                    }
                                                    None => Seen3::Maybe,
                                                },
                                            };
                                            let res_m = match &stp.resource {
                                                None => Seen3::Yes,
                                                Some(r) => match opt_tr.resource.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                                                    Some(tr_r) => {
                                                        if canon.canonicalize(tr_r) == canon.canonicalize(r) {
                                                            Seen3::Yes
                                                        } else {
                                                            Seen3::No
                                                        }
                                                    }
                                                    None => Seen3::Maybe,
                                                },
                                            };
                                            if op_match {
                                                if fn_m == Seen3::Yes && res_m == Seen3::Yes {
                                                    let mut adv = ph + 1;
                                                    if adv < k && steps[adv].op.eq_ignore_ascii_case("function_completed") {
                                                        if steps[adv].function.as_ref().is_some_and(|f| matches_fn_comp(opt_tr, f)) {
                                                            adv += 1;
                                                        }
                                                    }
                                                    next_phases.insert(adv);
                                                } else if fn_m == Seen3::No || res_m == Seen3::No {
                                                    if *mode == ActionSequenceMode::Strict {
                                                        next_can_viol = true;
                                                    } else {
                                                        next_phases.insert(ph);
                                                    }
                                                } else {
                                                    // Missing subject or resource: keep BOTH advanced and non-advanced branches!
                                                    let mut adv = ph + 1;
                                                    if adv < k && steps[adv].op.eq_ignore_ascii_case("function_completed") {
                                                        if steps[adv].function.as_ref().is_some_and(|f| matches_fn_comp(opt_tr, f)) {
                                                            adv += 1;
                                                        }
                                                    }
                                                    next_phases.insert(adv);
                                                    if *mode == ActionSequenceMode::Strict {
                                                        next_can_viol = true;
                                                    } else {
                                                        next_phases.insert(ph);
                                                    }
                                                }
                                            } else if *mode == ActionSequenceMode::Strict && op_in_steps {
                                                next_can_viol = true;
                                            } else {
                                                next_phases.insert(ph);
                                            }
                                        } else if *mode == ActionSequenceMode::Strict && op_in_steps {
                                            next_can_viol = true;
                                        } else {
                                            next_phases.insert(ph);
                                        }
                                    }
                                } else {
                                    next_phases = cur_phases.clone();
                                }

                                let nk: SeqKey = (nxt, next_phases.clone(), next_can_viol);
                                let nxt_nid = if let Some(&ex) = id_of.get(&nk) {
                                    ex
                                } else {
                                    let nid = nodes_s.len();
                                    nodes_s.push(nk.clone());
                                    parent_p.push(Some(cur_nid));
                                    id_of.insert(nk, nid);
                                    q.push_back(nid);
                                    nid
                                };
                                if *mode == ActionSequenceMode::Strict && next_phases.is_empty() {
                                    if parent_p[nxt_nid].is_none() && nxt_nid != 0 {
                                        parent_p[nxt_nid] = Some(cur_nid);
                                    }
                                    def_viol_key = Some(nxt_nid);
                                    break;
                                }
                            }
                            if def_viol_key.is_some() {
                                break;
                            }
                        }
                        let raw_of_seq = |nid: usize| raw_id_of_prod(nodes_s[nid].0);
                        let (st, wpath, ce_path, ev_ref) = if let Some(vk) = def_viol_key {
                            let ce = reconstruct_raw_path(&parent_p, vk, raw_of_seq);
                            violations.push(RefinementViolation {
                                obligation: "O2_refinement".into(),
                                kind: "contract_property_failed".into(),
                                message: format!("contract property '{id}' (action_sequence) violated on implementation net"),
                                hole_id: None,
                                sid: None,
                                req_clauses: req.clone(),
                                rust_span: None,
                                witness_trace: Vec::new(),
                                expected_spec_ops: Vec::new(),
                            });
                            ("fail", Vec::new(), ce.clone(), format!("impl:counterexample_path(states={})", format_path_ids(&ce, 12)))
                        } else if any_truncated || saw_unc_incomplete || saw_chk_unknown {
                            prop_unknown = true;
                            let mp = maybe_path_key
                                .map(|mk| reconstruct_raw_path(&parent_p, mk, raw_of_seq))
                                .unwrap_or_default();
                            ("unknown", Vec::new(), mp.clone(), format!("impl:ambiguous_action_sequence(states={},product_states={n_prod})", format_path_ids(&mp, 12)))
                        } else if let Some(wk) = any_def_full_key {
                            let wp = reconstruct_raw_path(&parent_p, wk, raw_of_seq);
                            ("pass", wp.clone(), Vec::new(), format!("impl:witness_path(states={})", format_path_ids(&wp, 12)))
                        } else {
                            violations.push(RefinementViolation {
                                obligation: "O2_refinement".into(),
                                kind: "contract_property_failed".into(),
                                message: format!("contract property '{id}' (action_sequence) never completed on implementation net"),
                                hole_id: None,
                                sid: None,
                                req_clauses: req.clone(),
                                rust_span: None,
                                witness_trace: Vec::new(),
                                expected_spec_ops: Vec::new(),
                            });
                            ("fail", Vec::new(), Vec::new(), format!("impl:vacuous(product_states={n_prod})"))
                        };
                        let mut o = RefinementObligationResult::simple(
                            id.clone(),
                            "action_sequence",
                            st,
                            "impl",
                            !any_truncated && st != "unknown",
                            req.clone(),
                            Some(ev_ref),
                            format!("impl action_sequence status={st}"),
                        );
                        o.witness_states = wpath;
                        o.counterexample_states = ce_path;
                        o.total_product_states = Some(n_prod);
                        o
                    }
                }
                PropertySpec::ChannelDelivery { id, req, .. } => RefinementObligationResult::simple(
                    id.clone(),
                    "channel_delivery",
                    "unsupported",
                    "model_only",
                    false,
                    req.clone(),
                    None,
                    "channel_delivery requires message identity/payload tracking not represented on sync ImplNet",
                ),
                PropertySpec::Ctl { id, req, .. }
                | PropertySpec::Ltl { id, req, .. }
                | PropertySpec::Pattern { id, req, .. }
                | PropertySpec::Health { id, req, .. } => {
                    let kind = match prop {
                        PropertySpec::Ctl { .. } => "ctl",
                        PropertySpec::Ltl { .. } => "ltl",
                        PropertySpec::Pattern { .. } => "pattern",
                        PropertySpec::Health { .. } => "health",
                        _ => "temporal",
                    };
                    RefinementObligationResult::simple(
                        id.clone(),
                        kind,
                        "unsupported",
                        "model_only",
                        false,
                        req.clone(),
                        None,
                        format!("property kind '{kind}' is evaluated on the model net only"),
                    )
                }
            };
            obligations.push(ob);
        }
    }

    // Non-triviality: if spec has >= 1 reachable observable sync transition AND
    // cannot terminate via tau-only steps from initial state, then impl must
    // also have >= 1 reachable observable sync transition.
    let spec_tau = compute_tau_closure(spec_lts);
    let spec_has_obs = (0..spec_lts.num_states).any(|s| !spec_lts.obs_edges[s].is_empty());
    let spec_can_terminate_silently = spec_tau[spec_lts.initial]
        .iter()
        .any(|&s| spec_lts.terminal[s]);

    if spec_has_obs && !spec_can_terminate_silently {
        let impl_reach = reachable_states_with_trace(impl_lts);
        let impl_has_obs = impl_reach
            .keys()
            .any(|&s| !impl_lts.obs_edges[s].is_empty());
        if !impl_has_obs {
            violations.push(RefinementViolation {
                obligation: "O2_refinement".to_string(),
                kind: "missing_preserved_goal".to_string(),
                message: "implementation performs zero observable synchronization steps (vacuous no-op pruning)".to_string(),
                hole_id: None,
                sid: None,
                req_clauses: Vec::new(),
                rust_span: None,
                witness_trace: Vec::new(),
                expected_spec_ops: Vec::new(),
            });
        }
    }

    (violations, saw_unknown, obligations, prop_unknown)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_impl_invariant_prop<'a, F>(
    id: &str,
    kind: &str,
    invariant: &PredicateSpec,
    req: &[String],
    reachable_states: &[(usize, &'a ImplState)],
    eval_at_state: &F,
    any_truncated: bool,
    has_per_state_completed: bool,
    violations: &mut Vec<RefinementViolation>,
    prop_unknown: &mut bool,
    warnings: &mut Vec<String>,
) -> RefinementObligationResult
where
    F: Fn(&PredicateSpec, usize, &'a ImplState, &mut Vec<String>) -> Option<bool>,
{
    if !predicate_supported_on_impl(invariant) {
        return RefinementObligationResult::simple(
            id,
            kind,
            "unsupported",
            "model_only",
            false,
            req.to_vec(),
            None,
            "predicate relies on data/channel state not modeled in sync ImplNet",
        );
    }
    if predicate_uses_completed_functions(invariant) && !has_per_state_completed {
        *prop_unknown = true;
        return RefinementObligationResult::simple(
            id,
            kind,
            "unknown",
            "impl",
            false,
            req.to_vec(),
            Some("impl:missing_completion_observability".into()),
            "impl_net lacks function completion observability",
        );
    }
    if reachable_states.is_empty() {
        *prop_unknown = true;
        return RefinementObligationResult::simple(
            id,
            kind,
            "unknown",
            "impl",
            false,
            req.to_vec(),
            Some("impl:empty_reachable_set".into()),
            "no reachable states",
        );
    }
    let mut saw_false = None;
    let mut saw_unk = false;
    for (st_idx, st) in reachable_states {
        match eval_at_state(invariant, *st_idx, st, warnings) {
            Some(false) => {
                saw_false = Some(st.id);
                break;
            }
            None => saw_unk = true,
            Some(true) => {}
        }
    }
    let (status, ce_ids, ev_ref) = if let Some(bad_id) = saw_false {
        violations.push(RefinementViolation {
            obligation: "O2_refinement".into(),
            kind: "contract_property_failed".into(),
            message: format!("contract property '{id}' ({kind}) failed on implementation net at state {bad_id}"),
            hole_id: None,
            sid: None,
            req_clauses: req.to_vec(),
            rust_span: None,
            witness_trace: Vec::new(),
            expected_spec_ops: Vec::new(),
        });
        ("fail", vec![bad_id], format!("impl:counterexample_state(state={bad_id})"))
    } else if any_truncated || saw_unk {
        *prop_unknown = true;
        ("unknown", Vec::new(), format!("impl:inconclusive(states={})", reachable_states.len()))
    } else {
        ("pass", Vec::new(), format!("impl:invariant_all(states={})", reachable_states.len()))
    };
    let mut o = RefinementObligationResult::simple(
        id,
        kind,
        status,
        "impl",
        !any_truncated && status != "unknown",
        req.to_vec(),
        Some(ev_ref),
        format!("impl {kind} status={status}"),
    );
    o.counterexample_states = ce_ids;
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_scope_projects_imported_resource_by_origin_not_requires() {
        let prog: Program = serde_json::from_str(
            r#"{
                "program": "shared_res_mod",
                "version": "4.0.0",
                "entry": "app::main",
                "modules": [
                    {
                        "name": "app",
                        "provides": {"resources": [], "functions": ["main"]},
                        "requires": {"resources": [], "functions": ["storage::run_s", "worker::run"]},
                        "resources": [],
                        "protection": [],
                        "functions": [{
                            "name": "main",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "scope", "funcs": ["storage::run_s", "worker::run"]},
                                {"sid": "s2", "kind": "return"}
                            ]
                        }]
                    },
                    {
                        "name": "storage",
                        "provides": {"resources": ["db_lock"], "functions": ["run_s"]},
                        "requires": {"resources": [], "functions": []},
                        "resources": [
                            {"name": "db_lock", "kind": "sync", "type": "Mutex", "mode": "Sync"}
                        ],
                        "protection": [],
                        "functions": [{
                            "name": "run_s",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "mutex_lock", "resource": "db_lock"},
                                {"sid": "s2", "kind": "mutex_unlock", "resource": "db_lock"},
                                {"sid": "s3", "kind": "return"}
                            ]
                        }]
                    },
                    {
                        "name": "worker",
                        "provides": {"resources": [], "functions": ["run"]},
                        "requires": {"resources": ["storage::db_lock"], "functions": []},
                        "resources": [],
                        "protection": [],
                        "functions": [{
                            "name": "run",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "mutex_lock", "resource": "storage::db_lock"},
                                {"sid": "s2", "kind": "mutex_unlock", "resource": "storage::db_lock"},
                                {"sid": "s3", "kind": "return"}
                            ]
                        }]
                    }
                ]
            }"#,
        )
        .expect("parse");

        // In `--focus-module worker` projection:
        // - `storage`'s transitions on `storage::db_lock` are silent (`observable: false`),
        // - `worker`'s transitions on `storage::db_lock` are observable (`observable: true`,
        //   with `fn_def_path: Some("cir_generated::worker::cf_run")`).
        let impl_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "crate": "cir_generated",
                "focus_module": "worker",
                "states": [
                    {"id": 0, "initial": true, "terminal": false, "deadlock": false, "held_locks": []},
                    {"id": 1, "initial": false, "terminal": false, "deadlock": false, "held_locks": ["storage::db_lock"]},
                    {"id": 2, "initial": false, "terminal": false, "deadlock": false, "held_locks": []},
                    {"id": 3, "initial": false, "terminal": false, "deadlock": false, "held_locks": ["storage::db_lock"]},
                    {"id": 4, "initial": false, "terminal": true, "deadlock": false, "held_locks": []}
                ],
                "transitions": [
                    {"id": 0, "observable": false, "op": "mutex_lock", "resource": "storage::db_lock", "fn_def_path": "cir_generated::storage::cf_run_s"},
                    {"id": 1, "observable": false, "op": "mutex_unlock", "resource": "storage::db_lock", "fn_def_path": "cir_generated::storage::cf_run_s"},
                    {"id": 2, "observable": true, "op": "mutex_lock", "resource": "storage::db_lock", "fn_def_path": "cir_generated::worker::cf_run"},
                    {"id": 3, "observable": true, "op": "mutex_unlock", "resource": "storage::db_lock", "fn_def_path": "cir_generated::worker::cf_run"}
                ],
                "edges": [
                    {"from": 0, "to": 1, "transition": 0},
                    {"from": 1, "to": 2, "transition": 1},
                    {"from": 2, "to": 3, "transition": 2},
                    {"from": 3, "to": 4, "transition": 3}
                ],
                "purity_violations": [],
                "completed_functions": ["worker::run"]
            }"#,
        )
        .expect("impl_net");

        let rep = verify_refinement_for_module(&prog, &impl_net, None, None, Some("worker"))
            .expect("verify_refinement_for_module");
        assert_eq!(
            rep.outcome, "pass",
            "expected worker modular refinement to pass with silent storage ops: {rep:?}"
        );
    }

    #[test]
    fn anchor_codegen_and_o3_data_guard_verification() {
        let prog: Program = serde_json::from_str(
            r#"{
                "version": "4.0.0",
                "program": "counter",
                "entry": "main::main",
                "modules": [{
                    "name": "main",
                    "provides": {"resources": ["m", "cnt", "ch"], "functions": ["main", "worker"]},
                    "requires": {"resources": [], "functions": []},
                    "resources": [
                        {"name": "m", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                        {"name": "ch", "kind": "sync", "type": "Channel", "mode": "Sync", "base": {"Int": [0, 10]}, "capacity": 4},
                        {"name": "cnt", "kind": "var", "type": "Var", "base": {"Int": [0, 10]}, "init": 0}
                    ],
                    "protection": [{"var": "cnt", "lock": "m"}],
                    "functions": [
                        {
                            "name": "main",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "scope", "funcs": ["worker"]},
                                {"sid": "s2", "kind": "return"}
                            ]
                        },
                        {
                            "name": "worker",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "mutex_lock", "resource": "m"},
                                {
                                    "sid": "s2",
                                    "kind": "seq_hole",
                                    "id": "h1",
                                    "desc": "increment cnt",
                                    "reads": ["cnt"],
                                    "writes": ["cnt"],
                                    "expected_type": "()",
                                    "updates_modeled": [
                                        {"target": "cnt", "expr": "cnt + 1"}
                                    ]
                                },
                                {"sid": "s3", "kind": "channel_send", "channel": "ch", "value": "1"},
                                {"sid": "s4", "kind": "mutex_unlock", "resource": "m"},
                                {"sid": "s5", "kind": "channel_recv", "channel": "ch", "dst": "_"},
                                {"sid": "s6", "kind": "return"}
                            ]
                        }
                    ]
                }]
            }"#,
        )
        .expect("parse");

        let sem = program::lower(&prog).expect("lower");
        let generated = concir_codegen::generate_with_mode(&sem, concir_codegen::CodegenMode::Anchor)
            .expect("anchor codegen");
        assert!(generated.main_rs.contains("#![forbid(unsafe_code)]"));
        assert!(generated.main_rs.contains("pub(crate) struct Guarded_r_main__m"));
        assert!(generated.main_rs.contains("pub cnt: i64"));
        assert!(generated.main_rs.contains("pub(crate) struct MpscChannel<T>"));
        assert!(generated.main_rs.contains("/* @fn_begin(fn_main_worker) */"));
        assert_eq!(generated.map.mode, "anchor");
        assert_eq!(generated.map.o3_obligations.len(), 1);
        assert_eq!(generated.map.o3_obligations[0].anchor_id, "fn_main_worker");
        assert_eq!(generated.map.o3_obligations[0].target_field, "cnt");

        let impl_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "crate": "cir_generated",
                "states": [
                    {"id": 0, "initial": true, "terminal": false, "deadlock": false},
                    {"id": 1, "initial": false, "terminal": false, "deadlock": false, "held_locks": ["main::m"]},
                    {"id": 2, "initial": false, "terminal": false, "deadlock": false, "held_locks": ["main::m"]},
                    {"id": 3, "initial": false, "terminal": false, "deadlock": false},
                    {"id": 4, "initial": false, "terminal": true, "deadlock": false}
                ],
                "transitions": [
                    {"id": 0, "observable": true, "op": "mutex_lock", "resource": "main::m"},
                    {"id": 1, "observable": true, "op": "channel_send", "resource": "main::ch"},
                    {"id": 2, "observable": true, "op": "mutex_unlock", "resource": "main::m"},
                    {"id": 3, "observable": true, "op": "channel_recv", "resource": "main::ch"}
                ],
                "edges": [
                    {"from": 0, "to": 1, "transition": 0},
                    {"from": 1, "to": 2, "transition": 1},
                    {"from": 2, "to": 3, "transition": 2},
                    {"from": 3, "to": 4, "transition": 3}
                ],
                "purity_violations": [],
                "completed_functions": []
            }"#,
        )
        .expect("impl_net");

        let tmp = std::env::temp_dir().join(format!("concir_o3_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        concir_codegen::write_project(&tmp, &generated).expect("write project");

        // 1. Skeleton (no mutation yet) must fail O3_data_guard.
        let rep_missing = verify_refinement_with_project(
            &prog,
            &impl_net,
            None,
            Some(&generated.map),
            None,
            Some(&tmp),
        )
        .expect("verify missing");
        assert_eq!(rep_missing.outcome, "fail");
        assert!(!rep_missing.checks.data_guards);
        assert!(rep_missing.violations.iter().any(|v| v.obligation == "O3_data_guard"));

        // 2. Contradictory mutation (`cnt -= 1`) must fail O3_data_guard.
        let bad_main = generated.main_rs.replace(
            "let _ = &shared;",
            "let mut g = shared.r_main__m.lock().unwrap(); g.cnt -= 1;",
        );
        std::fs::write(tmp.join("src/main.rs"), &bad_main).expect("write bad");
        let rep_contra = verify_refinement_with_project(
            &prog,
            &impl_net,
            None,
            Some(&generated.map),
            None,
            Some(&tmp),
        )
        .expect("verify contradictory");
        assert_eq!(rep_contra.outcome, "fail");
        assert!(!rep_contra.checks.data_guards);

        // 3. Matching increment (`cnt += 1`) must pass all checks including O3_data_guard.
        let good_main = generated.main_rs.replace(
            "let _ = &shared;",
            "let mut g = shared.r_main__m.lock().unwrap(); g.cnt += 1;",
        );
        std::fs::write(tmp.join("src/main.rs"), &good_main).expect("write good");
        let rep_ok = verify_refinement_with_project(
            &prog,
            &impl_net,
            None,
            Some(&generated.map),
            None,
            Some(&tmp),
        )
        .expect("verify ok");
        assert_eq!(rep_ok.outcome, "pass", "expected pass: {rep_ok:?}");
        assert!(rep_ok.checks.data_guards);
        assert_eq!(rep_ok.check_statuses.get("data_guards").map(String::as_str), Some("pass"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn r1_rejects_empty_unknown_op_ambiguous_resource_and_cross_module_collision() {
        let prog: Program = serde_json::from_str(
            r#"{
                "program": "r1_mir_test",
                "version": "4.0.0",
                "entry": "main::main",
                "modules": [
                    {
                        "name": "main",
                        "provides": {"resources": [], "functions": ["main"]},
                        "requires": {"resources": ["mod_a::m", "mod_b::m"], "functions": ["mod_a::work", "mod_b::work"]},
                        "resources": [],
                        "protection": [],
                        "functions": [{
                            "name": "main",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "scope", "funcs": ["mod_a::work", "mod_b::work"]},
                                {"sid": "s2", "kind": "return"}
                            ]
                        }]
                    },
                    {
                        "name": "mod_a",
                        "provides": {"resources": ["m"], "functions": ["work"]},
                        "requires": {"resources": [], "functions": []},
                        "resources": [{"name": "m", "kind": "sync", "type": "Mutex", "mode": "Sync"}],
                        "protection": [],
                        "functions": [{
                            "name": "work",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "mutex_lock", "resource": "m"},
                                {"sid": "s2", "kind": "mutex_unlock", "resource": "m"},
                                {"sid": "s3", "kind": "return"}
                            ]
                        }]
                    },
                    {
                        "name": "mod_b",
                        "provides": {"resources": ["m"], "functions": ["work"]},
                        "requires": {"resources": [], "functions": []},
                        "resources": [{"name": "m", "kind": "sync", "type": "Mutex", "mode": "Sync"}],
                        "protection": [],
                        "functions": [{
                            "name": "work",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "mutex_lock", "resource": "m"},
                                {"sid": "s2", "kind": "mutex_unlock", "resource": "m"},
                                {"sid": "s3", "kind": "return"}
                            ]
                        }]
                    }
                ]
            }"#,
        )
        .expect("prog");

        // 1. Empty ImplNet is rejected as invalid (never vacuous pass).
        let empty_net = ImplNet::default();
        let rep_empty = verify_refinement_with_project(&prog, &empty_net, None, None, None, None)
            .expect("empty report");
        assert_eq!(rep_empty.outcome, "invalid");
        assert!(!rep_empty.impl_net_valid);
        assert!(!rep_empty.checks.weak_simulation);
        assert!(rep_empty.violations.iter().any(|v| v.kind == "invalid_impl_net"));

        // 2. Unknown sync op & ambiguous resource `m` cannot pass silently or project to tau.
        let bad_op_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "states": [
                    {"id": 0, "initial": true, "completed_functions": []},
                    {"id": 1, "completed_functions": []},
                    {"id": 2, "terminal": true, "completed_functions": ["cir_generated::mod_b::work"]}
                ],
                "transitions": [
                    {"id": 0, "observable": true, "op": "mystery_fence", "resource": "mod_a::m"},
                    {"id": 1, "observable": true, "op": "mutex_lock", "resource": "m"}
                ],
                "edges": [
                    {"from": 0, "to": 1, "transition": 0},
                    {"from": 1, "to": 2, "transition": 1}
                ]
            }"#,
        )
        .expect("bad_op_net");
        let rep_bad = verify_refinement_with_project(&prog, &bad_op_net, None, None, None, None)
            .expect("bad op report");
        assert_ne!(rep_bad.outcome, "pass");
        assert_eq!(rep_bad.check_statuses.get("data_guards").map(String::as_str), Some("not_run"));
        assert!(rep_bad.violations.iter().any(|v| v.kind == "unknown_sync_op"));
        assert!(rep_bad.violations.iter().any(|v| v.kind == "ambiguous_resource_mapping"));

        // 3. Cross-module function completion (`mod_b::work` must NOT satisfy `mod_a::work`),
        //    and per-state `And` evaluation rejects split states A & B.
        let contract: ContractSpec = serde_json::from_str(
            r#"{
                "name": "per_state_mod",
                "properties": [{"id": "dl", "kind": "deadlock_free"}],
                "preserved": [{
                    "kind": "reachable",
                    "description": "both work complete in same state",
                    "goal": {
                        "kind": "and",
                        "predicates": [
                            {"kind": "function_completed", "function": "mod_a::work"},
                            {"kind": "function_completed", "function": "mod_b::work"}
                        ]
                    }
                }]
            }"#,
        )
        .expect("contract");
        let split_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "states": [
                    {"id": 0, "initial": true, "completed_functions": ["cir_generated::mod_a::work"]},
                    {"id": 1, "completed_functions": ["cir_generated::mod_b::work"]},
                    {"id": 2, "terminal": true, "completed_functions": ["cir_generated::mod_b::work"]}
                ],
                "transitions": [
                    {"id": 0, "observable": true, "op": "mutex_lock", "resource": "mod_a::m"},
                    {"id": 1, "observable": true, "op": "mutex_unlock", "resource": "mod_a::m"}
                ],
                "edges": [
                    {"from": 0, "to": 1, "transition": 0},
                    {"from": 1, "to": 2, "transition": 1}
                ]
            }"#,
        )
        .expect("split_net");
        assert!(!completed_entry_matches("mod_a::work", "cir_generated::mod_b::work"));
        assert!(completed_entry_matches("mod_a::work", "cir_generated::mod_a::work"));
        let rep_split = verify_refinement_with_project(
            &prog,
            &split_net,
            Some(&contract),
            None,
            None,
            None,
        )
        .expect("split");
        assert!(!rep_split.checks.preserved_goals);
        assert!(rep_split.violations.iter().any(|v| v.kind == "missing_preserved_goal"));

        // 4. `Or` passes when one item is achieved; `FunctionCompletedAtLeast` checks counts;
        //    `HoldsAll` fails when locks are never jointly held and passes when jointly held;
        //    dangling transition id is `invalid`; truncated net is `unknown`; wrong resource fails.
        let or_contract: ContractSpec = serde_json::from_str(
            r#"{
                "name": "or_and_count_and_holds_all",
                "properties": [{"id": "dl", "kind": "deadlock_free"}],
                "preserved": [
                    {
                        "kind": "reachable",
                        "description": "either mod_a::work or mod_b::work",
                        "goal": {
                            "kind": "or",
                            "predicates": [
                                {"kind": "function_completed", "function": "mod_a::work"},
                                {"kind": "function_completed", "function": "mod_b::work"}
                            ]
                        }
                    },
                    {
                        "kind": "reachable",
                        "description": "mod_a::work completed twice",
                        "goal": {"kind": "function_completed_at_least", "function": "mod_a::work", "n": 2}
                    },
                    {
                        "kind": "reachable",
                        "description": "jointly holds mod_a::m and mod_b::m",
                        "goal": {"kind": "holds_all", "function": "mod_a::work", "resources": ["mod_a::m", "mod_b::m"]}
                    }
                ]
            }"#,
        )
        .expect("or_contract");

        // Insufficient count + non-joint locks -> both fail while `Or` passes.
        let half_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "states": [
                    {"id": 0, "initial": true, "held_locks": ["mod_a::m"], "completed_functions": ["cir_generated::mod_a::work"], "completed_function_counts": {"cir_generated::mod_a::work": 1}},
                    {"id": 1, "terminal": true, "held_locks": ["mod_b::m"], "completed_functions": ["cir_generated::mod_a::work"], "completed_function_counts": {"cir_generated::mod_a::work": 1}}
                ],
                "transitions": [{"id": 0, "observable": true, "op": "mutex_lock", "resource": "mod_a::m"}],
                "edges": [{"from": 0, "to": 1, "transition": 0}]
            }"#,
        )
        .expect("half_net");
        let rep_half = verify_refinement_with_project(&prog, &half_net, Some(&or_contract), None, None, None)
            .expect("half");
        assert!(!rep_half.checks.preserved_goals);
        assert_eq!(
            rep_half.violations.iter().filter(|v| v.kind == "missing_preserved_goal").count(),
            2,
            "expected count and holds_all failures only: {:?}",
            rep_half.violations
        );

        // Deduped completed_functions without counts + n=2 -> must report unknown, NOT fail or pass.
        let n2_only: ContractSpec = serde_json::from_str(
            r#"{
                "name": "n2",
                "properties": [],
                "preserved": [{"kind": "reachable", "description": "twice", "goal": {"kind": "function_completed_at_least", "function": "mod_a::work", "n": 2}}]
            }"#,
        ).unwrap();
        let dedup_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "states": [
                    {"id": 0, "initial": true, "completed_functions": ["cir_generated::mod_a::work"]},
                    {"id": 1, "terminal": true, "completed_functions": ["cir_generated::mod_a::work"]}
                ],
                "transitions": [{"id": 0, "observable": true, "op": "mutex_lock", "resource": "mod_a::m"}],
                "edges": [{"from": 0, "to": 1, "transition": 0}]
            }"#,
        ).unwrap();
        let rep_dedup = verify_refinement_with_project(&prog, &dedup_net, Some(&n2_only), None, None, None).unwrap();
        assert_eq!(rep_dedup.check_statuses.get("preserved_goals").map(String::as_str), Some("unknown"));
        assert_eq!(rep_dedup.outcome, "unknown");

        // Dangling transition reference -> invalid.
        let dangling_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "states": [{"id": 0, "initial": true}, {"id": 1, "terminal": true}],
                "transitions": [{"id": 0, "op": "tau"}],
                "edges": [{"from": 0, "to": 1, "transition": 999}]
            }"#,
        ).unwrap();
        let rep_dang = verify_refinement_with_project(&prog, &dangling_net, None, None, None, None).unwrap();
        assert_eq!(rep_dang.outcome, "invalid");

        // Truncated net -> unknown (never pass).
        let trunc_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "truncated": true,
                "states": [
                    {"id": 0, "initial": true, "completed_functions": ["cir_generated::mod_a::work"]},
                    {"id": 1, "terminal": true, "completed_functions": ["cir_generated::mod_a::work"]}
                ],
                "transitions": [{"id": 0, "observable": true, "op": "mutex_lock", "resource": "mod_a::m"}],
                "edges": [{"from": 0, "to": 1, "transition": 0}]
            }"#,
        ).unwrap();
        let rep_trunc = verify_refinement_with_project(&prog, &trunc_net, None, None, None, None).unwrap();
        assert_eq!(rep_trunc.outcome, "unknown");
    }

    #[test]
    fn r2_p0_2_lock_attribution_missing_evidence_initial_states_and_truncated_reachable() {
        let prog: Program = serde_json::from_str(
            r#"{
                "version": "4.0.0",
                "program": "lock_attr",
                "entry": "main::main",
                "modules": [{
                    "name": "main",
                    "provides": {"resources": ["a", "b"], "functions": ["main", "w1", "w2"]},
                    "requires": {"resources": [], "functions": []},
                    "resources": [
                        {"name": "a", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                        {"name": "b", "kind": "sync", "type": "Mutex", "mode": "Sync"}
                    ],
                    "protection": [],
                    "functions": [
                        {
                            "name": "main",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "scope", "funcs": ["w1", "w2"]},
                                {"sid": "s2", "kind": "return"}
                            ]
                        },
                        {
                            "name": "w1",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "mutex_lock", "resource": "a"},
                                {"sid": "s2", "kind": "mutex_unlock", "resource": "a"},
                                {"sid": "s3", "kind": "return"}
                            ]
                        },
                        {
                            "name": "w2",
                            "kind": "normal",
                            "body": [
                                {"sid": "s1", "kind": "mutex_lock", "resource": "b"},
                                {"sid": "s2", "kind": "mutex_unlock", "resource": "b"},
                                {"sid": "s3", "kind": "return"}
                            ]
                        }
                    ]
                }]
            }"#,
        )
        .expect("parse prog");

        let c_holds: ContractSpec = serde_json::from_str(
            r#"{
                "name": "holds_w1",
                "properties": [],
                "preserved": [{
                    "kind": "reachable",
                    "description": "w1 holds both",
                    "goal": {"kind": "holds_all", "function": "main::w1", "resources": ["main::a", "main::b"]}
                }]
            }"#,
        )
        .expect("c_holds");

        // Split net with `fn_def_path` infers `w1 -> a`, `w2 -> b`, so `holds_all(w1, [a, b])` fails.
        let split_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "states": [
                    {"id": 0, "initial": true, "held_locks": []},
                    {"id": 1, "held_locks": ["main::a"]},
                    {"id": 2, "held_locks": ["main::a", "main::b"]},
                    {"id": 3, "held_locks": ["main::a"]},
                    {"id": 4, "terminal": true, "held_locks": [], "completed_functions": ["main::w1", "main::w2"]}
                ],
                "transitions": [
                    {"id": 0, "observable": true, "op": "mutex_lock", "resource": "main::a", "fn_def_path": "main::w1"},
                    {"id": 1, "observable": true, "op": "mutex_lock", "resource": "main::b", "fn_def_path": "main::w2"},
                    {"id": 2, "observable": true, "op": "mutex_unlock", "resource": "main::b", "fn_def_path": "main::w2"},
                    {"id": 3, "observable": true, "op": "mutex_unlock", "resource": "main::a", "fn_def_path": "main::w1"}
                ],
                "edges": [
                    {"from": 0, "to": 1, "transition": 0},
                    {"from": 1, "to": 2, "transition": 1},
                    {"from": 2, "to": 3, "transition": 2},
                    {"from": 3, "to": 4, "transition": 3}
                ]
            }"#,
        )
        .expect("split_net");
        let rep_split = verify_refinement_with_project(&prog, &split_net, Some(&c_holds), None, None, None).unwrap();
        assert_eq!(rep_split.outcome, "fail");
        assert_eq!(rep_split.check_statuses.get("preserved_goals").map(String::as_str), Some("fail"));

        // Omitting `held_locks` & `lock_holders` on `always mutex_free(a)` must yield `unknown`.
        let no_ev_net: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "states": [
                    {"id": 0, "initial": true},
                    {"id": 1, "terminal": true}
                ],
                "transitions": [
                    {"id": 0, "observable": true, "op": "mutex_lock", "resource": "main::a", "fn_def_path": "main::w1"}
                ],
                "edges": [{"from": 0, "to": 1, "transition": 0}]
            }"#,
        )
        .expect("no_ev_net");
        let c_free: ContractSpec = serde_json::from_str(
            r#"{
                "name": "free_a",
                "properties": [],
                "preserved": [{"kind": "always", "description": "a free", "invariant": {"kind": "mutex_free", "resource": "main::a"}}]
            }"#,
        ).unwrap();
        let rep_no_ev = verify_refinement_with_project(&prog, &no_ev_net, Some(&c_free), None, None, None).unwrap();
        assert_eq!(rep_no_ev.outcome, "unknown");
        assert_eq!(rep_no_ev.check_statuses.get("preserved_goals").map(String::as_str), Some("unknown"));

        // Truncated Reachable goal without witness must yield `unknown` with zero `missing_preserved_goal`.
        let c_w1_done: ContractSpec = serde_json::from_str(
            r#"{
                "name": "w1_done",
                "properties": [],
                "preserved": [{"kind": "reachable", "description": "w1 finishes", "goal": {"kind": "function_completed", "function": "main::w1"}}]
            }"#,
        ).unwrap();
        let mut trunc_split = split_net.clone();
        trunc_split.truncated = true;
        trunc_split.states.truncate(2);
        trunc_split.edges.truncate(1);
        let rep_trunc = verify_refinement_with_project(&prog, &trunc_split, Some(&c_w1_done), None, None, None).unwrap();
        assert_eq!(rep_trunc.outcome, "unknown");
        assert!(!rep_trunc.violations.iter().any(|v| v.kind == "missing_preserved_goal"));
    }

    #[test]
    fn r3_no_synthetic_instance_duplicate_instance_id_and_property_obligations() {
        let prog: Program = serde_json::from_str(
            r#"{
                "version": "4.0.0",
                "program": "r3_attr",
                "entry": "main::main",
                "modules": [{
                    "name": "main",
                    "resources": [
                        {"name": "a", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                        {"name": "b", "kind": "sync", "type": "Mutex", "mode": "Sync"}
                    ],
                    "functions": [
                        {"name": "main", "kind": "normal", "body": [{"sid": "s1", "kind": "spawn", "func": "w1", "handle": "h1"}, {"sid": "s2", "kind": "join", "handle": "h1"}, {"sid": "s3", "kind": "return"}]},
                        {"name": "w1", "kind": "normal", "body": [
                            {"sid": "s1", "kind": "mutex_lock", "resource": "a"},
                            {"sid": "s2", "kind": "mutex_lock", "resource": "b"},
                            {"sid": "s3", "kind": "mutex_unlock", "resource": "b"},
                            {"sid": "s4", "kind": "mutex_unlock", "resource": "a"},
                            {"sid": "s5", "kind": "return"}
                        ]}
                    ]
                }]
            }"#,
        ).unwrap();

        let contract: ContractSpec = serde_json::from_str(
            r#"{
                "name": "r3_c",
                "properties": [
                    {"id": "dl", "kind": "deadlock_free"},
                    {"id": "no_joint", "kind": "safety", "invariant": {"kind": "never_holds_all", "function": "main::w1", "resources": ["main::a", "main::b"]}}
                ],
                "preserved": [
                    {"id": "joint", "kind": "reachable", "description": "joint", "goal": {"kind": "holds_all", "function": "main::w1", "resources": ["main::a", "main::b"]}}
                ]
            }"#,
        ).unwrap();

        // Missing lock_holders & empty single_instance_functions on same-fn two-lock net -> unknown!
        let missing_inst: ImplNet = serde_json::from_str(
            r#"{
                "schema": "concir-impl-net/1",
                "states": [
                    {"id": 0, "initial": true, "held_locks": []},
                    {"id": 1, "held_locks": ["main::a"]},
                    {"id": 2, "held_locks": ["main::a", "main::b"]},
                    {"id": 3, "held_locks": ["main::a"]},
                    {"id": 4, "terminal": true, "held_locks": [], "completed_functions": ["main::w1"]}
                ],
                "transitions": [
                    {"id": 0, "observable": true, "op": "mutex_lock", "resource": "main::a", "fn_def_path": "main::w1"},
                    {"id": 1, "observable": true, "op": "mutex_lock", "resource": "main::b", "fn_def_path": "main::w1"},
                    {"id": 2, "observable": true, "op": "mutex_unlock", "resource": "main::b", "fn_def_path": "main::w1"},
                    {"id": 3, "observable": true, "op": "mutex_unlock", "resource": "main::a", "fn_def_path": "main::w1"}
                ],
                "edges": [
                    {"from": 0, "to": 1, "transition": 0},
                    {"from": 1, "to": 2, "transition": 1},
                    {"from": 2, "to": 3, "transition": 2},
                    {"from": 3, "to": 4, "transition": 3}
                ]
            }"#,
        ).unwrap();
        let rep_miss = verify_refinement_with_project(&prog, &missing_inst, Some(&contract), None, None, None).unwrap();
        assert_eq!(rep_miss.outcome, "unknown", "{rep_miss:?}");

        // Explicit joint lock_holders -> `joint` passes and `no_joint` fails with obligation_results!
        let mut joint_explicit = missing_inst.clone();
        joint_explicit.states[2].lock_holders = Some(vec![ImplLockHolder {
            instance_id: Some("i1".into()),
            function: "main::w1".into(),
            held_locks: vec!["main::a".into(), "main::b".into()],
        }]);
        let rep_joint = verify_refinement_with_project(&prog, &joint_explicit, Some(&contract), None, None, None).unwrap();
        assert_eq!(rep_joint.outcome, "fail", "{rep_joint:?}");
        let nj = rep_joint.obligation_results.iter().find(|o| o.id == "no_joint").unwrap();
        assert_eq!(nj.status, "fail");
        assert_eq!(nj.scope, "impl");
        let j = rep_joint.obligation_results.iter().find(|o| o.id == "joint").unwrap();
        assert_eq!(j.status, "pass");

        // Duplicate instance_id in one state -> invalid!
        let mut dup_inst = missing_inst;
        dup_inst.states[2].lock_holders = Some(vec![
            ImplLockHolder { instance_id: Some("i1".into()), function: "main::w1".into(), held_locks: vec!["main::a".into()] },
            ImplLockHolder { instance_id: Some("i1".into()), function: "main::w1".into(), held_locks: vec!["main::b".into()] },
        ]);
        let rep_dup = verify_refinement_with_project(&prog, &dup_inst, Some(&contract), None, None, None).unwrap();
        assert_eq!(rep_dup.outcome, "invalid");
        assert!(!rep_dup.impl_net_valid);
    }
}
