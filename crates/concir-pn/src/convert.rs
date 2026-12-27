//! Cross-profile conversion (with explicit `DegradationReport`), Graphviz DOT export,
//! and basic ISO/IEC 15909 P/T PNML export/import round-trip.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::verdict::{ApproximationKind, DegradationReport, Diagnostic};

use crate::model::{ArcDir, PlaceRole, PnModule, Profile, UNIPN_IR_SCHEMA};

/// Lower any multi-profile [`PnModule`] down to pure `Profile::Pt`.
///
/// Every stripped guard, update, variable, time window, or broadcast arc is explicitly
/// recorded as [`ApproximationKind::OverApprox`] inside `envelope.degradations`.
pub fn strip_to_pt_profile(net: &PnModule) -> PnModule {
    let mut out = net.clone();
    out.schema = UNIPN_IR_SCHEMA.to_string();
    let had_color = out.profiles.remove(&Profile::Color);
    let had_data = out.profiles.remove(&Profile::Data);
    let had_time = out.profiles.remove(&Profile::Time);
    out.profiles.insert(Profile::Pt);

    if had_color {
        out.envelope.degradations.push(
            "strip_to_pt_profile",
            ApproximationKind::OverApprox,
            "removed Profile::Color thread/role coloring information",
            Location::Unknown,
        );
    }
    if had_data && !out.vars.is_empty() {
        out.envelope.degradations.push(
            "strip_to_pt_profile",
            ApproximationKind::OverApprox,
            format!("stripped {} data variable(s)", out.vars.len()),
            Location::Unknown,
        );
        out.vars.clear();
    }
    if had_time {
        out.envelope.degradations.push(
            "strip_to_pt_profile",
            ApproximationKind::OverApprox,
            "removed Profile::Time firing intervals",
            Location::Unknown,
        );
    }

    for tr in &mut out.transitions {
        if tr.guard.take().is_some() {
            out.envelope.degradations.push(
                "strip_to_pt_profile",
                ApproximationKind::OverApprox,
                format!("stripped guard on transition '{}'", tr.name),
                tr.loc.clone(),
            );
        }
        if !tr.updates.is_empty() {
            out.envelope.degradations.push(
                "strip_to_pt_profile",
                ApproximationKind::OverApprox,
                format!(
                    "stripped {} data update(s) on transition '{}'",
                    tr.updates.len(),
                    tr.name
                ),
                tr.loc.clone(),
            );
            tr.updates.clear();
        }
        tr.time_window = None;
    }

    let mut kept_arcs = Vec::with_capacity(out.arcs.len());
    for arc in out.arcs {
        match arc.dir {
            ArcDir::BroadcastIn | ArcDir::BroadcastOut => {
                out.envelope.degradations.push(
                    "strip_to_pt_profile",
                    ApproximationKind::OverApprox,
                    format!(
                        "approximated broadcast arc (place {} <-> transition {}) as plain weight-1 arc",
                        arc.place, arc.transition
                    ),
                    Location::Unknown,
                );
                let mut converted = arc;
                converted.dir = if converted.dir == ArcDir::BroadcastIn {
                    ArcDir::In
                } else {
                    ArcDir::Out
                };
                converted.weight = 1;
                kept_arcs.push(converted);
            }
            _ => kept_arcs.push(arc),
        }
    }
    out.arcs = kept_arcs;
    out
}

