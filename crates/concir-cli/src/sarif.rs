//! SARIF 2.1.0 projection for ConcIR verification and analysis reports.
//!
//! Preserves cross-thread counterexample traces as `codeFlows[].threadFlows[]`
//! and attaches formal soundness boundaries and degradation ledgers inside
//! `properties` so IDE and CI consumers never mistake `Unknown` or over-approximated
//! checks for exact passes.

use concir_core::loc::Location;
use concir_core::verdict::{DegradationReport, SoundnessBoundary, Verdict};
use concir_dialects::cs::MirFacts;
use concir_pn::{
    PnVerifyReport, RefinementReport, ResolvedBackendReport, ResolvedWitnessStep,
    StructuralInvariantReport, TimedAnalysisReport,
};
use concir_repair::{CodeAuditReport, CodeRefinementReport};
use concir_smt::DomainVerifyReport;
use serde_json::{json, Value};

const SARIF_SCHEMA: &str = "https://json.schemastore.org/sarif-2.1.0.json";
const SARIF_VERSION: &str = "2.1.0";

fn verdict_level(v: &Verdict) -> &'static str {
    match v {
        Verdict::Fail { .. } => "error",
        Verdict::Unknown { .. } => "warning",
        Verdict::Pass => "note",
    }
}

fn clamp_pos(n: u32) -> u32 {
    n.max(1)
}

fn collect_locations(
    loc: &Location,
    default_uri: Option<&str>,
    phys: &mut Option<Value>,
    logical: &mut Vec<Value>,
) {
    match loc {
        Location::Unknown => {}
        Location::RustSpan {
            file,
            line,
            col,
            end_line,
            end_col,
        } => {
            if phys.is_none() {
                *phys = Some(json!({
                    "artifactLocation": { "uri": file },
                    "region": {
                        "startLine": clamp_pos(*line),
                        "startColumn": clamp_pos(*col),
                        "endLine": clamp_pos((*end_line).max(*line)),
                        "endColumn": clamp_pos(*end_col),
                    }
                }));
            }
        }
        Location::DslSpan(span) => {
            if phys.is_none() {
                *phys = Some(json!({
                    "artifactLocation": { "uri": default_uri.unwrap_or("spec.cir") },
                    "region": {
                        "startLine": clamp_pos(span.line),
                        "startColumn": clamp_pos(span.col),
                        "endLine": clamp_pos(span.end_line.max(span.line)),
                        "endColumn": clamp_pos(span.end_col),
                    }
                }));
            }
        }
        Location::ReqTag { req_id, desc } => {
            logical.push(json!({
                "name": req_id,
                "fullyQualifiedName": desc.as_deref().unwrap_or(req_id.as_str()),
                "kind": "requirement",
            }));
        }
        Location::Named { label, child } => {
            logical.push(json!({
                "name": label,
                "kind": "scope",
            }));
            collect_locations(child, default_uri, phys, logical);
        }
        Location::Fused(children) => {
            for child in children {
                collect_locations(child, default_uri, phys, logical);
            }
        }
    }
}

fn location_to_sarif(loc: &Location, default_uri: Option<&str>) -> Value {
    let mut phys = None;
    let mut logical = Vec::new();
    collect_locations(loc, default_uri, &mut phys, &mut logical);
    let mut obj = serde_json::Map::new();
    obj.insert(
        "physicalLocation".to_string(),
        phys.unwrap_or_else(|| {
            json!({
                "artifactLocation": { "uri": default_uri.unwrap_or("spec.cir") }
            })
        }),
    );
    if !logical.is_empty() {
        obj.insert("logicalLocations".to_string(), Value::Array(logical));
    }
    Value::Object(obj)
}

fn rule_entry(id: &str, name: &str, description: &str) -> Value {
    json!({
        "id": id,
        "name": name,
        "shortDescription": { "text": description },
    })
}

fn make_result(
    rule_id: &str,
    level: &str,
    message: &str,
    loc: &Location,
    default_uri: Option<&str>,
    thread_flow_locs: Option<Vec<Value>>,
    properties: Option<Value>,
) -> Value {
    let mut res = json!({
        "ruleId": rule_id,
        "level": level,
        "message": { "text": message },
        "locations": [location_to_sarif(loc, default_uri)],
    });
    if let Some(steps) = thread_flow_locs
        && !steps.is_empty()
    {
        res["codeFlows"] = json!([{
            "threadFlows": [{
                "locations": steps
            }]
        }]);
    }
    if let Some(props) = properties {
        res["properties"] = props;
    }
    res
}

