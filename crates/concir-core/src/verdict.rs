//! Three-valued soundness verdicts, approximation/degradation tracking, and diagnostics.

use serde::{Deserialize, Serialize};

use crate::loc::Location;

/// Semantic relationship introduced by a lowering or abstraction pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApproximationKind {
    Exact,
    OverApprox,
    UnderApprox,
    Extension,
    Incomplete,
}

impl ApproximationKind {
    /// Whether this approximation preserves soundness when claiming `PASS` for `polarity`.
    pub fn is_sound_for_pass(self, polarity: PropertyPolarity) -> bool {
        matches!(
            (self, polarity),
            (ApproximationKind::Exact, _)
                | (ApproximationKind::OverApprox, PropertyPolarity::Safety)
                | (ApproximationKind::Extension, PropertyPolarity::Safety)
        )
    }

    pub fn combine(self, other: Self) -> Self {
        use ApproximationKind::*;
        match (self, other) {
            (Incomplete, _) | (_, Incomplete) => Incomplete,
            (OverApprox, UnderApprox) | (UnderApprox, OverApprox) => Incomplete,
            (UnderApprox, _) | (_, UnderApprox) => UnderApprox,
            (OverApprox, _) | (_, OverApprox) => OverApprox,
            (Extension, _) | (_, Extension) => Extension,
            (Exact, Exact) => Exact,
        }
    }
}

/// Polarity of a verified property with respect to abstraction soundness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertyPolarity {
    /// Holds on every reachable state (safe under exact or over-approximation).
    Safety,
    /// Requires reachability / fairness witness (requires exact abstraction for PASS).
    Liveness,
    /// Simulation / refinement relation (requires exact abstraction for PASS).
    Relational,
}

/// Single reason why an analysis or extraction boundary is incomplete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundaryReason {
    pub kind: String,
    pub detail: String,
    #[serde(default)]
    pub loc: Location,
}

/// Explicit soundness boundary carried by every model or verification run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoundnessBoundary {
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<BoundaryReason>,
}

impl Default for SoundnessBoundary {
    fn default() -> Self {
        Self::complete()
    }
}

impl SoundnessBoundary {
    pub fn complete() -> Self {
        Self {
            complete: true,
            reasons: Vec::new(),
        }
    }

    pub fn incomplete(reasons: Vec<BoundaryReason>) -> Self {
        Self {
            complete: false,
            reasons,
        }
    }

    pub fn push_reason(&mut self, kind: impl Into<String>, detail: impl Into<String>, loc: Location) {
        self.complete = false;
        self.reasons.push(BoundaryReason {
            kind: kind.into(),
            detail: detail.into(),
            loc,
        });
    }
}

/// One lossy or approximating transformation recorded by a pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DegradationEntry {
    pub pass: String,
    pub approx: ApproximationKind,
    pub detail: String,
    #[serde(default)]
    pub loc: Location,
}

/// Cumulative record of all approximations introduced across a pass pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DegradationReport {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<DegradationEntry>,
}

impl DegradationReport {
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn push(
        &mut self,
        pass: impl Into<String>,
        approx: ApproximationKind,
        detail: impl Into<String>,
        loc: Location,
    ) {
        self.entries.push(DegradationEntry {
            pass: pass.into(),
            approx,
            detail: detail.into(),
            loc,
        });
    }

    pub fn merge(&mut self, other: DegradationReport) {
        self.entries.extend(other.entries);
    }

    pub fn overall_approx(&self) -> ApproximationKind {
        self.entries
            .iter()
            .fold(ApproximationKind::Exact, |acc, e| acc.combine(e.approx))
    }
}

/// Three-valued formal verification verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail {
        witness: String,
        #[serde(default)]
        loc: Location,
    },
    Unknown {
        boundary: SoundnessBoundary,
        reason: String,
    },
}

