//! Suite 1: Requirement -> Net (`req_to_net`, 11 benchmark cases).

use std::fs;
use std::path::Path;
use std::time::Instant;

use concir_core::interfaces::ActionLabel;
use concir_core::loc::{FileId, Location};
use concir_core::verdict::Verdict;
use concir_dsl::parse_str;
use concir_passes::{lower_design_to_pn, lower_req_to_pn};
use concir_pn::{
    analyze_structural_invariants, analyze_timed_state_classes, check_pn_refinement, explore_pn,
    to_universal_model, verify_pn_obligations, AlphabetFilter, ArcDir, ExplorationBounds,
    PlaceRole, PnModule, Profile, RefinementConfig, RwFootprint,
};
use concir_repair::{repair_lock_order, AutoRepairOutcome};
use serde::{Deserialize, Serialize};

use super::{check_all_codecs, profile_names, CodecCheckSummary, SYNC_BENCHMARKS};

/// Measured record for one Requirement -> Net benchmark case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReqToNetEntry {
    pub id: String,
    pub source: String,
    pub category: String,
    pub expected: String,
    pub actual: String,
    pub matched: bool,
    pub req_places: usize,
    pub req_transitions: usize,
    pub req_arcs: usize,
    pub req_states: usize,
    pub design_places: usize,
    pub design_transitions: usize,
    pub design_arcs: usize,
    pub design_states: usize,
    pub universal_profiles: Vec<String>,
    pub p_semiflows: usize,
    pub t_semiflows: usize,
    pub proven_bounds: usize,
    pub refinement_verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop0_fixed: Option<bool>,
    pub codecs: Vec<CodecCheckSummary>,
    pub elapsed_ms: u64,
}

/// Run all 11 Requirement -> Net correspondence cases.
pub fn run_req_to_net_suite(root: &Path) -> Result<Vec<ReqToNetEntry>, String> {
    let bounds = ExplorationBounds {
        max_states: 10_000,
        max_depth: 64,
    };
    let mut entries = Vec::with_capacity(11);

    for file in SYNC_BENCHMARKS {
        entries.push(run_positive_sync(root, file, bounds)?);
    }
    entries.push(run_positive_timed_watchdog());
    entries.push(run_neg_abba_deadlock(root, bounds)?);
    entries.push(run_neg_refinement(
        root,
        "neg_wrong_milestone_order",
        "benchmarks/req_to_net/neg_wrong_milestone_order.cir",
        "unexpected_milestone_order",
        bounds,
    )?);
    entries.push(run_neg_refinement(
        root,
        "neg_broken_gluing",
        "benchmarks/req_to_net/neg_broken_gluing.cir",
        "gluing_violation",
        bounds,
    )?);
    entries.push(run_neg_refinement(
        root,
        "neg_missing_milestone",
        "benchmarks/req_to_net/neg_missing_milestone.cir",
        "missing_milestone_capability",
        bounds,
    )?);

    Ok(entries)
}

fn verdict_tag(v: &Verdict) -> &'static str {
    match v {
        Verdict::Pass => "pass",
        Verdict::Fail { .. } => "fail",
        Verdict::Unknown { .. } => "unknown",
    }
}

