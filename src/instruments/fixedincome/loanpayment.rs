//! Loan principal and interest settlement for valuation and cashflow projections.
//!
//! [`PrincipalDue`] expresses the contractual payment rule. [`project_payment`]
//! turns it into a [`LoanPayment`] before discounting. For example, on 100 of
//! principal with 20 scheduled and a conditional prepayment fraction of 10%,
//! the borrower prepays 8 and the closing balance is 72. At a 6% coupon over
//! one quarter, accrued interest is 1.50 on the original 100. A report between
//! payment dates can recognize interest with zero scheduled principal.

use super::loanrepaymentstructure::level_installment;
use crate::{
    ad::scalar::Scalar,
    utils::errors::{QSError, Result},
};

/// Recalculate a level instalment when a floating coupon resets.
///
/// The instalment amortizes `principal` to the final balloon `residual`.
/// Remaining contractual year fractions allow a stub period to contribute
/// a different amount of interest from a regular period.
///
/// # Errors
/// Rejects invalid discount factors or a nonfinite instalment.
pub fn reset_installment<N: Scalar>(
    principal: N,
    residual: N,
    rate: N,
    fractions: impl Iterator<Item = f64>,
) -> Result<N> {
    level_installment(
        principal,
        residual,
        fractions.map(|fraction| rate.mul_val(N::scalar(fraction))),
    )
}

/// Principal due after the period's interest accrues. A report can split a
/// coupon, so the level payment uses the full contractual accrual fraction.
#[derive(Clone, Copy)]
pub enum PrincipalDue<T> {
    /// Specified repayment amount, including zero on a reporting date.
    Amount(T),
    /// Repay the part of a level instalment left after coupon interest.
    Level {
        /// Full contractual payment for this period.
        installment: T,
        /// Accrual year fraction of the full coupon.
        fraction: f64,
    },
    /// Clear the surviving balance.
    Maturity,
}

impl<T: Scalar> PrincipalDue<T> {
    /// Principal implied by the latest known coupon and instalment.
    #[must_use]
    pub fn amount(self, opening: T, annual_interest: T) -> T {
        match self {
            Self::Amount(amount) => amount,
            Self::Maturity => opening,
            Self::Level {
                installment,
                fraction,
            } => installment.sub_val(annual_interest.mul_val(T::scalar(fraction))),
        }
    }
}

/// Unsigned interest, principal and balance for one accrual interval.
///
/// Scheduled and prepaid principal reduce exposure independently. The caller
/// applies the bank's receiving or paying sign and any valuation adjustments
/// for discounting, default and recovery.
pub struct LoanPayment<T> {
    interest: T,
    principal: T,
    prepaid: T,
    balance: T,
    retained: T,
}

impl<T: Copy> LoanPayment<T> {
    /// Interest accrued on the opening balance.
    #[must_use]
    pub const fn interest(&self) -> T {
        self.interest
    }

    /// Scheduled principal repaid.
    #[must_use]
    pub const fn principal(&self) -> T {
        self.principal
    }

    /// Unscheduled principal repaid.
    #[must_use]
    pub const fn prepaid(&self) -> T {
        self.prepaid
    }

    /// Closing balance after both repayments.
    #[must_use]
    pub const fn balance(&self) -> T {
        self.balance
    }

    /// Fraction of the scheduled balance surviving prepayment.
    #[must_use]
    pub const fn retained(&self) -> T {
        self.retained
    }
}

/// Accrue on opening principal, settle the scheduled amount, then evaluate
/// conditional prepayment on the surviving balance.
///
/// The retained share scales subsequent regular instalments and the residual balloon.
///
/// # Errors
/// Rejects principal outside the opening balance and propagates prepayment errors.
pub fn project_payment<T: Scalar>(
    opening: T,
    rate: T,
    years: f64,
    due: PrincipalDue<T>,
    prepayment: impl FnOnce(T) -> Result<T>,
) -> Result<LoanPayment<T>> {
    let coupon = opening.mul_val(rate);
    let principal = due.amount(opening, coupon);
    if principal.value() < -1e-8 || principal.value() > opening.value() + 1e-8 {
        return Err(QSError::InvalidValueErr(
            "Loan amortization must retain nonincreasing principal".into(),
        ));
    }
    // At maturity principal is the balance itself. Clipping it against the
    // same active scalar would create an artificial tie in the AD graph.
    let principal = if matches!(due, PrincipalDue::Level { .. }) {
        principal.max_val(T::zero()).min_val(opening)
    } else {
        principal
    };
    let remaining = opening.sub_val(principal);
    let probability = if remaining.value() > 0.0 {
        prepayment(remaining)?
    } else {
        T::zero()
    };
    let retained = T::one().sub_val(probability);
    Ok(LoanPayment {
        interest: coupon.mul_val(T::scalar(years)),
        principal,
        prepaid: remaining.mul_val(probability),
        balance: remaining.mul_val(retained),
        retained,
    })
}
