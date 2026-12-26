//! Recording pricing operations for automatic differentiation.

use super::recorded::{Recorded, SavedRecording};

/// Records the operations used to calculate a price and its derivatives.
///
/// For a Monte Carlo valuation, build the market inputs once and call
/// [`Self::checkpoint`]. Call [`Self::restart`] before each path to reuse the
/// same market inputs. Each path can then add its contribution to the
/// derivatives. Call [`Self::release_checkpoint`] after the last path.
pub struct Recording;

impl Recording {
    /// Starts a new recording of arithmetic operations.
    pub fn start() {
        Recorded::begin_recording();
    }
    /// Stops recording operations and keeps the calculated input derivatives available.
    pub fn stop() {
        Recorded::end_recording();
    }
    /// Returns whether operations are being recorded.
    #[must_use]
    pub fn is_active() -> bool {
        Recorded::recording_enabled()
    }
    /// Clears recorded operations without changing whether recording is active.
    pub fn clear() {
        Recorded::clear_recording();
    }
    /// Saves the market and model calculations shared by all paths.
    pub fn checkpoint() {
        Recorded::checkpoint_recording();
    }
    /// Discards the previous path’s operations and returns to the checkpoint.
    pub fn restart() {
        Recorded::restart_recording();
    }
    /// Releases the checkpoint. The accumulated derivatives include the shared calculations.
    pub fn release_checkpoint() {
        Recorded::release_recording_checkpoint();
    }
    /// Clears the input derivatives from prior native executions.
    pub fn reset_derivatives() {
        Recorded::reset_derivatives();
    }
    /// Returns the operation count, checkpoint position and recording state.
    #[must_use]
    pub fn state() -> (usize, usize, bool) {
        Recorded::recording_state()
    }
    /// Returns the number of operations in the current capture.
    #[must_use]
    pub fn operation_count() -> usize {
        Recorded::recording_operation_count()
    }
}

/// Temporarily suspends a recording while another calculation runs independently.
pub struct RecordingScope {
    saved: Option<SavedRecording>,
}
impl RecordingScope {
    /// Suspends the enclosing capture until this scope is dropped.
    #[must_use]
    pub fn new() -> Self {
        Self {
            saved: Some(Recorded::suspend_recording()),
        }
    }
}
impl Default for RecordingScope {
    /// Suspends the enclosing compiler capture for an isolated scope.
    fn default() -> Self {
        Self::new()
    }
}
impl Drop for RecordingScope {
    /// Restores the suspended capture when isolated construction finishes or unwinds.
    fn drop(&mut self) {
        if let Some(saved) = self.saved.take() {
            Recorded::restore_recording(saved);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::errors::Result;

    /// For a shared coefficient x² and path weights 2 and 3, the derivative is 2x(2 + 3).
    #[test]
    fn native_path_gradients_include_setup_dependencies_once() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let input = Recorded::new(2.0);
        let coefficient = input * input;
        Recording::checkpoint();
        for draw in [2.0, 3.0] {
            Recording::restart();
            (coefficient * draw).differentiate_accumulating()?;
        }
        Recording::release_checkpoint();
        assert!((input.derivative()?.value() - 20.0).abs() < 1e-12);
        Recording::stop();
        Ok(())
    }

    #[test]
    fn isolated_market_construction_restores_the_enclosing_capture() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let input = Recorded::new(2.0);
        let before = Recording::state();
        {
            let _market_scope = RecordingScope::new();
            Recording::start();
            let unrelated = Recorded::new(7.0);
            (unrelated * unrelated).differentiate()?;
        }
        assert_eq!(before, Recording::state());
        (input * input).differentiate()?;
        assert!((input.derivative()?.value() - 4.0).abs() < 1e-12);
        Ok(())
    }

    /// If the curve node changes by −0.8 per unit of the quote, the price 1/node
    /// has derivative 0.8/node² with respect to the quote.
    #[test]
    fn calibrated_input_maps_are_native_expressions() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let quote = Recorded::new(0.03);
        let node = Recorded::new(0.9);
        assert!(node.set_linearization(&[], &[-0.8]).is_err());
        assert!(node.set_linearization(&[quote], &[]).is_err());
        node.set_linearization(&[quote], &[-0.8])?;
        let price = Recorded::one() / node;
        price.differentiate()?;
        assert!((quote.derivative()?.value() - 0.8 / 0.81).abs() < 1e-12);
        let jacobian = Recorded::jacobian(&[quote], &[price])?;
        assert!((jacobian[0][0] - 0.8 / 0.81).abs() < 1e-12);
        assert!((quote.derivative()?.value() - jacobian[0][0]).abs() < 1e-12);
        Ok(())
    }
}
