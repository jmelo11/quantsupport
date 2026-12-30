//! Conditional repayment assumptions shared by loan pricing and balance sheet projections.

use crate::{ad::scalar::Scalar, utils::errors::Result};

use super::{
    prepaymentmodelconfiguration::PrepaymentModelConfiguration,
    prepaymentmodelstate::PrepaymentModelState,
};

/// Extension point for conditional loan prepayment probabilities, including AD models.
///
/// The pricer calls the model after scheduled principal and reduces future
/// expected receipts by the returned interval probability. Implementations can
/// retain scalar AD dependencies on observed rates and outstanding principal.
pub trait PrepaymentModel<T: Scalar>: Send + Sync {
    /// Check the model's own assumptions before a loan or a portfolio accepts it.
    ///
    /// The default is for functions with no static constraints. Check any
    /// required market observations inside [`Self::conditional_prepayment_probability`]
    /// when the exposure for the period becomes available.
    ///
    /// # Errors
    /// Return an error if the model cannot produce a valid probability from
    /// its parameters, for example if the floor exceeds the cap.
    fn validate_parameters(&self) -> Result<()> {
        Ok(())
    }

    /// Portable terms for re-evaluating the contract with a different scalar.
    /// Custom callbacks can instead be supplied directly on the target portfolio.
    fn configuration(&self) -> Option<&PrepaymentModelConfiguration<T>> {
        None
    }

    /// Whether this model requires an observed refinancing benchmark index rate.
    ///
    /// Defaults to `false`. Return `true` to require an explicit refinancing
    /// benchmark index on the loan pricer. Otherwise the benchmark rate is zero.
    fn requires_refinancing_benchmark(&self) -> bool {
        false
    }
    /// Returns a probability in [0, 1] conditional on surviving to this interval.
    ///
    /// An annual CPR must be converted using the state's year fraction, for
    /// example `1 - (1 - CPR)^year_fraction`. The result applies to the balance
    /// immediately after scheduled principal.
    ///
    /// # Errors
    /// Returns an error for invalid parameters or unavailable observations.
    fn conditional_prepayment_probability(&self, state: &PrepaymentModelState<T>) -> Result<T>;
}

impl<T: Scalar, F> PrepaymentModel<T> for F
where
    F: Fn(&PrepaymentModelState<T>) -> Result<T> + Send + Sync,
{
    /// Calls the supplied closure using the loan observations for this interval.
    ///
    /// # Errors
    /// Propagates errors returned by the closure.
    fn conditional_prepayment_probability(&self, state: &PrepaymentModelState<T>) -> Result<T> {
        self(state)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        models::prepaymentmodelstate::PrepaymentModelState, time::date::Date, utils::errors::Result,
    };

    #[test]
    fn a_custom_rule_cannot_repay_more_than_the_surviving_balance() -> Result<()> {
        let start_date = Date::new(2026, 1, 1);
        let exposure =
            PrepaymentModelState::new(start_date, start_date + 30, 1.0 / 12.0, 100.0, 0.06, 0.04);
        let custom_rule = |state: &PrepaymentModelState<f64>| -> Result<f64> {
            Ok(state.contractual_coupon_rate().max(0.0))
        };
        assert_eq!(exposure.prepayment_probability(&custom_rule)?, 0.06);
        for probability in [-0.1, 1.01, f64::NAN, f64::INFINITY] {
            let rule = |_: &PrepaymentModelState<f64>| Ok(probability);
            assert!(exposure.prepayment_probability(&rule).is_err());
        }
        Ok(())
    }
}