/// Export a [`PnModule`] as a Graphviz DOT graph.
pub fn export_dot(net: &PnModule) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "digraph {} {{", sanitize_id(&net.name));
    out.push_str("    rankdir=LR;\n");
    for p in &net.places {
        let shape = match p.role {
            PlaceRole::Mutex | PlaceRole::RwLock | PlaceRole::Semaphore => "doublecircle",
            PlaceRole::Channel => "octagon",
            _ => "circle",
        };
        let label = if p.init_tokens > 0 {
            format!("{}\\n({})", p.name, p.init_tokens)
        } else {
            p.name.clone()
        };
        let _ = writeln!(
            out,
            "    p{} [shape={shape}, label=\"{}\"];",
            p.id,
            escape_dot(&label)
        );
    }
    for t in &net.transitions {
        let tag = match &t.label {
            ActionLabel::Tau => t.name.clone(),
            ActionLabel::Milestone(m) => format!("{}\\n[ms:{m}]", t.name),
            ActionLabel::Sync { op, resource } => format!("{}\\n[{op}:{resource}]", t.name),
            ActionLabel::FnComplete(f) => format!("{}\\n[done:{f}]", t.name),
        };
        let _ = writeln!(
            out,
            "    t{} [shape=box, label=\"{}\"];",
            t.id,
            escape_dot(&tag)
        );
    }
    for arc in &net.arcs {
        match arc.dir {
            ArcDir::In => {
                let _ = writeln!(
                    out,
                    "    p{} -> t{} [label=\"{}\"];",
                    arc.place, arc.transition, arc.weight
                );
            }
            ArcDir::Out => {
                let _ = writeln!(
                    out,
                    "    t{} -> p{} [label=\"{}\"];",
                    arc.transition, arc.place, arc.weight
                );
            }
            ArcDir::Read => {
                let _ = writeln!(
                    out,
                    "    p{} -> t{} [style=dotted, arrowhead=none, label=\"{}\"];",
                    arc.place, arc.transition, arc.weight
                );
            }
            ArcDir::Inhibit => {
                let _ = writeln!(
                    out,
                    "    p{} -> t{} [arrowhead=odot, label=\"{}\"];",
                    arc.place, arc.transition, arc.weight
                );
            }
            ArcDir::BroadcastIn => {
                let _ = writeln!(
                    out,
                    "    p{} -> t{} [style=dashed, penwidth=2, label=\"*\"];",
                    arc.place, arc.transition
                );
            }
            ArcDir::BroadcastOut => {
                let _ = writeln!(
                    out,
                    "    t{} -> p{} [style=dashed, penwidth=2, label=\"*\"];",
                    arc.transition, arc.place
                );
            }
        }
    }
    out.push_str("}\n");
    out
}

/// Export a [`PnModule`] to basic ISO/IEC 15909 P/T PNML XML plus explicit [`DegradationReport`].
pub fn export_pnml(net: &PnModule) -> (String, DegradationReport) {
    let pt = strip_to_pt_profile(net);
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<pnml xmlns=\"http://www.pnml.org/version-2009/grammar/pnml\">\n");
    let _ = writeln!(
        xml,
        "  <net id=\"{}\" type=\"http://www.pnml.org/version-2009/grammar/ptnet\">",
        escape_xml(&pt.name)
    );
    xml.push_str("    <page id=\"page0\">\n");
    for p in &pt.places {
        let _ = writeln!(xml, "      <place id=\"p{}\">", p.id);
        let _ = writeln!(
            xml,
            "        <name><text>{}</text></name>",
            escape_xml(&p.name)
        );
        if p.init_tokens > 0 {
            let _ = writeln!(
                xml,
                "        <initialMarking><text>{}</text></initialMarking>",
                p.init_tokens
            );
        }
        xml.push_str("      </place>\n");
    }
    for t in &pt.transitions {
        let _ = writeln!(xml, "      <transition id=\"t{}\">", t.id);
        let _ = writeln!(
            xml,
            "        <name><text>{}</text></name>",
            escape_xml(&t.name)
        );
        xml.push_str("      </transition>\n");
    }
    for (idx, arc) in pt.arcs.iter().enumerate() {
        let (src, tgt) = match arc.dir {
            ArcDir::Out | ArcDir::BroadcastOut => {
                (format!("t{}", arc.transition), format!("p{}", arc.place))
            }
            ArcDir::In | ArcDir::Read | ArcDir::Inhibit | ArcDir::BroadcastIn => {
                (format!("p{}", arc.place), format!("t{}", arc.transition))
            }
        };
        let _ = writeln!(
            xml,
            "      <arc id=\"a{idx}\" source=\"{src}\" target=\"{tgt}\"><inscription><text>{}</text></inscription></arc>",
            arc.weight
        );
    }
    xml.push_str("    </page>\n  </net>\n</pnml>\n");
    (xml, pt.envelope.degradations)
}

