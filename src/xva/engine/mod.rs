//! Valuation of netting sets under correlated interest-rate and FX scenarios.

/// Configures the simulated factors, exposure dates and path sampling.
pub mod configuration;
/// Compiles and runs the path calculations for a market and portfolio.
pub mod execution;
/// Maps the calibrated model volatility sensitivities to market quotes.
pub mod volatilityrisk;
/// Prepares the market, values netting sets and reports exposure and credit sensitivities.
pub mod xvaengine;
