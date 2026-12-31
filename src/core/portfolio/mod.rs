//! Portfolio valuation results and cashflow aggregation.

/// Aggregates reported cashflows and calculates convention-based implied coupon rates.
pub mod cashflowaggregation;
/// Builds streaming accumulators for portfolio valuation results.
pub mod makeportfolioaccumulator;
/// Groups trades and aggregates their valuations, sensitivities and cashflows.
pub mod tradeportfolio;
