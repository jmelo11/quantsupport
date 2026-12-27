//! Bootstrapping of interest rate and credit curves from market quotes.

use crate::{
    math::solvers::solvertraits::{OptimizerSolution, SolutionStatus},
    utils::errors::{QSError, Result},
};

/// Provides the instruments used to calibrate bootstrapped curves.
pub mod bootstrapcalibrationinstrument;
/// Provides the discounting policy used while bootstrapping.
pub mod bootstrapdiscountpolicy;
/// Provides the bootstrapped yield-curve representation.
pub mod bootstrappedcurve;
/// Describes one instrument and solved node in a curve bootstrap.
pub mod bootstrapstep;
/// Provides the shared curve-bootstrap utilities.
pub mod bootstraputils;
/// Calibrates survival probabilities to credit quotes and connects their sensitivities to those quotes.
pub mod creditcurvebootstrapper;
/// Describes the credit instruments, recovery and discount curve used in a credit bootstrap.
pub mod creditcurveconfiguration;
/// Provides the serializable curve-bootstrap configuration.
pub mod curveconfiguration;
/// Orders curve dependencies and calibrates the linked discount and forwarding curves.
pub mod multicurvebootstrapper;

/// Associates a constructed curve with its input quotes and calibration map.
mod quotedcurve;

/// Absolute residual tolerance used to solve and accept curve calibrations.
const CALIBRATION_TOLERANCE: f64 = 1e-12;

/// An exhausted solver may still supply a candidate and a Jacobian.
fn require_convergence<T>(solution: &OptimizerSolution<T>) -> Result<()> {
    if matches!(solution.status(), SolutionStatus::Converged)
        && solution.f().abs() < CALIBRATION_TOLERANCE
    {
        return Ok(());
    }
    Err(QSError::SolverErr(format!(
        "calibration status {:?}, residual {:e}, tolerance {CALIBRATION_TOLERANCE:e}",
        solution.status(),
        solution.f()
    )))
}
