//! Yield curves and the numerical forward calculation shared by curve implementations.

use crate::{
    ad::scalar::Scalar,
    utils::errors::{QSError, Result},
};

use self::interestratestermstructure::InterestRatesTermStructure;

/// Provides the yield curve composed from multiple term structures.
pub mod compositetermstructure;
/// Provides the discount-factor term structure.
pub mod discounttermstructure;
/// Provides the flat-forward term structure.
pub mod flatforwardtermstructure;
/// Provides the common interest-rate term-structure interface.
pub mod interestratestermstructure;
/// Provides the spreaded term structure.
pub mod spreadtermstructure;
/// Provides the tenor-based zero-rate term structure.
pub mod tenorbasedzeroratetermstructure;
/// Provides the zero-rate term structure.
pub mod zeroratetermstructure;

/// Provides a numerical view of a recorded curve for calculations that do not record sensitivities.
pub mod primalcurve;

/// Use a local log-discount slope for curves without an analytic derivative.
fn numerical_local_forward<T: Scalar>(
    curve: &(impl InterestRatesTermStructure<T> + ?Sized),
    maturity: f64,
) -> Result<T> {
    let log_discount = |time| {
        let factor = curve.discount_factor_from_time(time)?;
        if factor <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Nonpositive discount factor".into(),
            ));
        }
        Ok(factor.ln())
    };
    let initial = log_discount(maturity)?;
    // Cancel first-order truncation error with two slopes in the same direction.
    let slope = |step: f64| -> Result<T> {
        let near = initial.sub_val(log_discount(maturity + step)?);
        let far = initial.sub_val(log_discount((2.0_f64).mul_add(step, maturity))?);
        Ok(near
            .mul_val(T::scalar(4.0))
            .sub_val(far)
            .div_val(T::scalar(2.0 * step)))
    };
    let step = f64::EPSILON.cbrt() * maturity.max(1.0);
    match slope(step) {
        Err(QSError::InterpolationErr(_)) if maturity >= 2.0 * step => slope(-step),
        result => result,
    }
}