fn wrap_sarif(rules: Vec<Value>, results: Vec<Value>, properties: Value) -> Value {
    json!({
        "$schema": SARIF_SCHEMA,
        "version": SARIF_VERSION,
        "runs": [{
            "tool": {
                "driver": {
                    "name": "concir",
                    "version": env!("CARGO_PKG_VERSION"),
                    "rules": rules,
                }
            },
            "results": results,
            "properties": properties,
        }]
    })
}

fn witness_steps_to_thread_flow(steps: &[ResolvedWitnessStep], default_uri: &str) -> Vec<Value> {
    steps
        .iter()
        .enumerate()
        .map(|(idx, step)| {
            let mut loc = location_to_sarif(&step.loc, Some(default_uri));
            let name = step.transition_name.as_deref().unwrap_or(&step.external_id);
            let msg = match &step.delay {
                Some(delay) => format!("step {idx}: {name} (delay={delay})"),
                None => format!("step {idx}: {name}"),
            };
            loc["message"] = json!({ "text": msg });
            json!({ "location": loc })
        })
        .collect()
}

fn push_mir_findings(
    results: &mut Vec<Value>,
    facts: &MirFacts,
    default_uri: &str,
) {
    for p in facts.o1_purity.iter().filter(|p| !p.pure) {
        results.push(make_result(
            "concir/o1-purity",
            "error",
            &format!("impure hole '{}' violates O1 purity ({})", p.hole_id, p.chain.join(" -> ")),
            &p.loc,
            Some(default_uri),
            None,
            None,
        ));
    }
    for dg in &facts.o3_data_guards {
        if let Some(req) = &dg.required_lock
            && !dg.definitely_held_locks.contains(req)
        {
            results.push(make_result(
                "concir/o3-data-guard",
                "error",
                &format!(
                    "{:?} access to '{}' without holding required lock '{}'",
                    dg.access_kind, dg.field, req
                ),
                &dg.loc,
                Some(default_uri),
                None,
                None,
            ));
        }
    }
    for aw in &facts.lock_across_await {
        results.push(make_result(
            "concir/lock-across-await",
            "error",
            &format!(
                "function '{}' holds guard '{}' for '{}' across await suspension",
                aw.fn_name, aw.held_guard_type, aw.resource
            ),
            &aw.loc,
            Some(default_uri),
            None,
            None,
        ));
    }
    for tc in &facts.toctou_splits {
        results.push(make_result(
            "concir/toctou-split",
            "error",
            &format!(
                "function '{}' carries '{}' across lock split on '{}'",
                tc.fn_name, tc.carried_var, tc.resource
            ),
            &tc.loc,
            Some(default_uri),
            None,
            None,
        ));
    }
}

fn push_protocol_findings(results: &mut Vec<Value>, protocol: &PnVerifyReport, default_uri: &str) {
    let default_flow: Option<Vec<Value>> = protocol.witness_animations.first().map(|anim| {
        anim.steps
            .iter()
            .enumerate()
            .map(|(idx, step)| {
                let mut loc = location_to_sarif(&step.loc, Some(default_uri));
                loc["message"] = json!({
                    "text": format!("step {idx}: {} ({:?})", step.transition_name, step.label)
                });
                json!({ "location": loc })
            })
            .collect()
    });
    for row in &protocol.results {
        if row.deferred_to_smt || matches!(row.verdict, Verdict::Pass) {
            continue;
        }
        let (msg, loc, props) = match &row.verdict {
            Verdict::Fail { witness, loc } => (
                format!("{}: {} ({witness})", row.id, row.detail),
                loc,
                None,
            ),
            Verdict::Unknown { boundary, reason } => (
                format!("{}: {} ({reason})", row.id, row.detail),
                &row.loc,
                Some(json!({ "soundness_boundary": boundary })),
            ),
            Verdict::Pass => unreachable!(),
        };
        results.push(make_result(
            "concir/protocol",
            verdict_level(&row.verdict),
            &msg,
            loc,
            Some(default_uri),
            default_flow.clone(),
            props,
        ));
    }
}

