//! Volatility markets and model inputs.
//!
//! Surfaces and cubes share smile coordinates and quoting conventions.
//! Models can sample a market directly or use a calibrated volatility schedule.

/// Selects calibration instruments and fits model volatility schedules.
pub mod calibration;
/// Builds and queries volatility by expiry, underlying tenor and smile coordinate.
pub mod cubes;
/// Builds and queries volatility by expiry and smile coordinate.
pub mod surfaces;
/// Defines strike coordinates, smile conventions and volatility quote types.
pub mod volatilityindexing;
/// Supplies time-dependent volatility from schedules and market observations.
pub mod volatilitysource;
