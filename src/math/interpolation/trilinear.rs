use super::{
    bilinear::BilinearValue, extrapolation::ExtrapolationPolicy, multilinear::PreparedGrid,
};
use crate::ad::scalar::Scalar;

/// Input point for trilinear interpolation.
#[derive(Clone)]
pub struct TrilinearPoint<T: Scalar> {
    x: f64,
    y: f64,
    z: f64,
    value: T,
}

impl<T: Scalar> TrilinearPoint<T> {
    /// Associates an observed value with its interpolation coordinates.
    #[must_use]
    pub const fn new(x: f64, y: f64, z: f64, value: T) -> Self {
        Self { x, y, z, value }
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

    /// Z coordinate.
    #[must_use]
    pub const fn z(&self) -> f64 {
        self.z
    }

    /// Point value.
    #[must_use]
    pub const fn value(&self) -> T {
        self.value
    }
}

/// Trilinear interpolation over rectangular or sparse x/y/z slices.
pub struct TrilinearInterpolator;

impl TrilinearInterpolator {
    /// Interpolates with an explicit policy for queries outside each slice.
    ///
    /// `Flat` clamps each axis to its nearest available boundary, treating a
    /// singleton axis as constant. Invalid grids and non-finite queries
    /// return `None` under either policy.
    #[must_use]
    pub fn interpolate_with_extrapolation<T: BilinearValue>(
        x: f64,
        y: f64,
        z: f64,
        points: Vec<TrilinearPoint<T>>,
        extrapolation: ExtrapolationPolicy,
    ) -> Option<T> {
        PreparedGrid::interpolate_points(
            [x, y, z],
            points
                .into_iter()
                .map(|point| ([point.x, point.y, point.z], point.value))
                .collect(),
            extrapolation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{TrilinearInterpolator, TrilinearPoint};
    use crate::{
        ad::{recorded::Recorded, recording::Recording},
        math::interpolation::extrapolation::ExtrapolationPolicy,
    };

    fn linear_value(x: f64, y: f64, z: f64) -> f64 {
        [1.0, 2.0 * x, 3.0 * y, 4.0 * z].into_iter().sum()
    }

    fn cube_points_f64() -> Vec<TrilinearPoint<f64>> {
        let mut points = Vec::with_capacity(8);
        for z in [0.0, 1.0] {
            for y in [0.0, 1.0] {
                for x in [0.0, 1.0] {
                    points.push(TrilinearPoint {
                        x,
                        y,
                        z,
                        value: linear_value(x, y, z),
                    });
                }
            }
        }
        points
    }

    #[test]
    fn trilinear_center_matches_for_plain_and_recorded_values() -> crate::TestResult {
        let points = cube_points_f64();
        let recorded = points
            .iter()
            .map(|point| TrilinearPoint {
                x: point.x,
                y: point.y,
                z: point.z,
                value: Recorded::from(point.value),
            })
            .collect();
        let plain = TrilinearInterpolator::interpolate_with_extrapolation(
            0.5,
            0.5,
            0.5,
            points,
            ExtrapolationPolicy::Reject,
        )
        .ok_or("cube center")?;
        let active = TrilinearInterpolator::interpolate_with_extrapolation(
            0.5,
            0.5,
            0.5,
            recorded,
            ExtrapolationPolicy::Reject,
        )
        .ok_or("recorded cube center")?;
        assert!((plain - 5.5).abs() < 1e-12);
        assert!((active.value() - plain).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn trilinear_out_of_grid_returns_none() {
        assert!(TrilinearInterpolator::interpolate_with_extrapolation(
            -0.1,
            0.5,
            0.5,
            cube_points_f64(),
            ExtrapolationPolicy::Reject
        )
        .is_none());
        assert!(TrilinearInterpolator::interpolate_with_extrapolation(
            0.5,
            0.5,
            1.5,
            cube_points_f64(),
            ExtrapolationPolicy::Reject
        )
        .is_none());
    }

    #[test]
    fn trilinear_reproduces_all_nodes_faces_and_cross_terms() -> crate::TestResult {
        let value = |x: f64, y: f64, z: f64| {
            let terms = [
                linear_value(x, y, z),
                5.0 * x * y,
                6.0 * x * z,
                7.0 * y * z,
                8.0 * x * y * z,
            ];
            terms.into_iter().sum::<f64>()
        };
        let mut points = cube_points_f64();
        for point in &mut points {
            point.value = value(point.x, point.y, point.z);
        }
        for x in [0.0, 0.25, 1.0] {
            for y in [0.0, 0.5, 1.0] {
                for z in [0.0, 0.75, 1.0] {
                    let actual = TrilinearInterpolator::interpolate_with_extrapolation(
                        x,
                        y,
                        z,
                        points.clone(),
                        ExtrapolationPolicy::Reject,
                    )
                    .ok_or("closed cube bounds")?;
                    assert!((actual - value(x, y, z)).abs() < 1e-12);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn trilinear_supports_every_combination_of_singleton_axes() -> crate::TestResult {
        for singleton_axes in 0..8 {
            let points: Vec<_> = cube_points_f64()
                .into_iter()
                .filter(|point| {
                    (singleton_axes & 1 == 0 || point.x == 0.0)
                        && (singleton_axes & 2 == 0 || point.y == 0.0)
                        && (singleton_axes & 4 == 0 || point.z == 0.0)
                })
                .collect();
            let x = if singleton_axes & 1 == 0 { 0.5 } else { 0.0 };
            let y = if singleton_axes & 2 == 0 { 0.5 } else { 0.0 };
            let z = if singleton_axes & 4 == 0 { 0.5 } else { 0.0 };
            let actual = TrilinearInterpolator::interpolate_with_extrapolation(
                x,
                y,
                z,
                points,
                ExtrapolationPolicy::Reject,
            )
            .ok_or("degenerate cube")?;
            assert!((actual - linear_value(x, y, z)).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn trilinear_supports_sparse_tenors_and_smiles() -> crate::TestResult {
        let points = vec![
            TrilinearPoint {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                value: 1.0,
            },
            TrilinearPoint {
                x: 0.0,
                y: 0.0,
                z: 2.0,
                value: 9.0,
            },
            TrilinearPoint {
                x: 0.0,
                y: 2.0,
                z: 1.0,
                value: 11.0,
            },
            TrilinearPoint {
                x: 0.0,
                y: 2.0,
                z: 3.0,
                value: 19.0,
            },
            TrilinearPoint {
                x: 1.0,
                y: 1.0,
                z: 0.0,
                value: 6.0,
            },
            TrilinearPoint {
                x: 1.0,
                y: 1.0,
                z: 2.0,
                value: 14.0,
            },
            TrilinearPoint {
                x: 1.0,
                y: 3.0,
                z: 1.0,
                value: 16.0,
            },
            TrilinearPoint {
                x: 1.0,
                y: 3.0,
                z: 3.0,
                value: 24.0,
            },
        ];
        let actual = TrilinearInterpolator::interpolate_with_extrapolation(
            0.5,
            1.5,
            1.5,
            points.clone(),
            ExtrapolationPolicy::Reject,
        )
        .ok_or("ragged cube")?;
        assert!((actual - 12.5).abs() < 1e-12);
        for point in &points {
            assert_eq!(
                TrilinearInterpolator::interpolate_with_extrapolation(
                    point.x,
                    point.y,
                    point.z,
                    points.clone(),
                    ExtrapolationPolicy::Reject
                ),
                Some(point.value)
            );
        }
        Ok(())
    }

    #[test]
    fn trilinear_flat_extrapolation_preserves_boundary_sensitivities() -> crate::TestResult {
        Recording::start();
        let points: Vec<_> = cube_points_f64()
            .into_iter()
            .map(|point| TrilinearPoint {
                x: point.x,
                y: point.y,
                z: point.z,
                value: Recorded::new(point.value),
            })
            .collect();
        let value = TrilinearInterpolator::interpolate_with_extrapolation(
            2.0,
            0.5,
            -1.0,
            points.clone(),
            ExtrapolationPolicy::Flat,
        )
        .ok_or("flat boundary interpolation")?;
        assert!((value.value() - 4.5).abs() < 1e-12);
        value.differentiate()?;
        for point in points {
            let expected = if (point.x - 1.0).abs() < f64::EPSILON && point.z == 0.0 {
                0.5
            } else {
                0.0
            };
            assert!((point.value.derivative()?.value() - expected).abs() < 1e-12);
        }
        Recording::stop();
        Ok(())
    }

    #[test]
    fn trilinear_rejects_invalid_grids_and_queries() {
        for policy in [ExtrapolationPolicy::Reject, ExtrapolationPolicy::Flat] {
            assert!(TrilinearInterpolator::interpolate_with_extrapolation(
                0.5,
                0.5,
                f64::NAN,
                cube_points_f64(),
                policy
            )
            .is_none());
            for points in [
                vec![],
                vec![
                    TrilinearPoint {
                        x: 0.0,
                        y: 0.0,
                        z: 0.0,
                        value: 1.0
                    };
                    2
                ],
                vec![TrilinearPoint {
                    x: 0.0,
                    y: f64::INFINITY,
                    z: 0.0,
                    value: 1.0,
                }],
                vec![TrilinearPoint {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    value: f64::INFINITY,
                }],
            ] {
                assert!(TrilinearInterpolator::interpolate_with_extrapolation(
                    0.0, 0.0, 0.0, points, policy
                )
                .is_none());
            }
        }
    }
}
