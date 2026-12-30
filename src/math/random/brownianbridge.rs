//! Conditional sampling of Brownian paths on irregular time grids.

use crate::{
    ad::scalar::Scalar,
    utils::errors::{QSError, Result},
};

/// Sample a standard Brownian path conditional on zero at both endpoints.
///
/// At an interior time `t` over a horizon `T` the variance is `t(T − t)/T`.
/// The path can vary inside a period while its end value remains fixed.
/// For instance, normalizing `exp(σ B(t))` across delivery dates produces
/// positive shares of a previously chosen total.
///
/// Supply strictly increasing positive observation times including the
/// endpoint, and one independent standard normal per interior time.
/// The output corresponds to those times and includes the final zero.
///
/// # Errors
/// Rejects empty or invalid time grids, mismatched lengths and nonfinite inputs.
pub fn brownian_bridge<T: Scalar>(times: &[f64], innovations: &[T]) -> Result<Vec<T>> {
    let Some((&horizon, interior)) = times.split_last() else {
        return Err(QSError::InvalidValueErr(
            "Empty Brownian bridge grid".into(),
        ));
    };
    if !horizon.is_finite() || horizon <= 0.0 || innovations.len() != interior.len() {
        return Err(QSError::InvalidValueErr(
            "Invalid Brownian bridge horizon or draw count".into(),
        ));
    }

    let mut path = Vec::with_capacity(times.len());
    let mut previous = 0.0;
    let mut value = T::zero();
    for (&time, &innovation) in interior.iter().zip(innovations) {
        if !(previous < time && time < horizon && innovation.value().is_finite()) {
            return Err(QSError::InvalidValueErr(format!(
                "Invalid Brownian bridge observation at {time}"
            )));
        }
        // Condition on the previous observation and the pinned endpoint.
        let remaining = (horizon - time) / (horizon - previous);
        let deviation = ((time - previous) * remaining).sqrt();
        let mean = value.mul_val(T::scalar(remaining));
        value = mean.add_val(innovation.mul_val(T::scalar(deviation)));
        path.push(value);
        previous = time;
    }
    path.push(T::zero());
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_conditions_on_the_previous_value_and_ends_at_zero() -> Result<()> {
        let path = brownian_bridge(&[1.0, 2.0, 4.0], &[2.0, 0.0])?;
        assert!((path[0] - 3.0_f64.sqrt()).abs() < 1e-14);
        assert!((path[1] - 2.0 / 3.0_f64.sqrt()).abs() < 1e-14);
        assert_eq!(path[2], 0.0);
        assert_eq!(brownian_bridge::<f64>(&[1.0], &[])?, [0.0]);
        Ok(())
    }

    #[test]
    fn bridge_requires_increasing_times_and_one_finite_draw_per_interior_time() {
        assert!(brownian_bridge::<f64>(&[], &[]).is_err());
        assert!(brownian_bridge::<f64>(&[1.0, 2.0], &[]).is_err());
        assert!(brownian_bridge(&[1.0, 1.0], &[0.0]).is_err());
        assert!(brownian_bridge(&[1.0, 2.0], &[f64::NAN]).is_err());
        assert!(brownian_bridge(&[f64::NAN, 2.0], &[0.0]).is_err());
    }
}
