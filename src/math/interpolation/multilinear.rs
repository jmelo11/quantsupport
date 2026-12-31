//! Interpolates on sorted grids with independent coordinates on each slice.

use super::{bilinear::BilinearValue, extrapolation::ExtrapolationPolicy};

/// Sorted, validated coordinates with a caller-defined key at each node.
/// Volatility grids store market keys here, never a copy of an active AD value.
#[derive(Clone)]
pub(crate) struct PreparedGrid<Key, const N: usize> {
    nodes: Vec<([f64; N], Key)>,
}

impl<Key, const N: usize> PreparedGrid<Key, N> {
    /// Validates and sorts the grid once, retaining distinct inner axes per slice.
    pub fn new(mut nodes: Vec<([f64; N], Key)>) -> Option<Self> {
        if nodes.is_empty() {
            return None;
        }
        // Signed zero denotes the same interpolation coordinate.
        for (coordinates, _) in &mut nodes {
            for coordinate in coordinates {
                if !coordinate.is_finite() {
                    return None;
                }
                if *coordinate == 0.0 {
                    *coordinate = 0.0;
                }
            }
        }
        let compare = |left: &[f64; N], right: &[f64; N]| {
            left.iter()
                .zip(right)
                .map(|(left_axis, right_axis)| left_axis.total_cmp(right_axis))
                .find(|ordering| !ordering.is_eq())
                .unwrap_or(std::cmp::Ordering::Equal)
        };
        nodes.sort_by(|(left, _), (right, _)| compare(left, right));
        if nodes
            .windows(2)
            .any(|pair| compare(&pair[0].0, &pair[1].0).is_eq())
        {
            return None;
        }
        Some(Self { nodes })
    }

    /// Reads only the relevant corners from the current valuation's values.
    pub fn interpolate<T: BilinearValue>(
        &self,
        query: [f64; N],
        extrapolation: ExtrapolationPolicy,
        lookup: impl Fn(&Key) -> Option<T>,
    ) -> Option<T> {
        if query.iter().any(|coordinate| !coordinate.is_finite()) {
            return None;
        }
        interpolate_slice(&query, &self.nodes, 0, extrapolation, &lookup)
    }
}

impl<T: BilinearValue, const N: usize> PreparedGrid<T, N> {
    /// Interpolates a single query with values supplied alongside their coordinates.
    pub fn interpolate_points(
        query: [f64; N],
        points: Vec<([f64; N], T)>,
        extrapolation: ExtrapolationPolicy,
    ) -> Option<T> {
        if points.iter().any(|(_, value)| !value.value().is_finite()) {
            return None;
        }
        Self::new(points)?.interpolate(query, extrapolation, |&value| Some(value))
    }
}

/// Recursively interpolates one grid axis using the configured extrapolation policy.
fn interpolate_slice<T: BilinearValue, Key, const N: usize>(
    query: &[f64; N],
    points: &[([f64; N], Key)],
    axis: usize,
    extrapolation: ExtrapolationPolicy,
    lookup: &impl Fn(&Key) -> Option<T>,
) -> Option<T> {
    let (first_coordinates, first_key) = points.first()?;
    if axis == N {
        return lookup(first_key);
    }

    let coordinate = query[axis];
    let first = first_coordinates[axis];
    let last = points.last()?.0[axis];
    if coordinate < first || coordinate > last {
        if extrapolation == ExtrapolationPolicy::Reject {
            return None;
        }
        let boundary = if coordinate < first { first } else { last };
        let start = points.partition_point(|(coordinates, _)| coordinates[axis] < boundary);
        let end = points.partition_point(|(coordinates, _)| coordinates[axis] <= boundary);
        return interpolate_slice(query, &points[start..end], axis + 1, extrapolation, lookup);
    }

    let end = points.partition_point(|(coordinates, _)| coordinates[axis] <= coordinate);
    let lower = points.get(end.checked_sub(1)?)?.0[axis];
    let start = points.partition_point(|(coordinates, _)| coordinates[axis] < lower);
    let lower_value =
        interpolate_slice(query, &points[start..end], axis + 1, extrapolation, lookup)?;

    // Exact nodes and boundaries use only their own slice. Neighboring sparse
    // slices need not contain the queried inner coordinates.
    if coordinate
        .partial_cmp(&lower)
        .is_some_and(std::cmp::Ordering::is_eq)
    {
        return Some(lower_value);
    }

    let upper = points.get(end)?.0[axis];
    let upper_end = points.partition_point(|(coordinates, _)| coordinates[axis] <= upper);
    let upper_value = interpolate_slice(
        query,
        &points[end..upper_end],
        axis + 1,
        extrapolation,
        lookup,
    )?;
    Some(T::lerp(
        lower_value,
        upper_value,
        (coordinate - lower) / (upper - lower),
    ))
}
