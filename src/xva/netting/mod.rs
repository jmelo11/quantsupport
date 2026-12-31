//! Netting agreements and collateral terms for bilateral exposure calculations.

/// Defines collateral terms and applies variation margin to simulated exposures.
pub mod csa;
/// Groups claims covered by a single netting agreement.
pub mod nettingset;
