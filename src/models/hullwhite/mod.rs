//! Hull-White one-factor short-rate model.

/// Fits Hull–White parameters and reports pricing residuals for the calibration instruments.
pub mod hullwhitecalibration;
/// Calculates Hull–White bond and option values under the configured parameters.
pub mod hullwhitemodel;

/// Stores the model parameters and their calibrated quote connections.
pub mod parameters;
