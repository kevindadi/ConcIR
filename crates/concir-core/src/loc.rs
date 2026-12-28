//! Fused multi-stage provenance locations inspired by MLIR's `FusedLoc`.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Interned identifier for a source file in a compilation session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FileId(pub u32);

/// 1-based inclusive-start / exclusive-end source span inside a `.cir` file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Span {
    pub file: FileId,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

impl Span {
    pub fn new(file: FileId, line: u32, col: u32, end_line: u32, end_col: u32) -> Self {
        Self {
            file,
            line,
            col,
            end_line,
            end_col,
        }
    }

    pub fn merge(self, other: Span) -> Span {
        let (line, col) = if (self.line, self.col) <= (other.line, other.col) {
            (self.line, self.col)
        } else {
            (other.line, other.col)
        };
        let (end_line, end_col) = if (self.end_line, self.end_col) >= (other.end_line, other.end_col)
        {
            (self.end_line, self.end_col)
        } else {
            (other.end_line, other.end_col)
        };
        Span {
            file: self.file,
            line,
            col,
            end_line,
            end_col,
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "file#{}:{}:{}-{}:{}",
            self.file.0, self.line, self.col, self.end_line, self.end_col
        )
    }
}

/// Multi-stage provenance attached to every IR node, preserved across lowering passes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Location {
    #[default]
    Unknown,
    ReqTag {
        req_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        desc: Option<String>,
    },
    DslSpan(Span),
    RustSpan {
        file: String,
        line: u32,
        col: u32,
        end_line: u32,
        end_col: u32,
    },
    Named {
        label: String,
        child: Box<Location>,
    },
    Fused(Vec<Location>),
}

impl Location {
    pub fn req(req_id: impl Into<String>) -> Self {
        Self::ReqTag {
            req_id: req_id.into(),
            desc: None,
        }
    }

    pub fn req_with_desc(req_id: impl Into<String>, desc: impl Into<String>) -> Self {
        Self::ReqTag {
            req_id: req_id.into(),
            desc: Some(desc.into()),
        }
    }

    pub fn named(label: impl Into<String>, child: Location) -> Self {
        Self::Named {
            label: label.into(),
            child: Box::new(child),
        }
    }

    /// Combine two locations into a flattened, deduplicated location (ignoring `Unknown`).
    pub fn fuse(a: Location, b: Location) -> Location {
        let mut items = Vec::new();
        Self::push_flat(&mut items, a);
        Self::push_flat(&mut items, b);
        match items.len() {
            0 => Location::Unknown,
            1 => items.pop().unwrap_or(Location::Unknown),
            _ => Location::Fused(items),
        }
    }

    fn push_flat(out: &mut Vec<Location>, loc: Location) {
        match loc {
            Location::Unknown => {}
            Location::Fused(children) => {
                for child in children {
                    Self::push_flat(out, child);
                }
            }
            other => {
                if !out.contains(&other) {
                    out.push(other);
                }
            }
        }
    }

    /// Attach an `@req(...)` provenance tag to this location.
    pub fn with_req(self, req_id: impl Into<String>) -> Location {
        Self::fuse(self, Self::req(req_id))
    }

    /// Collect all `@req` identifiers and optional descriptions present in this location tree.
    pub fn req_tags(&self) -> Vec<(&str, Option<&str>)> {
        let mut out = Vec::new();
        self.collect_req_tags(&mut out);
        out
    }

    fn collect_req_tags<'a>(&'a self, out: &mut Vec<(&'a str, Option<&'a str>)>) {
        match self {
            Location::ReqTag { req_id, desc } => {
                if let Some(existing) = out.iter_mut().find(|(id, _)| *id == req_id.as_str()) {
                    if existing.1.is_none() && desc.is_some() {
                        existing.1 = desc.as_deref();
                    }
                } else {
                    out.push((req_id.as_str(), desc.as_deref()));
                }
            }
            Location::Named { child, .. } => child.collect_req_tags(out),
            Location::Fused(children) => {
                for child in children {
                    child.collect_req_tags(out);
                }
            }
            Location::Unknown | Location::DslSpan(_) | Location::RustSpan { .. } => {}
        }
    }

    /// Collect all `@req` identifiers present in this location tree in order.
    pub fn req_ids(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.collect_req_ids(&mut out);
        out
    }

    fn collect_req_ids<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Location::ReqTag { req_id, .. } => {
                if !out.contains(&req_id.as_str()) {
                    out.push(req_id.as_str());
                }
            }
            Location::Named { child, .. } => child.collect_req_ids(out),
            Location::Fused(children) => {
                for child in children {
                    child.collect_req_ids(out);
                }
            }
            Location::Unknown | Location::DslSpan(_) | Location::RustSpan { .. } => {}
        }
    }

    /// Return the first `.cir` source span attached to this location, if any.
    pub fn primary_dsl_span(&self) -> Option<Span> {
        match self {
            Location::DslSpan(span) => Some(*span),
            Location::Named { child, .. } => child.primary_dsl_span(),
            Location::Fused(children) => children.iter().find_map(Location::primary_dsl_span),
            Location::Unknown | Location::ReqTag { .. } | Location::RustSpan { .. } => None,
        }
    }

    /// Strip positional source spans while preserving semantic provenance (`ReqTag`, `Named`).
    /// Used for structural round-trip checks and canonical anti-oscillation hashing.
    pub fn strip_spans(&self) -> Location {
        match self {
            Location::Unknown | Location::DslSpan(_) | Location::RustSpan { .. } => {
                Location::Unknown
            }
            Location::ReqTag { req_id, desc } => Location::ReqTag {
                req_id: req_id.clone(),
                desc: desc.clone(),
            },
            Location::Named { label, child } => {
                let stripped = child.strip_spans();
                if label.is_empty() && matches!(stripped, Location::Unknown) {
                    Location::Unknown
                } else {
                    Location::Named {
                        label: label.clone(),
                        child: Box::new(stripped),
                    }
                }
            }
            Location::Fused(children) => {
                let mut acc = Location::Unknown;
                for child in children {
                    acc = Location::fuse(acc, child.strip_spans());
                }
                acc
            }
        }
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Location::Unknown => write!(f, "<unknown>"),
            Location::ReqTag { req_id, desc: None } => write!(f, "@req(\"{req_id}\")"),
            Location::ReqTag {
                req_id,
                desc: Some(d),
            } => write!(f, "@req(\"{req_id}\": {d})"),
            Location::DslSpan(span) => write!(f, "{span}"),
            Location::RustSpan {
                file,
                line,
                col,
                end_line,
                end_col,
            } => write!(f, "{file}:{line}:{col}-{end_line}:{end_col}"),
            Location::Named { label, child } => write!(f, "{label} @ {child}"),
            Location::Fused(items) => {
                write!(f, "fused[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                write!(f, "]")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuse_flattens_dedups_and_strips_spans() {
        let s1 = Location::DslSpan(Span::new(FileId(0), 3, 1, 3, 12));
        let r1 = Location::req("R1");
        let r1_dup = Location::req("R1");
        let r2 = Location::req("R2");
        let fused = Location::fuse(
            Location::fuse(Location::Unknown, s1),
            Location::fuse(r1, Location::fuse(r1_dup, r2)),
        );
        assert_eq!(fused.req_ids(), vec!["R1", "R2"]);
        assert_eq!(fused.primary_dsl_span().map(|s| s.line), Some(3));

        let stripped = fused.strip_spans();
        assert_eq!(stripped.primary_dsl_span(), None);
        assert_eq!(stripped.req_ids(), vec!["R1", "R2"]);
    }
}
