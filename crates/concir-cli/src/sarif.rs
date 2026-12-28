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

/// Convert a filesystem path to an RFC 3986 URI for SARIF `artifactLocation.uri`.
fn path_to_sarif_uri(raw: &str) -> String {
    let mut normalized = raw.replace('\\', "/");
    if let Some(rest) = normalized.strip_prefix("//?/") {
        normalized = rest.to_string();
    }
    let bytes = normalized.as_bytes();
    let is_windows_abs =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/';
    let is_posix_abs = normalized.starts_with('/') && !normalized.starts_with("//");
    let mut encoded = String::with_capacity(normalized.len() + 16);
    for &b in normalized.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/' | b':');
        if keep {
            encoded.push(b as char);
        } else {
            encoded.push('%');
            encoded.push(hex_digit(b >> 4));
            encoded.push(hex_digit(b & 0x0f));
        }
    }
    if is_windows_abs {
        format!("file:///{encoded}")
    } else if is_posix_abs {
        format!("file://{encoded}")
    } else {
        encoded
    }
}

fn hex_digit(v: u8) -> char {
    match v {
        0..=9 => (b'0' + v) as char,
        10..=15 => (b'A' + (v - 10)) as char,
        _ => '0',
    }
}

fn collect_locations(
    loc: &Location,
    dsl_uri: Option<&str>,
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
                let s_line = clamp_pos(*line);
                let s_col = clamp_pos(*col);
                let e_line = clamp_pos((*end_line).max(*line));
                let e_col = if e_line <= s_line {
                    clamp_pos(*end_col).max(s_col)
                } else {
                    clamp_pos(*end_col)
                };
                *phys = Some(json!({
                    "artifactLocation": { "uri": path_to_sarif_uri(file) },
                    "region": {
                        "startLine": s_line,
                        "startColumn": s_col,
                        "endLine": e_line,
                        "endColumn": e_col,
                    }
                }));
            }
        }
        Location::DslSpan(span) => {
            if phys.is_none() {
                let s_line = clamp_pos(span.line);
                let s_col = clamp_pos(span.col);
                let e_line = clamp_pos(span.end_line.max(span.line));
                let e_col = if e_line <= s_line {
                    clamp_pos(span.end_col).max(s_col)
                } else {
                    clamp_pos(span.end_col)
                };
                *phys = Some(json!({
                    "artifactLocation": { "uri": path_to_sarif_uri(dsl_uri.unwrap_or("spec.cir")) },
                    "region": {
                        "startLine": s_line,
                        "startColumn": s_col,
                        "endLine": e_line,
                        "endColumn": e_col,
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
            collect_locations(child, dsl_uri, phys, logical);
        }
        Location::Fused(children) => {
            for child in children {
                collect_locations(child, dsl_uri, phys, logical);
            }
        }
    }
}

fn location_to_sarif(loc: &Location, dsl_uri: Option<&str>, fallback_uri: &str) -> Value {
    let mut phys = None;
    let mut logical = Vec::new();
    collect_locations(loc, dsl_uri, &mut phys, &mut logical);
    let mut obj = serde_json::Map::new();
    obj.insert(
        "physicalLocation".to_string(),
        phys.unwrap_or_else(|| {
            json!({
                "artifactLocation": { "uri": path_to_sarif_uri(fallback_uri) }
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

#[allow(clippy::too_many_arguments)]
fn make_result(
    rule_id: &str,
    level: &str,
    message: &str,
    loc: &Location,
    dsl_uri: Option<&str>,
    fallback_uri: &str,
    thread_flow_locs: Option<Vec<Value>>,
    properties: Option<Value>,
) -> Value {
    let mut res = json!({
        "ruleId": rule_id,
        "level": level,
        "message": { "text": message },
        "locations": [location_to_sarif(loc, dsl_uri, fallback_uri)],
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

fn merge_boundary(target: &mut SoundnessBoundary, other: &SoundnessBoundary) {
    if !other.complete {
        target.complete = false;
        for r in &other.reasons {
            target.push_reason(r.kind.clone(), r.detail.clone(), r.loc.clone());
        }
    }
}

fn merge_verdict_boundary(target: &mut SoundnessBoundary, v: &Verdict, fallback_kind: &str) {
    if let Verdict::Unknown { boundary, reason } = v {
        if !boundary.complete {
            merge_boundary(target, boundary);
        } else {
            target.push_reason(fallback_kind.to_string(), reason.clone(), Location::Unknown);
        }
    }
}

fn witness_steps_to_thread_flow(
    steps: &[ResolvedWitnessStep],
    dsl_uri: Option<&str>,
    fallback_uri: &str,
) -> Vec<Value> {
    steps
        .iter()
        .enumerate()
        .map(|(idx, step)| {
            let mut loc = location_to_sarif(&step.loc, dsl_uri, fallback_uri);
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
    dsl_uri: Option<&str>,
    crate_uri: &str,
) {
    for p in facts.o1_purity.iter().filter(|p| !p.pure) {
        results.push(make_result(
            "concir/o1-purity",
            "error",
            &format!("impure hole '{}' violates O1 purity ({})", p.hole_id, p.chain.join(" -> ")),
            &p.loc,
            dsl_uri,
            crate_uri,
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
                dsl_uri,
                crate_uri,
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
            dsl_uri,
            crate_uri,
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
            dsl_uri,
            crate_uri,
            None,
            None,
        ));
    }
}

fn push_protocol_findings(
    results: &mut Vec<Value>,
    protocol: &PnVerifyReport,
    dsl_uri: Option<&str>,
    fallback_uri: &str,
) {
    for row in &protocol.results {
        if row.deferred_to_smt || matches!(row.verdict, Verdict::Pass) {
            continue;
        }
        let row_flow = if row.witness_steps.is_empty() {
            None
        } else {
            Some(
                row.witness_steps
                    .iter()
                    .enumerate()
                    .map(|(idx, step)| {
                        let mut loc = location_to_sarif(&step.loc, dsl_uri, fallback_uri);
                        loc["message"] = json!({
                            "text": format!("step {idx}: {} ({:?})", step.transition_name, step.label)
                        });
                        json!({ "location": loc })
                    })
                    .collect(),
            )
        };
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
            dsl_uri,
            fallback_uri,
            row_flow,
            props,
        ));
    }
}

fn push_refinement_findings(
    results: &mut Vec<Value>,
    refinement: &RefinementReport,
    dsl_uri: Option<&str>,
    fallback_uri: &str,
) {
    for v in &refinement.violations {
        let loc = v
            .locs
            .last()
            .or_else(|| v.locs.first())
            .cloned()
            .unwrap_or(Location::Unknown);
        let flow = if !v.witness_steps.is_empty() {
            Some(
                v.witness_steps
                    .iter()
                    .enumerate()
                    .map(|(idx, step)| {
                        let mut s = location_to_sarif(&step.loc, dsl_uri, fallback_uri);
                        s["message"] = json!({
                            "text": format!("step {idx}: {} ({:?})", step.transition_name, step.label)
                        });
                        json!({ "location": s })
                    })
                    .collect(),
            )
        } else if !v.witness_actions.is_empty() {
            Some(
                v.witness_actions
                    .iter()
                    .enumerate()
                    .map(|(idx, act)| {
                        let step_loc = v.locs.get(idx).unwrap_or(&loc);
                        let mut s = location_to_sarif(step_loc, dsl_uri, fallback_uri);
                        s["message"] = json!({ "text": format!("step {idx}: {act}") });
                        json!({ "location": s })
                    })
                    .collect(),
            )
        } else {
            None
        };
        results.push(make_result(
            "concir/refinement",
            verdict_level(&refinement.verdict),
            &format!("{}: {}", v.kind, v.message),
            &loc,
            dsl_uri,
            fallback_uri,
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
            dsl_uri,
            fallback_uri,
            None,
            Some(json!({ "soundness_boundary": boundary })),
        ));
    }
}

fn push_domain_findings(
    results: &mut Vec<Value>,
    domain: &DomainVerifyReport,
    dsl_uri: Option<&str>,
    fallback_uri: &str,
) {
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
            dsl_uri,
            fallback_uri,
            None,
            props,
        ));
    }
}

fn push_overall_unknown_if_empty(
    results: &mut Vec<Value>,
    overall: &Verdict,
    boundary: &SoundnessBoundary,
    dsl_uri: Option<&str>,
    fallback_uri: &str,
) {
    if results.is_empty()
        && let Verdict::Unknown { reason, .. } = overall
    {
        results.push(make_result(
            "concir/soundness-boundary",
            "warning",
            reason,
            &Location::Unknown,
            dsl_uri,
            fallback_uri,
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

pub fn from_code_audit(
    report: &CodeAuditReport,
    target_uri: &str,
    contract_uri: Option<&str>,
) -> Value {
    let mut boundary = report.soundness_boundary.clone();
    merge_boundary(&mut boundary, &report.protocol.boundary);
    if let Some(domain) = &report.domain_smt {
        merge_verdict_boundary(&mut boundary, &domain.overall, "smt_unknown");
        for row in &domain.rows {
            merge_verdict_boundary(&mut boundary, &row.verdict, "smt_unknown");
        }
    }
    merge_verdict_boundary(&mut boundary, &report.overall, "audit_unknown");

    let mut results = Vec::new();
    push_mir_findings(&mut results, &report.facts, contract_uri, target_uri);
    push_protocol_findings(&mut results, &report.protocol, contract_uri, target_uri);
    if let Some(domain) = &report.domain_smt {
        push_domain_findings(&mut results, domain, contract_uri, target_uri);
    }
    push_overall_unknown_if_empty(&mut results, &report.overall, &boundary, contract_uri, target_uri);
    wrap_sarif(
        standard_rules(),
        results,
        json!({
            "overall_verdict": report.overall,
            "soundness_boundary": boundary,
            "crate_name": report.crate_name,
        }),
    )
}

pub fn from_code_refinement(
    report: &CodeRefinementReport,
    spec_uri: &str,
    crate_uri: &str,
) -> Value {
    let mut boundary = report.soundness_boundary.clone();
    merge_verdict_boundary(&mut boundary, &report.refinement.verdict, "refinement_unknown");
    if !report.refinement.complete && boundary.complete {
        boundary.push_reason(
            "refinement_incomplete",
            "refinement exploration was incomplete",
            Location::Unknown,
        );
    }
    merge_verdict_boundary(&mut boundary, &report.domain_smt.overall, "smt_unknown");
    for row in &report.domain_smt.rows {
        merge_verdict_boundary(&mut boundary, &row.verdict, "smt_unknown");
    }
    merge_verdict_boundary(&mut boundary, &report.overall, "refinement_unknown");

    let mut results = Vec::new();
    push_mir_findings(&mut results, &report.facts, Some(spec_uri), crate_uri);
    push_refinement_findings(&mut results, &report.refinement, Some(spec_uri), crate_uri);
    push_domain_findings(&mut results, &report.domain_smt, Some(spec_uri), crate_uri);
    push_overall_unknown_if_empty(&mut results, &report.overall, &boundary, Some(spec_uri), crate_uri);
    wrap_sarif(
        standard_rules(),
        results,
        json!({
            "overall_verdict": report.overall,
            "soundness_boundary": boundary,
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
    let mut boundary = protocol.boundary.clone();
    if let Some(ref_rep) = refinement {
        merge_verdict_boundary(&mut boundary, &ref_rep.verdict, "refinement_unknown");
        if !ref_rep.complete && boundary.complete {
            boundary.push_reason(
                "refinement_incomplete",
                "refinement exploration was incomplete",
                Location::Unknown,
            );
        }
    }
    merge_verdict_boundary(&mut boundary, &domain.overall, "smt_unknown");
    for row in &domain.rows {
        merge_verdict_boundary(&mut boundary, &row.verdict, "smt_unknown");
    }
    merge_verdict_boundary(&mut boundary, overall, "verification_unknown");

    let mut results = Vec::new();
    push_protocol_findings(&mut results, protocol, Some(spec_uri), spec_uri);
    if let Some(ref_rep) = refinement {
        push_refinement_findings(&mut results, ref_rep, Some(spec_uri), spec_uri);
    }
    push_domain_findings(&mut results, domain, Some(spec_uri), spec_uri);
    push_overall_unknown_if_empty(&mut results, overall, &boundary, Some(spec_uri), spec_uri);
    wrap_sarif(
        standard_rules(),
        results,
        json!({
            "overall_verdict": overall,
            "soundness_boundary": boundary,
        }),
    )
}

pub fn from_analyze_pn(
    target: &str,
    invariants: Option<&StructuralInvariantReport>,
    timed: Option<&TimedAnalysisReport>,
    backend: Option<&ResolvedBackendReport>,
    por: Option<&crate::code_commands::PorAnalyzeSummary>,
    reduce: Option<&crate::code_commands::ReduceAnalyzeSummary>,
    spec_uri: &str,
) -> Value {
    let mut results = Vec::new();
    let mut degradations = DegradationReport::empty();
    let mut boundary = SoundnessBoundary::complete();

    if let Some(inv) = invariants {
        degradations.merge(inv.degradations.clone());
        merge_boundary(&mut boundary, &inv.boundary);
        if !inv.complete {
            if boundary.complete {
                boundary.push_reason(
                    "invariants_incomplete",
                    "structural invariant computation was incomplete",
                    Location::Unknown,
                );
            }
            results.push(make_result(
                "concir/soundness-boundary",
                "warning",
                "structural invariant computation was incomplete",
                &Location::Unknown,
                Some(spec_uri),
                spec_uri,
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
        merge_boundary(&mut boundary, &t.boundary);
        merge_verdict_boundary(&mut boundary, &t.verdict, "timed_unknown");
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
                spec_uri,
                Some(witness_steps_to_thread_flow(&t.witness, Some(spec_uri), spec_uri)),
                Some(json!({
                    "soundness_boundary": t.boundary,
                    "degradations": t.degradations,
                })),
            ));
        }
    }
    if let Some(b) = backend {
        degradations.merge(b.degradations.clone());
        merge_verdict_boundary(&mut boundary, &b.verdict, "backend_unknown");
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
                spec_uri,
                Some(witness_steps_to_thread_flow(&b.witness, Some(spec_uri), spec_uri)),
                Some(json!({ "degradations": b.degradations })),
            ));
        }
    }
    if let Some(p) = por {
        merge_boundary(&mut boundary, &p.boundary);
        merge_verdict_boundary(&mut boundary, &p.verdict, "por_unknown");
        match &p.verdict {
            Verdict::Pass => {}
            Verdict::Fail { witness, loc } => {
                results.push(make_result(
                    "concir/protocol",
                    "error",
                    witness,
                    loc,
                    Some(spec_uri),
                    spec_uri,
                    None,
                    Some(json!({ "soundness_boundary": p.boundary })),
                ));
            }
            Verdict::Unknown { reason, .. } => {
                if boundary.complete {
                    boundary.push_reason(
                        "por_incomplete",
                        "POR exploration soundness boundary was incomplete",
                        Location::Unknown,
                    );
                }
                results.push(make_result(
                    "concir/soundness-boundary",
                    "warning",
                    reason,
                    &Location::Unknown,
                    Some(spec_uri),
                    spec_uri,
                    None,
                    Some(json!({ "soundness_boundary": p.boundary })),
                ));
            }
        }
    }

    let mut props = json!({
        "target": target,
        "soundness_boundary": boundary,
        "degradations": degradations,
    });
    if let Some(p) = por {
        props["por"] = json!(p);
    }
    if let Some(r) = reduce {
        props["reduce"] = json!(r);
    }

    wrap_sarif(standard_rules(), results, props)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_commands::PorAnalyzeSummary;

    #[test]
    fn from_analyze_pn_merges_por_boundary_on_fail_and_reports_unknown_on_semantic_fault() {
        let mut trunc_boundary = SoundnessBoundary::complete();
        trunc_boundary.push_reason(
            "state_space_truncated",
            "POR truncated at max_states",
            Location::Unknown,
        );
        let fail_summary = PorAnalyzeSummary {
            verdict: Verdict::fail("deadlock found at state #1", Location::Unknown),
            states_explored: 2,
            transitions_explored: 1,
            deadlock_states: vec![1],
            terminal_states: Vec::new(),
            truncated: true,
            complete: false,
            boundary: trunc_boundary,
        };
        let fail_sarif = from_analyze_pn(
            "design",
            None,
            None,
            None,
            Some(&fail_summary),
            None,
            "spec.cir",
        );
        assert_eq!(
            fail_sarif["runs"][0]["properties"]["soundness_boundary"]["complete"],
            false
        );
        assert!(fail_sarif["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ruleId"] == "concir/protocol" && r["level"] == "error"));

        let mut time_boundary = SoundnessBoundary::complete();
        time_boundary.push_reason(
            "unmodeled_time_window",
            "explore_pn_with_por ignores Profile::Time firing intervals",
            Location::Unknown,
        );
        let unknown_summary = PorAnalyzeSummary {
            verdict: Verdict::unknown(
                time_boundary.clone(),
                "POR exploration encountered semantic soundness boundary fault(s)",
            ),
            states_explored: 1,
            transitions_explored: 0,
            deadlock_states: vec![0],
            terminal_states: Vec::new(),
            truncated: false,
            complete: false,
            boundary: time_boundary,
        };
        let unk_sarif = from_analyze_pn(
            "design",
            None,
            None,
            None,
            Some(&unknown_summary),
            None,
            "spec.cir",
        );
        let unk_results = unk_sarif["runs"][0]["results"].as_array().unwrap();
        assert_eq!(
            unk_sarif["runs"][0]["properties"]["soundness_boundary"]["complete"],
            false
        );
        assert!(unk_results.iter().any(|r| r["level"] == "warning"));
        assert!(!unk_results.iter().any(|r| r["level"] == "error"));
    }
}
