use serde::{Deserialize, Serialize};

use crate::{
    ad::scalar::Scalar,
    utils::errors::{QSError, Result},
};

/// Contractual loan amortization before conditional prepayment and default.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum LoanRepaymentStructure {
    /// Interest only, with all surviving principal due at maturity.
    Bullet,
    /// Level scheduled instalments, recalculated at coupon/reset changes.
    /// Stub periods retain the same instalment with actual interest accrual.
    French,
    /// French instalments leaving a fraction of original principal for maturity.
    Balloon {
        /// Residual fraction in [0, 1], reduced proportionally by prepayments.
        residual_fraction: f64,
    },
}

impl LoanRepaymentStructure {
    /// Check the share of the original principal held back to maturity.
    ///
    /// # Errors
    /// A balloon must be a finite fraction in `[0, 1]`.
    pub fn validate_parameters(&self) -> Result<()> {
        if let Self::Balloon { residual_fraction } = self {
            if !(0.0..=1.0).contains(residual_fraction) {
                return Err(QSError::InvalidValueErr(
                    "Loan balloon fraction must be in [0, 1]".into(),
                ));
            }
        }
        Ok(())
    }

    /// Fraction of original principal excluded from level instalments.
    ///
    /// A French loan amortizes to zero and a balloon loan to the specified
    /// fraction. A bullet loan has no amortizing instalments and returns
    /// `None`. A projection scales any balloon by the share surviving prepayment.
    #[must_use]
    pub const fn installment_residual_fraction(&self) -> Option<f64> {
        match self {
            Self::Bullet => None,
            Self::French => Some(0.0),
            Self::Balloon { residual_fraction } => Some(*residual_fraction),
        }
    }
}

/// Calculates a level instalment with an optional residual principal payment.
/// Uses the supplied period rates, retaining scalar derivatives through balances.
///
/// # Errors
/// Rejects nonfinite period rates, nonpositive compounding factors or annuity factors,
/// and a nonfinite installment.
pub fn level_installment<N: Scalar>(
    principal: N,
    residual: N,
    period_rates: impl Iterator<Item = N>,
) -> Result<N> {
    let mut discount = N::one();
    let mut annuity = N::zero();
    for rate in period_rates {
        let compound = N::one().add_val(rate);
        if !compound.value().is_finite() || compound.value() <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Invalid loan amortization rate".into(),
            ));
        }
        discount = discount.div_val(compound);
        annuity = annuity.add_val(discount);
    }
    let payment = principal
        .sub_val(residual.mul_val(discount))
        .div_val(annuity);
    if !payment.value().is_finite() || annuity.value() <= 0.0 {
        return Err(QSError::InvalidValueErr(
            "Invalid loan annuity factor".into(),
        ));
    }
    Ok(payment)
}