impl Verdict {
    /// Sound smart constructor: NEVER returns [`Verdict::Pass`] if `boundary` is incomplete
    /// or if `approx` is unsound for proving `polarity`.
    pub fn sound_pass(
        boundary: &SoundnessBoundary,
        approx: ApproximationKind,
        polarity: PropertyPolarity,
    ) -> Verdict {
        if !boundary.complete {
            let reason = if boundary.reasons.is_empty() {
                "soundness boundary is incomplete".to_string()
            } else {
                boundary
                    .reasons
                    .iter()
                    .map(|r| format!("{}: {}", r.kind, r.detail))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            return Verdict::Unknown {
                boundary: boundary.clone(),
                reason,
            };
        }
        if !approx.is_sound_for_pass(polarity) {
            let mut degraded = boundary.clone();
            degraded.push_reason(
                "unsound_approximation",
                format!("{approx:?} cannot soundly establish {polarity:?} PASS"),
                Location::Unknown,
            );
            return Verdict::Unknown {
                boundary: degraded,
                reason: format!("{approx:?} cannot soundly establish {polarity:?} PASS"),
            };
        }
        Verdict::Pass
    }

    pub fn fail(witness: impl Into<String>, loc: Location) -> Verdict {
        Verdict::Fail {
            witness: witness.into(),
            loc,
        }
    }

    pub fn unknown(boundary: SoundnessBoundary, reason: impl Into<String>) -> Verdict {
        Verdict::Unknown {
            boundary,
            reason: reason.into(),
        }
    }

    pub fn is_pass(&self) -> bool {
        matches!(self, Verdict::Pass)
    }
}

/// Diagnostic severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

/// Structured compiler/verifier diagnostic with fused location and actionable hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: String,
    pub severity: Severity,
    pub message: String,
    #[serde(default)]
    pub loc: Location,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_hint: Option<String>,
}

impl Diagnostic {
    pub fn error(code: impl Into<String>, message: impl Into<String>, loc: Location) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Error,
            message: message.into(),
            loc,
            fix_hint: None,
        }
    }

    pub fn warning(code: impl Into<String>, message: impl Into<String>, loc: Location) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Warning,
            message: message.into(),
            loc,
            fix_hint: None,
        }
    }

    pub fn info(code: impl Into<String>, message: impl Into<String>, loc: Location) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Info,
            message: message.into(),
            loc,
            fix_hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.fix_hint = Some(hint.into());
        self
    }
}

/// Summary report emitted by dialect and module verification passes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub valid: bool,
    pub diagnostics: Vec<Diagnostic>,
}

impl VerifyReport {
    pub fn from_diagnostics(diagnostics: Vec<Diagnostic>) -> Self {
        let valid = diagnostics.iter().all(|d| d.severity != Severity::Error);
        Self { valid, diagnostics }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_pass_never_downgrades_incomplete_or_unsound_approx() {
        let complete = SoundnessBoundary::complete();
        assert_eq!(
            Verdict::sound_pass(&complete, ApproximationKind::Exact, PropertyPolarity::Liveness),
            Verdict::Pass
        );
        assert_eq!(
            Verdict::sound_pass(
                &complete,
                ApproximationKind::OverApprox,
                PropertyPolarity::Safety
            ),
            Verdict::Pass
        );
        // OverApprox is NOT sound for liveness or relational refinement PASS.
        assert!(matches!(
            Verdict::sound_pass(
                &complete,
                ApproximationKind::OverApprox,
                PropertyPolarity::Liveness
            ),
            Verdict::Unknown { .. }
        ));
        assert!(matches!(
            Verdict::sound_pass(
                &complete,
                ApproximationKind::OverApprox,
                PropertyPolarity::Relational
            ),
            Verdict::Unknown { .. }
        ));
        // UnderApprox is NOT sound for safety PASS.
        assert!(matches!(
            Verdict::sound_pass(
                &complete,
                ApproximationKind::UnderApprox,
                PropertyPolarity::Safety
            ),
            Verdict::Unknown { .. }
        ));
        // Incomplete boundary never yields PASS even for Exact.
        let incomplete = SoundnessBoundary::incomplete(vec![BoundaryReason {
            kind: "truncated".into(),
            detail: "hit max_states".into(),
            loc: Location::Unknown,
        }]);
        assert!(matches!(
            Verdict::sound_pass(
                &incomplete,
                ApproximationKind::Exact,
                PropertyPolarity::Safety
            ),
            Verdict::Unknown { .. }
        ));
    }
}