fn push_refinement_findings(
    results: &mut Vec<Value>,
    refinement: &RefinementReport,
    default_uri: &str,
) {
    for v in &refinement.violations {
        let loc = v.locs.first().cloned().unwrap_or(Location::Unknown);
        let flow = if v.witness_actions.is_empty() {
            None
        } else {
            Some(
                v.witness_actions
                    .iter()
                    .enumerate()
                    .map(|(idx, act)| {
                        let step_loc = v.locs.get(idx).unwrap_or(&loc);
                        let mut s = location_to_sarif(step_loc, Some(default_uri));
                        s["message"] = json!({ "text": format!("step {idx}: {act}") });
                        json!({ "location": s })
                    })
                    .collect(),
            )
        };
        results.push(make_result(
            "concir/refinement",
            verdict_level(&refinement.verdict),
            &format!("{}: {}", v.kind, v.message),
            &loc,
            Some(default_uri),
            flow,
            None,
        ));
    }
    if refinement.violations.is_empty()
        && let Verdict::Unknown { boundary, reason } = &refinement.verdict
    {
        results.push(make_result(
            "concir/refinement",
            "warning",
            reason,
            &Location::Unknown,
            Some(default_uri),
            None,
            Some(json!({ "soundness_boundary": boundary })),
        ));
    }
}

fn push_domain_findings(results: &mut Vec<Value>, domain: &DomainVerifyReport, default_uri: &str) {
    for row in &domain.rows {
        if matches!(row.verdict, Verdict::Pass) {
            continue;
        }
        let (msg, loc, props) = match &row.verdict {
            Verdict::Fail { witness, loc } => (
                format!("{} in '{}': {witness}", row.rule_id, row.function),
                loc,
                None,
            ),
            Verdict::Unknown { boundary, reason } => (
                format!("{} in '{}': {reason}", row.rule_id, row.function),
                &row.loc,
                Some(json!({ "soundness_boundary": boundary })),
            ),
            Verdict::Pass => unreachable!(),
        };
        results.push(make_result(
            "concir/domain-smt",
            verdict_level(&row.verdict),
            &msg,
            loc,
            Some(default_uri),
            None,
            props,
        ));
    }
}

fn push_overall_unknown_if_empty(
    results: &mut Vec<Value>,
    overall: &Verdict,
    boundary: &SoundnessBoundary,
    default_uri: &str,
) {
    if results.is_empty()
        && let Verdict::Unknown { reason, .. } = overall
    {
        results.push(make_result(
            "concir/soundness-boundary",
            "warning",
            reason,
            &Location::Unknown,
            Some(default_uri),
            None,
            Some(json!({ "soundness_boundary": boundary })),
        ));
    }
}

fn standard_rules() -> Vec<Value> {
    vec![
        rule_entry("concir/o1-purity", "O1Purity", "Impure hole violates O1 purity"),
        rule_entry("concir/o3-data-guard", "O3DataGuard", "Unsynchronized shared field access"),
        rule_entry("concir/lock-across-await", "LockAcrossAwait", "Lock guard held across await suspension"),
        rule_entry("concir/toctou-split", "ToctouSplit", "State carried across lock release/reacquire"),
        rule_entry("concir/protocol", "ProtocolObligation", "Petri-net protocol obligation violation or unknown"),
        rule_entry("concir/refinement", "StutteringRefinement", "Stuttering refinement mismatch or unknown"),
        rule_entry("concir/domain-smt", "DomainInvariant", "SMT domain invariant failure or unknown"),
        rule_entry("concir/timed-analysis", "TimedStateClass", "Dense-time state-class check failure or unknown"),
        rule_entry("concir/backend", "PnBackend", "UniPN verification backend finding or unknown"),
        rule_entry("concir/soundness-boundary", "SoundnessBoundary", "Incomplete soundness boundary reported Unknown"),
    ]
}

pub fn from_code_audit(report: &CodeAuditReport, target_uri: &str) -> Value {
    let mut results = Vec::new();
    push_mir_findings(&mut results, &report.facts, target_uri);
    push_protocol_findings(&mut results, &report.protocol, target_uri);
    if let Some(domain) = &report.domain_smt {
        push_domain_findings(&mut results, domain, target_uri);
    }
    push_overall_unknown_if_empty(&mut results, &report.overall, &report.soundness_boundary, target_uri);
    wrap_sarif(
        standard_rules(),
        results,
        json!({
            "overall_verdict": report.overall,
            "soundness_boundary": report.soundness_boundary,
            "crate_name": report.crate_name,
        }),
    )
}