/// Import a basic P/T PNML XML document back into a [`PnModule`] (`Profile::Pt`).
pub fn import_pnml(xml: &str) -> Result<PnModule, Vec<Diagnostic>> {
    let net_name = extract_attr_in_tag(xml, "net", "id").unwrap_or_else(|| "imported_pn".into());
    let mut profiles = BTreeSet::new();
    profiles.insert(Profile::Pt);
    let mut module = PnModule::new(net_name, profiles);

    let mut place_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut tr_map: BTreeMap<String, usize> = BTreeMap::new();

    for block in extract_elements(xml, "place") {
        let pid_str = extract_attr(&block, "id").ok_or_else(|| {
            vec![Diagnostic::error(
                "PN101",
                "PNML <place> missing 'id' attribute",
                Location::Unknown,
            )]
        })?;
        let name = extract_nested_text(&block, "name").unwrap_or_else(|| pid_str.clone());
        let init_tokens = extract_nested_text(&block, "initialMarking")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let id = module.add_place(name, PlaceRole::Control, None, init_tokens, None, Location::Unknown);
        place_map.insert(pid_str, id);
    }

    for block in extract_elements(xml, "transition") {
        let tid_str = extract_attr(&block, "id").ok_or_else(|| {
            vec![Diagnostic::error(
                "PN102",
                "PNML <transition> missing 'id' attribute",
                Location::Unknown,
            )]
        })?;
        let name = extract_nested_text(&block, "name").unwrap_or_else(|| tid_str.clone());
        let id = module.add_transition(
            name,
            ActionLabel::Tau,
            None,
            Vec::new(),
            Default::default(),
            Location::Unknown,
        );
        tr_map.insert(tid_str, id);
    }

    for block in extract_elements(xml, "arc") {
        let src = extract_attr(&block, "source").ok_or_else(|| {
            vec![Diagnostic::error(
                "PN103",
                "PNML <arc> missing 'source' attribute",
                Location::Unknown,
            )]
        })?;
        let tgt = extract_attr(&block, "target").ok_or_else(|| {
            vec![Diagnostic::error(
                "PN103",
                "PNML <arc> missing 'target' attribute",
                Location::Unknown,
            )]
        })?;
        let weight = extract_nested_text(&block, "inscription")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(1);

        if let (Some(&p), Some(&t)) = (place_map.get(&src), tr_map.get(&tgt)) {
            module.add_arc(p, t, ArcDir::In, weight);
        } else if let (Some(&t), Some(&p)) = (tr_map.get(&src), place_map.get(&tgt)) {
            module.add_arc(p, t, ArcDir::Out, weight);
        } else {
            return Err(vec![Diagnostic::error(
                "PN104",
                format!("PNML <arc> references unknown endpoint(s): {src} -> {tgt}"),
                Location::Unknown,
            )]);
        }
    }

    Ok(module)
}

fn sanitize_id(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect()
}

fn escape_dot(s: &str) -> String {
    s.replace('"', "\\\"")
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn unescape_xml(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

fn extract_attr_in_tag(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let needle = format!("<{tag} ");
    let pos = xml.find(&needle)?;
    let end = xml[pos..].find('>')?;
    extract_attr(&xml[pos..pos + end], attr)
}

fn extract_attr(fragment: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let pos = fragment.find(&needle)? + needle.len();
    let end = fragment[pos..].find('"')?;
    Some(unescape_xml(&fragment[pos..pos + end]))
}

fn extract_elements(xml: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag} ");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = xml[cursor..].find(&open) {
        let start = cursor + rel;
        let Some(end_rel) = xml[start..].find(&close) else {
            break;
        };
        let end = start + end_rel + close.len();
        out.push(xml[start..end].to_string());
        cursor = end;
    }
    out
}

fn extract_nested_text(fragment: &str, wrapper: &str) -> Option<String> {
    let open = format!("<{wrapper}>");
    let close = format!("</{wrapper}>");
    let start = fragment.find(&open)? + open.len();
    let end = fragment[start..].find(&close)?;
    let inner = &fragment[start..start + end];
    let t_open = "<text>";
    let t_close = "</text>";
    let ts = inner.find(t_open)? + t_open.len();
    let te = inner[ts..].find(t_close)?;
    Some(unescape_xml(&inner[ts..ts + te]))
}
