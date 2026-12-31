use super::{extrapolation::ExtrapolationPolicy, multilinear::PreparedGrid};
use crate::ad::{recorded::Recorded, scalar::Scalar};

/// Numeric behavior required for bilinear interpolation.
pub trait BilinearValue: Scalar {
    /// Linearly interpolates between `a` and `b` using scalar weight `t`.
    fn lerp(a: Self, b: Self, t: f64) -> Self;
}

impl BilinearValue for f64 {
    fn lerp(a: Self, b: Self, t: f64) -> Self {
        (b - a).mul_add(t, a)
    }
}

impl BilinearValue for Recorded {
    fn lerp(a: Self, b: Self, t: f64) -> Self {
        a + (b - a) * t
    }
}

/// Input point for bilinear interpolation.
#[derive(Clone)]
pub struct BilinearPoint<T: Scalar> {
    x: f64,
    y: f64,
    value: T,
}

impl<T: Scalar> BilinearPoint<T> {
    /// Associates an observed value with its interpolation coordinates.
    #[must_use]
    pub const fn new(x: f64, y: f64, value: T) -> Self {
        Self { x, y, value }
    }

    /// X coordinate.
    #[must_use]
    pub const fn x(&self) -> f64 {
        self.x
    }

    /// Y coordinate.
    #[must_use]
    pub const fn y(&self) -> f64 {
        self.y
    }

    /// Point value.
    #[must_use]
    pub const fn value(&self) -> T {
        self.value
    }
}

/// Bilinear interpolation over rectangular or sparse x/y slices.
pub struct BilinearInterpolator;

impl BilinearInterpolator {
    /// Interpolates with an explicit policy for queries outside each slice.
    ///
    /// `Flat` clamps each axis to its nearest available boundary, treating a
    /// singleton axis as constant. Invalid grids and non-finite queries
    /// return `None` under either policy.
    #[must_use]
    pub fn interpolate_with_extrapolation<T: BilinearValue>(
        x: f64,
        y: f64,
        points: Vec<BilinearPoint<T>>,
        extrapolation: ExtrapolationPolicy,
    ) -> Option<T> {
        PreparedGrid::interpolate_points(
            [x, y],
            points
                .into_iter()
                .map(|point| ([point.x, point.y], point.value))
                .collect(),
            extrapolation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{BilinearInterpolator, BilinearPoint};
    use crate::{ad::recorded::Recorded, math::interpolation::extrapolation::ExtrapolationPolicy};

    fn point(x: f64, y: f64) -> BilinearPoint<f64> {
        BilinearPoint {
            x,
            y,
            value: [1.0, 2.0 * x, 3.0 * y, 4.0 * x * y].into_iter().sum(),
        }
    }

    #[test]
    fn bilinear_reproduces_nodes_edges_and_cross_terms() -> crate::TestResult {
        let points = vec![
            point(0.0, 0.0),
            point(0.0, 1.0),
            point(1.0, 0.0),
            point(1.0, 1.0),
        ];
        for x in [0.0, 0.25, 1.0] {
            for y in [0.0, 0.75, 1.0] {
                let actual = BilinearInterpolator::interpolate_with_extrapolation(
                    x,
                    y,
                    points.clone(),
                    ExtrapolationPolicy::Reject,
                )
                .ok_or("in-grid query")?;
                assert!((actual - point(x, y).value).abs() < 1e-12);
            }
        }
        Ok(())
    }

    #[test]
    fn bilinear_supports_singleton_axes_and_flat_extrapolation() -> crate::TestResult {
        for (x, y, points, expected) in [
            (0.0, 0.5, vec![point(0.0, 0.0), point(0.0, 1.0)], 2.5),
            (0.5, 0.0, vec![point(0.0, 0.0), point(1.0, 0.0)], 2.0),
            (0.0, 0.0, vec![point(0.0, 0.0)], 1.0),
        ] {
            let actual = BilinearInterpolator::interpolate_with_extrapolation(
                x,
                y,
                points,
                ExtrapolationPolicy::Reject,
            )
            .ok_or("singleton axes")?;
            assert!((actual - expected).abs() < 1e-12);
        }
        let points = vec![point(0.0, 0.0), point(0.0, 1.0)];
        assert!(BilinearInterpolator::interpolate_with_extrapolation(
            5.0,
            0.5,
            points.clone(),
            ExtrapolationPolicy::Reject
        )
        .is_none());
        let actual = BilinearInterpolator::interpolate_with_extrapolation(
            5.0,
            0.5,
            points,
            ExtrapolationPolicy::Flat,
        )
        .ok_or("flat singleton axis")?;
        assert!((actual - 2.5).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn bilinear_interpolates_sparse_smiles_and_exact_nodes() -> crate::TestResult {
        let points = vec![
            point(0.0, 0.0),
            point(0.0, 2.0),
            point(1.0, 1.0),
            point(1.0, 3.0),
        ];
        let actual = BilinearInterpolator::interpolate_with_extrapolation(
            0.5,
            1.5,
            points.clone(),
            ExtrapolationPolicy::Reject,
        )
        .ok_or("overlapping sparse smiles")?;
        assert!((actual - point(0.5, 1.5).value).abs() < 1e-12);
        for node in &points {
            assert_eq!(
                BilinearInterpolator::interpolate_with_extrapolation(
                    node.x,
                    node.y,
                    points.clone(),
                    ExtrapolationPolicy::Reject
                ),
                Some(node.value)
            );
        }
        assert!(BilinearInterpolator::interpolate_with_extrapolation(
            0.5,
            0.0,
            points.clone(),
            ExtrapolationPolicy::Reject
        )
        .is_none());
        let actual = BilinearInterpolator::interpolate_with_extrapolation(
            0.5,
            4.0,
            points,
            ExtrapolationPolicy::Flat,
        )
        .ok_or("flat extrapolation within each smile")?;
        assert!((actual - 15.5).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn bilinear_rejects_invalid_grids_and_queries() {
        for policy in [ExtrapolationPolicy::Reject, ExtrapolationPolicy::Flat] {
            for query in [(f64::NAN, 0.0), (0.0, f64::INFINITY)] {
                assert!(BilinearInterpolator::interpolate_with_extrapolation(
                    query.0,
                    query.1,
                    vec![point(0.0, 0.0)],
                    policy
                )
                .is_none());
            }
            for points in [
                vec![],
                vec![point(0.0, 0.0), point(-0.0, 0.0)],
                vec![point(f64::NAN, 0.0)],
                vec![BilinearPoint {
                    x: 0.0,
                    y: 0.0,
                    value: f64::NAN,
                }],
            ] {
                assert!(BilinearInterpolator::interpolate_with_extrapolation(
                    0.0, 0.0, points, policy
                )
                .is_none());
            }
        }
    }

    #[test]
    fn bilinear_interpolates_center() -> crate::TestResult {
        let points = vec![
            BilinearPoint {
                x: 0.0,
                y: 0.0,
                value: Recorded::from(1.0),
            },
            BilinearPoint {
                x: 1.0,
                y: 0.0,
                value: Recorded::from(3.0),
            },
            BilinearPoint {
                x: 0.0,
                y: 1.0,
                value: Recorded::from(2.0),
            },
            BilinearPoint {
                x: 1.0,
                y: 1.0,
                value: Recorded::from(4.0),
            },
        ];
        let out = BilinearInterpolator::interpolate_with_extrapolation(
            0.5,
            0.5,
            points,
            ExtrapolationPolicy::Reject,
        )
        .ok_or("center interpolation")?;
        assert!((out.value() - 2.5).abs() < 1e-12);
        Ok(())
    }
}
