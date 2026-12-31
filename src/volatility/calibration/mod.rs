//! Volatility quotes and calibration methods for stochastic models.

/// Extracts forward volatilities from Black implied volatilities at successive expiries.
pub mod blacktermvolatility;
/// Selects the market source and calibration instruments for a model.
pub mod modelcalibration;
