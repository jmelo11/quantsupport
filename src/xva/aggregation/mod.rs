//! Pathwise valuation adjustments from simulated portfolio exposures.

/// Applies exposure transformations and dated weights in compiled valuations.
pub mod aggregationplan;
/// Defines the aggregator and factory interfaces for path values and sensitivities.
pub mod aggregator;
/// Calculates counterparty credit losses and own-credit benefits.
pub mod credit;
/// Accrues funding adjustments from signed exposures and funding spreads.
pub mod funding;