pub fn from_code_refinement(
    report: &CodeRefinementReport,
    spec_uri: &str,
    crate_uri: &str,
) -> Value {
    let mut results = Vec::new();
    push_mir_findings(&mut results, &report.facts, crate_uri);
    push_refinement_findings(&mut results, &report.refinement, spec_uri);
    push_domain_findings(&mut results, &report.domain_smt, crate_uri);
    push_overall_unknown_if_empty(&mut results, &report.overall, &report.soundness_boundary, crate_uri);
    wrap_sarif(
        standard_rules(),
        results,
        json!({
            "overall_verdict": report.overall,
            "soundness_boundary": report.soundness_boundary,
        }),
    )
}

pub fn from_verify_design(
    overall: &Verdict,
    protocol: &PnVerifyReport,
    refinement: Option<&RefinementReport>,
    domain: &DomainVerifyReport,
    spec_uri: &str,
) -> Value {
    let mut results = Vec::new();
    push_protocol_findings(&mut results, protocol, spec_uri);
    if let Some(ref_rep) = refinement {
        push_refinement_findings(&mut results, ref_rep, spec_uri);
    }
    push_domain_findings(&mut results, domain, spec_uri);
    push_overall_unknown_if_empty(&mut results, overall, &protocol.boundary, spec_uri);
    wrap_sarif(
        standard_rules(),
        results,
        json!({
            "overall_verdict": overall,
            "soundness_boundary": protocol.boundary,
        }),
    )
}

pub fn from_analyze_pn(
    target: &str,
    invariants: Option<&StructuralInvariantReport>,
    timed: Option<&TimedAnalysisReport>,
    backend: Option<&ResolvedBackendReport>,
    spec_uri: &str,
) -> Value {
    let mut results = Vec::new();
    let mut degradations = DegradationReport::empty();
    let mut boundary = SoundnessBoundary::complete();

    if let Some(inv) = invariants {
        degradations.merge(inv.degradations.clone());
        if !inv.boundary.complete {
            boundary = inv.boundary.clone();
        }
        if !inv.complete {
            results.push(make_result(
                "concir/soundness-boundary",
                "warning",
                "structural invariant computation was incomplete",
                &Location::Unknown,
                Some(spec_uri),
                None,
                Some(json!({
                    "soundness_boundary": inv.boundary,
                    "degradations": inv.degradations,
                })),
            ));
        }
    }
    if let Some(t) = timed {
        degradations.merge(t.degradations.clone());
        if !t.boundary.complete {
            boundary = t.boundary.clone();
        }
        if !matches!(t.verdict, Verdict::Pass) {
            let (msg, loc) = match &t.verdict {
                Verdict::Fail { witness, loc } => (witness.as_str(), loc.clone()),
                Verdict::Unknown { reason, .. } => (reason.as_str(), Location::Unknown),
                Verdict::Pass => unreachable!(),
            };
            results.push(make_result(
                "concir/timed-analysis",
                verdict_level(&t.verdict),
                msg,
                &loc,
                Some(spec_uri),
                Some(witness_steps_to_thread_flow(&t.witness, spec_uri)),
                Some(json!({
                    "soundness_boundary": t.boundary,
                    "degradations": t.degradations,
                })),
            ));
        }
    }
    if let Some(b) = backend {
        degradations.merge(b.degradations.clone());
        if !matches!(b.verdict, Verdict::Pass) {
            let (msg, loc) = match &b.verdict {
                Verdict::Fail { witness, loc } => (witness.as_str(), loc.clone()),
                Verdict::Unknown { reason, .. } => (reason.as_str(), Location::Unknown),
                Verdict::Pass => unreachable!(),
            };
            results.push(make_result(
                "concir/backend",
                verdict_level(&b.verdict),
                msg,
                &loc,
                Some(spec_uri),
                Some(witness_steps_to_thread_flow(&b.witness, spec_uri)),
                Some(json!({ "degradations": b.degradations })),
            ));
        }
    }

    wrap_sarif(
        standard_rules(),
        results,
        json!({
            "target": target,
            "soundness_boundary": boundary,
            "degradations": degradations,
        }),
    )
}
