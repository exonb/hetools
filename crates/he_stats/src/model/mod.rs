//! The engine of the design models: formulas, GLM fits, quasi-likelihood and Dirichlet-multinomial tests.
pub mod ash;
pub mod dm;
pub mod fit;
pub mod glm;
pub mod hidden;
pub mod linalg;
pub mod meta;
pub mod perm;
pub mod robust;
pub mod rule;
pub mod spec;

pub use fit::{Bin, BinUnit, DmUnit, Pick, TestPlan, TestResult, UnitBlock, Units};
pub use spec::ModelSpec;

/// Settings of the design-model tests (the `model:` block)
#[derive(Clone, Debug)]
pub struct ModelParams {
    /// permutations of the model tests' FDR curves (within the strata of the other variables); -1 = as `fdr_perm`, 0 = none
    pub fdr_perm: i64,
}

impl Default for ModelParams {
    fn default() -> Self {
        ModelParams { fdr_perm: -1 }
    }
}
