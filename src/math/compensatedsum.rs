//! Numerically stable accumulation of finite scalar values.

use std::{iter::Sum, ops::AddAssign};

use crate::{
    ad::scalar::Scalar,
    utils::errors::{QSError, Result},
};

/// Neumaier compensated sum that preserves small terms after large offsets.
///
/// Use for balances or cash flows spanning many orders of magnitude. For
/// example, adding 1 to 10^16 before subtracting 10^16 should leave 1.
/// The running total and its correction retain the input scalar type, so
/// recorded amounts keep their sensitivity to the original cash flows.
///
/// For checked, incremental input use [`Self::add`]. The usual `+=` and
/// iterator `sum` operations propagate nonfinite values for callers that
/// validate the complete balance at a reporting or trading boundary.
#[derive(Clone, Copy, Default)]
pub struct CompensatedSum<T: Scalar = f64> {
    running_total: T,
    correction: T,
}

impl<T: Scalar> AddAssign<T> for CompensatedSum<T> {
    fn add_assign(&mut self, term: T) {
        let next = self.running_total.add_val(term);
        let rounding = if self.running_total.value().abs() >= term.value().abs() {
            self.running_total.sub_val(next).add_val(term)
        } else {
            term.sub_val(next).add_val(self.running_total)
        };
        self.correction = self.correction.add_val(rounding);
        self.running_total = next;
    }
}

impl<T: Scalar> Sum<T> for CompensatedSum<T> {
    fn sum<I: Iterator<Item = T>>(terms: I) -> Self {
        let mut sum = Self::default();
        for term in terms {
            sum += term;
        }
        sum
    }
}

impl<T: Scalar> CompensatedSum<T> {
    /// Adds a finite term while retaining the floating-point rounding correction.
    ///
    /// # Errors
    /// Rejects nonfinite inputs or overflow without changing the sum.
    pub fn add(&mut self, term: T) -> Result<()> {
        let mut updated = *self;
        updated += term;
        if !term.value().is_finite() || !updated.running_total.value().is_finite() {
            return Err(QSError::InvalidValueErr(
                "Nonfinite aggregation result".into(),
            ));
        }
        if !(updated.running_total.value() + updated.correction.value()).is_finite() {
            return Err(QSError::InvalidValueErr("Aggregation overflow".into()));
        }
        *self = updated;
        Ok(())
    }

    /// Returns the sum including its rounding correction.
    #[must_use]
    pub fn total(&self) -> T {
        self.running_total.add_val(self.correction)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        ad::{Recorded, Recording, RecordingScope},
        math::compensatedsum::CompensatedSum,
        utils::errors::Result,
    };

    #[test]
    fn small_receipt_survives_large_offsets_and_a_rejected_amount() -> Result<()> {
        let mut receipts = CompensatedSum::default();
        for amount in [1e16, 1.0, -1e16] {
            receipts.add(amount)?;
        }
        let summed = [1e16, 1.0, -1e16].into_iter().sum::<CompensatedSum>();
        assert_eq!(summed.total(), 1.0);
        assert!(receipts.add(f64::INFINITY).is_err());
        assert_eq!(receipts.total(), 1.0);
        Ok(())
    }

    #[test]
    fn correcting_a_rounded_sum_preserves_the_small_receipts_derivative() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let receipt = Recorded::new(1.0);
        let mut balance = CompensatedSum::default();
        balance.add(receipt)?;
        balance.add(Recorded::constant(1e16))?;
        balance.add(Recorded::constant(-1e16))?;
        let remaining = balance.total();
        remaining.differentiate()?;
        assert_eq!(remaining.value(), 1.0);
        assert_eq!(receipt.derivative()?.value(), 1.0);
        Ok(())
    }
}
