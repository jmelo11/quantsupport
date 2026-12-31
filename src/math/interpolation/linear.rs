use std::cmp::Ordering;

use crate::{
    ad::recorded::Recorded,
    math::interpolation::interpolator::StaticInterpolate,
    utils::errors::{QSError, Result},
};

/// Piecewise-linear interpolation between adjacent knots.
///
/// Knots must be strictly increasing, with at least two points and matching
/// coordinate and value lengths. Malformed arrays can panic. Extrapolation
/// extends the nearest endpoint segment when enabled.
#[derive(Clone)]
pub struct LinearInterpolator {}

impl StaticInterpolate<f64> for LinearInterpolator {
    fn interpolate(x: f64, x_: &[f64], y_: &[f64], enable_extrapolation: bool) -> Result<f64> {
        let index =
            match x_.binary_search_by(|&probe| probe.partial_cmp(&x).unwrap_or(Ordering::Equal)) {
                Ok(index) | Err(index) => index,
            };

        let (Some(first_x), Some(last_x)) = (x_.first(), x_.last()) else {
            return Err(QSError::InterpolationErr(
                "Interpolation data must contain at least one x value.".into(),
            ));
        };

        if !enable_extrapolation && (x < *first_x || x > *last_x) {
            return Err(QSError::InterpolationErr(
                "Extrapolation is not enabled, and the provided value is outside the range.".into(),
            ));
        }

        let y = match index {
            0 => y_[0] + (x - x_[0]) * (y_[1] - y_[0]) / (x_[1] - x_[0]),
            index if index == x_.len() => {
                y_[index - 1]
                    + (x - x_[index - 1]) * (y_[index - 1] - y_[index - 2])
                        / (x_[index - 1] - x_[index - 2])
            }
            _ => {
                y_[index - 1]
                    + (x - x_[index - 1]) * (y_[index] - y_[index - 1])
                        / (x_[index] - x_[index - 1])
            }
        };
        Ok(y)
    }
}

impl StaticInterpolate<Recorded> for LinearInterpolator {
    fn interpolate(
        x: Recorded,
        x_: &[Recorded],
        y_: &[Recorded],
        enable_extrapolation: bool,
    ) -> Result<Recorded> {
        let index =
            match x_.binary_search_by(|&probe| probe.partial_cmp(&x).unwrap_or(Ordering::Equal)) {
                Ok(index) | Err(index) => index,
            };

        let (Some(first_x), Some(last_x)) = (x_.first(), x_.last()) else {
            return Err(QSError::InterpolationErr(
                "Interpolation data must contain at least one x value.".into(),
            ));
        };

        if !enable_extrapolation && (x < *first_x || x > *last_x) {
            return Err(QSError::InterpolationErr(
                "Extrapolation is not enabled, and the provided value is outside the range.".into(),
            ));
        }

        let y = match index {
            0 => y_[0] + (x - x_[0]) * (y_[1] - y_[0]) / (x_[1] - x_[0]),
            index if index == x_.len() => {
                y_[index - 1]
                    + (x - x_[index - 1]) * (y_[index - 1] - y_[index - 2])
                        / (x_[index - 1] - x_[index - 2])
            }
            _ => {
                y_[index - 1]
                    + (x - x_[index - 1]) * (y_[index] - y_[index - 1])
                        / (x_[index] - x_[index - 1])
            }
        };
        Ok(y)
    }
}

#[cfg(test)]
mod tests {
    use super::LinearInterpolator;
    use crate::{
        ad::{recorded::Recorded, recording::Recording},
        math::interpolation::interpolator::StaticInterpolate,
    };

    #[test]
    fn linear_interpolation_extends_the_endpoint_segment_only_when_enabled() -> crate::TestResult {
        let knots = [0.0, 1.0];
        let values = [0.0, 1.0];
        for query in [-0.5, 0.0, 0.5, 1.0, 1.5] {
            let extended = LinearInterpolator::interpolate(query, &knots, &values, true)?;
            assert!((extended - query).abs() < 1e-12);
            let restricted = LinearInterpolator::interpolate(query, &knots, &values, false);
            assert_eq!(restricted.is_ok(), (0.0..=1.0).contains(&query), "{query}");
        }
        Ok(())
    }

    #[test]
    fn linear_midpoint_gives_both_pillars_equal_weight() -> crate::TestResult {
        Recording::start();
        let knots = [Recorded::from(0.0), Recorded::from(1.0)];
        let pillars = [Recorded::new(0.0), Recorded::new(1.0)];
        let midpoint =
            LinearInterpolator::interpolate(Recorded::from(0.5), &knots, &pillars, true)?;
        assert!((midpoint.value() - 0.5).abs() < 1e-12);
        midpoint.differentiate()?;
        for pillar in pillars {
            let weight = pillar.derivative()?.value();
            assert!((weight - 0.5).abs() < 1e-12, "weight {weight}");
        }
        Recording::stop();
        Ok(())
    }
}
