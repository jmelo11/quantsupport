//! Numerical instantaneous forwards for curves without an analytic slope.

use crate::{
    ad::scalar::Scalar,
    utils::errors::{QSError, Result},
};

use super::interestratestermstructure::InterestRatesTermStructure;

/// Use a local log-discount slope for curves without an analytic derivative.
pub fn numerical_local_forward<T: Scalar>(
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
