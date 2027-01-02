//! Valuation measures, cashflow reports and sensitivities returned by pricers.

/// Reports signed payments by date, currency, cashflow kind and leg.
pub mod cashflowstable;
/// Totals interest, principal and other payments by date and currency.
pub mod cashflowsummary;
/// Records the contractual terms used to reconstruct coupons and calculate implied rates.
pub mod coupondetails;
/// Collects the requested measures for one position and evaluation date.
pub mod evaluationresults;
/// Associates market pillar labels with first-order value derivatives.
pub mod sensitivitymap;
