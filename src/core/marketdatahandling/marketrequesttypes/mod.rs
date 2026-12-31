//! Requests for individual market observations and simulated paths.

/// Identifies the curve and date needed for a discount factor.
pub mod discountrequest;
/// Identifies a dated historical index observation.
pub mod fixingrequest;
/// Identifies the index and accrual interval needed for a forward rate.
pub mod forwardraterequest;
/// Identifies the currency conversion required by a valuation.
pub mod fxrequest;
/// Describes observations that depend on a simulated path.
pub mod pathdependentrequest;
/// Identifies a dated spot-market observation.
pub mod spotrequest;
