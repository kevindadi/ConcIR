//! Pass pipeline infrastructure with automatic dialect verification.

use serde::{Deserialize, Serialize};

use crate::interfaces::DialectVerifier;
use crate::verdict::{DegradationReport, Diagnostic, Severity};

/// One IR transformation pass over a dialect module `M`.
pub trait Pass<M: DialectVerifier> {
    fn name(&self) -> &'static str;
    fn run(&self, module: &mut M) -> Result<DegradationReport, Vec<Diagnostic>>;
}

/// Error returned when a pass fails or leaves the IR in an invalid dialect state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassFailure {
    pub pass: String,
    pub stage: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// Executes an ordered sequence of [`Pass`]es while optionally enforcing dialect invariants
/// before the pipeline and after each pass.
pub struct PassManager<M: DialectVerifier> {
    pub verify_after_each: bool,
    passes: Vec<Box<dyn Pass<M>>>,
}

impl<M: DialectVerifier> Default for PassManager<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M: DialectVerifier> PassManager<M> {
    pub fn new() -> Self {
        Self {
            verify_after_each: true,
            passes: Vec::new(),
        }
    }

    pub fn with_verify(mut self, verify_after_each: bool) -> Self {
        self.verify_after_each = verify_after_each;
        self
    }

    pub fn add_pass<P: Pass<M> + 'static>(&mut self, pass: P) {
        self.passes.push(Box::new(pass));
    }

    pub fn run(&self, module: &mut M) -> Result<DegradationReport, PassFailure> {
        let mut cumulative = DegradationReport::empty();
        if self.verify_after_each {
            let pre_diags = module.verify_dialect();
            if has_errors(&pre_diags) {
                return Err(PassFailure {
                    pass: "<pipeline_entry>".to_string(),
                    stage: "pre_verify".to_string(),
                    diagnostics: pre_diags,
                });
            }
        }
        for pass in &self.passes {
            let report = pass.run(module).map_err(|diagnostics| PassFailure {
                pass: pass.name().to_string(),
                stage: "run".to_string(),
                diagnostics,
            })?;
            cumulative.merge(report);
            if self.verify_after_each {
                let post_diags = module.verify_dialect();
                if has_errors(&post_diags) {
                    return Err(PassFailure {
                        pass: pass.name().to_string(),
                        stage: "post_verify".to_string(),
                        diagnostics: post_diags,
                    });
                }
            }
        }
        Ok(cumulative)
    }
}

fn has_errors(diags: &[Diagnostic]) -> bool {
    diags.iter().any(|d| d.severity == Severity::Error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loc::Location;
    use crate::verdict::ApproximationKind;

    struct DummyMod {
        value: i32,
    }

    impl DialectVerifier for DummyMod {
        fn verify_dialect(&self) -> Vec<Diagnostic> {
            if self.value < 0 {
                vec![Diagnostic::error("D001", "negative value", Location::Unknown)]
            } else {
                Vec::new()
            }
        }
    }

    struct AddPass {
        delta: i32,
    }

    impl Pass<DummyMod> for AddPass {
        fn name(&self) -> &'static str {
            "add_pass"
        }

        fn run(&self, module: &mut DummyMod) -> Result<DegradationReport, Vec<Diagnostic>> {
            module.value += self.delta;
            let mut rep = DegradationReport::empty();
            rep.push(
                self.name(),
                ApproximationKind::OverApprox,
                "widened value",
                Location::Unknown,
            );
            Ok(rep)
        }
    }

    #[test]
    fn pass_manager_accumulates_degradations_and_catches_invalid_post_state() {
        let mut ok = DummyMod { value: 1 };
        let mut pm = PassManager::new();
        pm.add_pass(AddPass { delta: 4 });
        let report = pm.run(&mut ok).expect("should pass");
        assert_eq!(ok.value, 5);
        assert_eq!(report.overall_approx(), ApproximationKind::OverApprox);

        let mut bad = DummyMod { value: 1 };
        let mut bad_pm = PassManager::new();
        bad_pm.add_pass(AddPass { delta: -5 });
        let err = bad_pm.run(&mut bad).expect_err("post_verify should fail");
        assert_eq!(err.stage, "post_verify");
        assert_eq!(err.pass, "add_pass");
    }
}
