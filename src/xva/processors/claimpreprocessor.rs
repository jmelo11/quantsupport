//! Preparation of individual claims before compression and discount curve selection.

use crate::xva::claims::contingentclaim::ContingentClaim;

/// A step applied to each [`ContingentClaim`] before simulation requests are collected.
///
/// Register steps with [`PreprocessorExecutor::with_preprocessor`](super::preprocessorexecutor::PreprocessorExecutor::with_preprocessor).
/// Each step receives the claim as modified by the preceding steps.
pub trait ClaimPreprocessor {
    /// Updates a claim in place, for example by applying a historical fixing.
    fn process(&self, claim: &mut ContingentClaim);
}