fn run_positive_sync(
    root: &Path,
    file: &str,
    bounds: ExplorationBounds,
) -> Result<ReqToNetEntry, String> {
    let start = Instant::now();
    let rel = format!("examples/{file}");
    let src = fs::read_to_string(root.join(&rel))
        .map_err(|e| format!("failed reading '{rel}': {e}"))?;
    let unit = parse_str(&src, FileId(0))
        .map_err(|d| format!("failed parsing '{rel}': {d:?}"))?;
    let spec = unit
        .specs
        .first()
        .ok_or_else(|| format!("no spec block in '{rel}'"))?;
    let design = unit
        .designs
        .first()
        .ok_or_else(|| format!("no design block in '{rel}'"))?;

    let pn_req = lower_req_to_pn(spec).map_err(|e| format!("lower_req '{rel}': {e:?}"))?;
    let req_graph = explore_pn(&pn_req, bounds);
    let req_rep = verify_pn_obligations(&pn_req, &req_graph, &spec.verifies);

    let pn_design =
        lower_design_to_pn(design, Some(spec)).map_err(|e| format!("lower_design '{rel}': {e:?}"))?;
    let des_graph = explore_pn(&pn_design, bounds);
    let des_rep = verify_pn_obligations(&pn_design, &des_graph, &design.verifies);

    let ref_cfg = RefinementConfig {
        alphabet_filter: AlphabetFilter::MilestoneOnly,
        gluing_rules: pn_design.envelope.gluing.clone(),
        ..RefinementConfig::default()
    };
    let ref_rep = check_pn_refinement(&pn_req, &pn_design, &ref_cfg, bounds);
    let inv = analyze_structural_invariants(&pn_design, 100_000);
    let (model, _) = to_universal_model(&pn_design);
    let codecs = check_all_codecs(&pn_design);
    let all_codecs_ok = codecs.iter().all(|c| c.ok);

    let matched = matches!(req_rep.overall, Verdict::Pass)
        && matches!(des_rep.overall, Verdict::Pass)
        && matches!(ref_rep.verdict, Verdict::Pass)
        && inv.complete
        && all_codecs_ok;

    let actual = format!(
        "req={},design={},ref={},inv={},codecs={}/{}",
        verdict_tag(&req_rep.overall),
        verdict_tag(&des_rep.overall),
        verdict_tag(&ref_rep.verdict),
        if inv.complete { "ok" } else { "inc" },
        codecs.iter().filter(|c| c.ok).count(),
        codecs.len()
    );

    Ok(ReqToNetEntry {
        id: file.trim_end_matches(".cir").to_string(),
        source: rel,
        category: "positive_sync".to_string(),
        expected: "pass_refinement_and_codecs".to_string(),
        actual,
        matched,
        req_places: pn_req.places.len(),
        req_transitions: pn_req.transitions.len(),
        req_arcs: pn_req.arcs.len(),
        req_states: req_graph.states.len(),
        design_places: pn_design.places.len(),
        design_transitions: pn_design.transitions.len(),
        design_arcs: pn_design.arcs.len(),
        design_states: des_graph.states.len(),
        universal_profiles: profile_names(&model),
        p_semiflows: inv.p_semiflows.len(),
        t_semiflows: inv.t_semiflows.len(),
        proven_bounds: inv.place_upper_bounds.len(),
        refinement_verdict: verdict_tag(&ref_rep.verdict).to_string(),
        timed_verdict: None,
        loop0_fixed: None,
        codecs,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

fn run_positive_timed_watchdog() -> ReqToNetEntry {
    let start = Instant::now();
    let mut net = PnModule::new("timed_watchdog", [Profile::Pt, Profile::Time]);
    let p_idle = net.add_place("idle", PlaceRole::Control, None, 1, None, Location::Unknown);
    let p_armed = net.add_place("armed", PlaceRole::Control, None, 0, None, Location::Unknown);
    let p_done = net.add_place("done", PlaceRole::ControlEnd, None, 0, None, Location::Unknown);
    let t_arm = net.add_transition(
        "arm",
        ActionLabel::Milestone("armed".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        Location::Unknown,
    );
    let t_finish = net.add_transition(
        "finish",
        ActionLabel::FnComplete("watchdog".into()),
        None,
        Vec::new(),
        RwFootprint::default(),
        Location::Unknown,
    );
    net.transitions[t_arm].time_window = Some((1, 3));
    net.transitions[t_finish].time_window = Some((1, 2));
    net.add_arc(p_idle, t_arm, ArcDir::In, 1);
    net.add_arc(p_armed, t_arm, ArcDir::Out, 1);
    net.add_arc(p_armed, t_finish, ArcDir::In, 1);
    net.add_arc(p_done, t_finish, ArcDir::Out, 1);

    let timed = analyze_timed_state_classes(&net, 10_000);
    let inv = analyze_structural_invariants(&net, 10_000);
    let (model, _) = to_universal_model(&net);
    let codecs = check_all_codecs(&net);

    let exact_timed_ok = codecs.iter().all(|c| {
        if !c.ok {
            return false;
        }
        match c.format.as_str() {
            "tina" | "romeo" | "oris" => c.approx == "exact",
            "pnml" | "lola" | "tapaal" => c.approx == "over_approx",
            _ => true,
        }
    });

    let matched = timed.verdict == Verdict::Pass && inv.complete && exact_timed_ok;
    let actual = format!(
        "timed={},classes={},codecs={}/{}",
        verdict_tag(&timed.verdict),
        timed.state_classes,
        codecs.iter().filter(|c| c.ok).count(),
        codecs.len()
    );

    ReqToNetEntry {
        id: "timed_watchdog".to_string(),
        source: "programmatic:timed_watchdog".to_string(),
        category: "positive_timed".to_string(),
        expected: "timed_pass_exact_gtspn_codecs".to_string(),
        actual,
        matched,
        req_places: net.places.len(),
        req_transitions: net.transitions.len(),
        req_arcs: net.arcs.len(),
        req_states: timed.distinct_markings,
        design_places: net.places.len(),
        design_transitions: net.transitions.len(),
        design_arcs: net.arcs.len(),
        design_states: timed.state_classes,
        universal_profiles: profile_names(&model),
        p_semiflows: inv.p_semiflows.len(),
        t_semiflows: inv.t_semiflows.len(),
        proven_bounds: inv.place_upper_bounds.len(),
        refinement_verdict: "n/a".to_string(),
        timed_verdict: Some(verdict_tag(&timed.verdict).to_string()),
        loop0_fixed: None,
        codecs,
        elapsed_ms: start.elapsed().as_millis() as u64,
    }
}

fn run_neg_abba_deadlock(
    root: &Path,
    bounds: ExplorationBounds,
) -> Result<ReqToNetEntry, String> {
    let start = Instant::now();
    let rel = "benchmarks/req_to_net/neg_abba_deadlock.cir";
    let src = fs::read_to_string(root.join(rel))
        .map_err(|e| format!("failed reading '{rel}': {e}"))?;
    let unit = parse_str(&src, FileId(0))
        .map_err(|d| format!("failed parsing '{rel}': {d:?}"))?;
    let spec = unit
        .specs
        .first()
        .ok_or_else(|| format!("no spec block in '{rel}'"))?;
    let design = unit
        .designs
        .first()
        .ok_or_else(|| format!("no design block in '{rel}'"))?;

    let pn_req = lower_req_to_pn(spec).map_err(|e| format!("lower_req '{rel}': {e:?}"))?;
    let req_graph = explore_pn(&pn_req, bounds);
    let req_rep = verify_pn_obligations(&pn_req, &req_graph, &spec.verifies);

    let pn_design =
        lower_design_to_pn(design, Some(spec)).map_err(|e| format!("lower_design '{rel}': {e:?}"))?;
    let des_graph = explore_pn(&pn_design, bounds);
    let des_rep = verify_pn_obligations(&pn_design, &des_graph, &design.verifies);
    let ref_cfg = RefinementConfig {
        alphabet_filter: AlphabetFilter::MilestoneOnly,
        gluing_rules: pn_design.envelope.gluing.clone(),
        ..RefinementConfig::default()
    };
    let ref_rep = check_pn_refinement(&pn_req, &pn_design, &ref_cfg, bounds);

    let inv = analyze_structural_invariants(&pn_design, 100_000);
    let (model, _) = to_universal_model(&pn_design);
    let codecs = check_all_codecs(&pn_design);

    let repair = repair_lock_order(&unit, bounds);
    let loop0_fixed = matches!(
        repair,
        AutoRepairOutcome::Fixed {
            preservation_safe: true,
            ..
        }
    );

    let matched = matches!(req_rep.overall, Verdict::Pass)
        && matches!(des_rep.overall, Verdict::Fail { .. })
        && loop0_fixed;
    let actual = format!(
        "req={},design={},ref={},loop0_fixed={loop0_fixed}",
        verdict_tag(&req_rep.overall),
        verdict_tag(&des_rep.overall),
        verdict_tag(&ref_rep.verdict)
    );

    Ok(ReqToNetEntry {
        id: "neg_abba_deadlock".to_string(),
        source: rel.to_string(),
        category: "negative_req_design".to_string(),
        expected: "deadlock_and_loop0_fixed".to_string(),
        actual,
        matched,
        req_places: pn_req.places.len(),
        req_transitions: pn_req.transitions.len(),
        req_arcs: pn_req.arcs.len(),
        req_states: req_graph.states.len(),
        design_places: pn_design.places.len(),
        design_transitions: pn_design.transitions.len(),
        design_arcs: pn_design.arcs.len(),
        design_states: des_graph.states.len(),
        universal_profiles: profile_names(&model),
        p_semiflows: inv.p_semiflows.len(),
        t_semiflows: inv.t_semiflows.len(),
        proven_bounds: inv.place_upper_bounds.len(),
        refinement_verdict: verdict_tag(&ref_rep.verdict).to_string(),
        timed_verdict: None,
        loop0_fixed: Some(loop0_fixed),
        codecs,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

fn run_neg_refinement(
    root: &Path,
    id: &str,
    rel: &str,
    expected_kind: &str,
    bounds: ExplorationBounds,
) -> Result<ReqToNetEntry, String> {
    let start = Instant::now();
    let src = fs::read_to_string(root.join(rel))
        .map_err(|e| format!("failed reading '{rel}': {e}"))?;
    let unit = parse_str(&src, FileId(0))
        .map_err(|d| format!("failed parsing '{rel}': {d:?}"))?;
    let spec = unit
        .specs
        .first()
        .ok_or_else(|| format!("no spec block in '{rel}'"))?;
    let design = unit
        .designs
        .first()
        .ok_or_else(|| format!("no design block in '{rel}'"))?;

    let pn_req = lower_req_to_pn(spec).map_err(|e| format!("lower_req '{rel}': {e:?}"))?;
    let pn_design =
        lower_design_to_pn(design, Some(spec)).map_err(|e| format!("lower_design '{rel}': {e:?}"))?;
    let req_graph = explore_pn(&pn_req, bounds);
    let des_graph = explore_pn(&pn_design, bounds);
    let cfg = RefinementConfig {
        alphabet_filter: AlphabetFilter::MilestoneOnly,
        gluing_rules: pn_design.envelope.gluing.clone(),
        ..RefinementConfig::default()
    };
    let ref_rep = check_pn_refinement(&pn_req, &pn_design, &cfg, bounds);
    let inv = analyze_structural_invariants(&pn_design, 100_000);
    let (model, _) = to_universal_model(&pn_design);
    let codecs = check_all_codecs(&pn_design);

    let has_expected = ref_rep.violations.iter().any(|v| v.kind == expected_kind);
    let matched = matches!(ref_rep.verdict, Verdict::Fail { .. }) && has_expected;
    let actual_kinds: Vec<&str> = ref_rep.violations.iter().map(|v| v.kind.as_str()).collect();
    let actual = if actual_kinds.is_empty() {
        verdict_tag(&ref_rep.verdict).to_string()
    } else {
        actual_kinds.join(",")
    };

    Ok(ReqToNetEntry {
        id: id.to_string(),
        source: rel.to_string(),
        category: "negative_req_design".to_string(),
        expected: expected_kind.to_string(),
        actual,
        matched,
        req_places: pn_req.places.len(),
        req_transitions: pn_req.transitions.len(),
        req_arcs: pn_req.arcs.len(),
        req_states: req_graph.states.len(),
        design_places: pn_design.places.len(),
        design_transitions: pn_design.transitions.len(),
        design_arcs: pn_design.arcs.len(),
        design_states: des_graph.states.len(),
        universal_profiles: profile_names(&model),
        p_semiflows: inv.p_semiflows.len(),
        t_semiflows: inv.t_semiflows.len(),
        proven_bounds: inv.place_upper_bounds.len(),
        refinement_verdict: verdict_tag(&ref_rep.verdict).to_string(),
        timed_verdict: None,
        loop0_fixed: None,
        codecs,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}
