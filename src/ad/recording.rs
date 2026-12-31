//! Recording pricing operations for automatic differentiation.

use super::recorded::{Recorded, SavedRecording};

/// Records the operations used to calculate a price and its derivatives.
///
/// For a Monte Carlo valuation, build the market inputs once and call
/// [`Self::checkpoint`]. Call [`Self::restart`] before each path to reuse the
/// same market inputs. Each path can then add its contribution to the
/// derivatives. Call [`Self::release_checkpoint`] after the last path.
pub struct Recording;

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
    use super::{Recording, RecordingScope};
    use crate::{
        ad::{compiler::compileerror::CompileError, expressions::graph::Graph, recorded::Recorded},
        utils::errors::Result,
    };

    #[test]
    fn graph_capture_restores_the_market_checkpoint() -> std::result::Result<(), CompileError> {
        let _scope = RecordingScope::new();
        Recording::start();
        let quote = Recorded::new(0.03);
        Recording::checkpoint();
        let before = Recording::state();
        let graph = Graph::trace(&[2.0], |x| x[0] * x[0])?;
        assert_eq!(graph.input_count(), 1);
        assert_eq!(Recording::state(), before);

        let failed = Graph::trace(&[2.0], |x| Recorded::from(x[0].value()));
        assert!(matches!(failed, Err(CompileError::DynamicControlFlow)));
        assert_eq!(Recording::state(), before);
        assert!(quote.is_recorded());
        Ok(())
    }

    #[test]
    fn clearing_market_inputs_preserves_recording_status() {
        let _scope = RecordingScope::new();
        Recording::start();
        let quote = Recorded::new(0.03);
        Recording::checkpoint();
        Recording::clear();
        assert_eq!(Recording::state(), (0, 0, true));
        assert!(!quote.is_recorded());
        Recording::stop();
        Recording::clear();
        assert!(!Recording::is_active());
        assert_eq!(Recording::operation_count(), 0);
    }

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
