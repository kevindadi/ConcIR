//! Cross-profile conversion (with explicit `DegradationReport`), Graphviz DOT export,
//! and ISO/IEC 15909 P/T PNML export/import delegated to `unipn::PnmlCodec`.

use std::fmt::Write;

use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::verdict::{ApproximationKind, DegradationReport, Diagnostic};

use crate::model::{ArcDir, PlaceRole, PnModule, Profile, UNIPN_IR_SCHEMA};
use crate::universal::{export_external, import_external, ExternalFormat};

/// Lower any multi-profile [`PnModule`] down to pure `Profile::Pt`.
///
/// Every stripped guard, update, variable, or time window is recorded as
/// [`ApproximationKind::OverApprox`]; stripped broadcast arcs are recorded as
/// [`ApproximationKind::Incomplete`] because weight-1 arcs neither over- nor under-approximate them.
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
                    ApproximationKind::Incomplete,
                    format!(
                        "replaced broadcast arc (place {} <-> transition {}) with plain weight-1 arc (neither over- nor under-approximating)",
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

/// Export a [`PnModule`] to ISO/IEC 15909 P/T PNML XML via `unipn::PnmlCodec`
/// plus its explicit [`DegradationReport`].
pub fn export_pnml(net: &PnModule) -> (String, DegradationReport) {
    match export_external(net, ExternalFormat::Pnml) {
        Ok(exported) => (exported.content, exported.degradations),
        Err(diags) => {
            let mut report = net.envelope.degradations.clone();
            let detail = diags
                .into_iter()
                .map(|d| d.message)
                .collect::<Vec<_>>()
                .join("; ");
            report.push(
                "export_pnml",
                ApproximationKind::Incomplete,
                detail,
                Location::Unknown,
            );
            (String::new(), report)
        }
    }
}

/// Import a P/T PNML XML document via `unipn::PnmlCodec` back into a [`PnModule`].
pub fn import_pnml(xml: &str) -> Result<PnModule, Vec<Diagnostic>> {
    import_external(xml, ExternalFormat::Pnml, None).map(|imp| imp.module)
}

fn sanitize_id(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect()
}

fn escape_dot(s: &str) -> String {
    s.replace('"', "\\\"")
}
