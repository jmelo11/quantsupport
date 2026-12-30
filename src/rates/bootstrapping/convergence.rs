//! Shared acceptance criteria for calibrated curves.

use crate::{
    math::solvers::solvertraits::{OptimizerSolution, SolutionStatus},
    utils::errors::{QSError, Result},
};

/// Absolute residual tolerance used to solve and accept curve calibrations.
pub const CALIBRATION_TOLERANCE: f64 = 1e-12;

/// An exhausted solver may still supply a candidate and a Jacobian.
pub fn require_convergence<T>(solution: &OptimizerSolution<T>) -> Result<()> {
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
