use std::cmp::Ordering;

use crate::{
    ad::recorded::Recorded,
    math::interpolation::interpolator::StaticInterpolate,
    utils::errors::{QSError, Result},
};

/// # `LogLinearInterpolator`
/// Log-linear interpolator.
///
/// Requires matching arrays, at least two strictly increasing knots, and
/// positive ordinates. Inputs are not validated; malformed arrays can panic
/// and invalid logarithms can yield nonfinite values. Extrapolation extends
/// the endpoint segment in log-value space.
#[derive(Clone)]
pub struct LogLinearInterpolator {}

impl StaticInterpolate<f64> for LogLinearInterpolator {
    fn interpolate(x: f64, x_: &[f64], y_: &[f64], enable_extrapolation: bool) -> Result<f64> {
        let index =
            match x_.binary_search_by(|&probe| probe.partial_cmp(&x).unwrap_or(Ordering::Less)) {
                Ok(index) | Err(index) => index,
            };

        let (Some(first_x), Some(last_x)) = (x_.first(), x_.last()) else {
            return Err(QSError::InterpolationErr(
                "Interpolation data must contain at least one x value.".into(),
            ));
        };

        if !(enable_extrapolation || (x >= *first_x && x <= *last_x)) {
            return Err(QSError::InterpolationErr(
                "Extrapolation is not enabled, and the provided value is outside the range.".into(),
            ));
        }

        let y = match index {
            0 => y_[0] * (y_[1] / y_[0]).powf((x - x_[0]) / (x_[1] - x_[0])),
            idx if idx == x_.len() => {
                y_[idx - 1]
                    * (y_[idx - 1] / y_[idx - 2])
                        .powf((x - x_[idx - 1]) / (x_[idx - 1] - x_[idx - 2]))
            }
            _ => {
                y_[index - 1]
                    * (y_[index] / y_[index - 1])
                        .powf((x - x_[index - 1]) / (x_[index] - x_[index - 1]))
            }
        };
        Ok(y)
    }
}

impl StaticInterpolate<Recorded> for LogLinearInterpolator {
    fn interpolate(
        x: Recorded,
        x_: &[Recorded],
        y_: &[Recorded],
        enable_extrapolation: bool,
    ) -> Result<Recorded> {
        let index =
            match x_.binary_search_by(|&probe| probe.partial_cmp(&x).unwrap_or(Ordering::Less)) {
                Ok(index) | Err(index) => index,
            };

        let (Some(first_x), Some(last_x)) = (x_.first(), x_.last()) else {
            return Err(QSError::InterpolationErr(
                "Interpolation data must contain at least one x value.".into(),
            ));
        };

        if !(enable_extrapolation || ((&x >= first_x) && (&x <= last_x))) {
            return Err(QSError::InterpolationErr(
                "Extrapolation is not enabled, and the provided value is outside the range.".into(),
            ));
        }

        let y = match index {
            0 => y_[0] * (y_[1] / y_[0]).pow_expr((x - x_[0]) / (x_[1] - x_[0])),
            idx if idx == x_.len() => {
                y_[idx - 1]
                    * (y_[idx - 1] / y_[idx - 2])
                        .pow_expr((x - x_[idx - 1]) / (x_[idx - 1] - x_[idx - 2]))
            }
            _ => {
                y_[index - 1]
                    * (y_[index] / y_[index - 1])
                        .pow_expr((x - x_[index - 1]) / (x_[index] - x_[index - 1]))
            }
        };
        Ok(y)
    }
}

#[cfg(test)]
mod tests {
    use super::LogLinearInterpolator;
    use crate::math::interpolation::interpolator::StaticInterpolate;

    #[test]
    fn loglinear_midpoint_is_the_geometric_mean() -> crate::TestResult {
        let knots = [0.0, 1.0];
        let values = [0.1, 1.0];
        let midpoint = LogLinearInterpolator::interpolate(0.5, &knots, &values, true)?;
        let geometric_mean = (values[0] * values[1]).sqrt();
        assert!((midpoint - geometric_mean).abs() < 1e-10);
        Ok(())
    }
}
