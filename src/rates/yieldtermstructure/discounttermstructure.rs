use std::sync::Arc;

use crate::{
    ad::{scalar::Scalar, Recorded},
    core::{elements::curveelement::ADCurveElement, pillars::Pillars},
    math::interpolation::interpolator::{Interpolate, Interpolator},
    rates::{
        compounding::Compounding,
        interestrate::InterestRate,
        yieldtermstructure::interestratestermstructure::{
            numerical_local_forward, InterestRatesTermStructure,
        },
    },
    time::{date::Date, daycounter::DayCounter, enums::Frequency},
    utils::errors::{QSError, Result},
};

/// A discount factors term structure.
///
/// ## Example
/// ```rust
/// use quantsupport::prelude::*;
///
/// let dates = vec![
///     Date::new(2020, 1, 1),
///     Date::new(2020, 4, 1),
///     Date::new(2020, 7, 1),
///     Date::new(2020, 10, 1),
///     Date::new(2021, 1, 1),
/// ];
///
/// let discount_factors = vec![1.0, 0.99, 0.98, 0.97, 0.96];
/// let day_counter = DayCounter::Actual360;
///
/// let discount_term_structure = DiscountTermStructure::<f64>::new(
///    dates.clone(),
///    discount_factors.clone(),
///    day_counter,
///    Interpolator::Linear,
///    true).unwrap();
///
/// assert_eq!(
///     discount_term_structure.dates().clone(),
///     dates
/// );
/// assert_eq!(
///     discount_term_structure.discount_factors().clone(),
///     discount_factors
/// );
///  ```
#[derive(Clone)]
pub struct DiscountTermStructure<T>
where
    T: Scalar,
{
    reference_date: Date,
    dates: Vec<Date>,
    year_fractions: Vec<f64>,
    discount_factors: Vec<T>,
    interpolator: Interpolator,
    day_counter: DayCounter,
    enable_extrapolation: bool,
    pillar_labels: Option<Vec<String>>,
    pillar_values: Option<Vec<T>>,
    ift_sensitivities: Option<Arc<Vec<Vec<f64>>>>,
}

impl<T> DiscountTermStructure<T>
where
    T: Scalar,
{
    /// Returns a reference to the vector of dates.
    #[must_use]
    pub const fn dates(&self) -> &Vec<Date> {
        &self.dates
    }

    /// Returns a reference to the vector of discount factors.
    #[must_use]
    pub const fn discount_factors(&self) -> &Vec<T> {
        &self.discount_factors
    }

    /// Returns the day counter convention used.
    #[must_use]
    pub const fn day_counter(&self) -> DayCounter {
        self.day_counter
    }

    /// Returns whether extrapolation is enabled.
    #[must_use]
    pub const fn enable_extrapolation(&self) -> bool {
        self.enable_extrapolation
    }

    /// Returns the interpolator used.
    #[must_use]
    pub const fn interpolator(&self) -> Interpolator {
        self.interpolator
    }

    /// Labels each exposed pillar value, or each discount factor if no
    /// separate source-pillar values have been supplied.
    ///
    /// ## Errors
    /// Returns an error if the label count differs from the exposed value count.
    pub fn with_pillar_labels(mut self, pillar_labels: Vec<String>) -> Result<Self> {
        let expected_len = self
            .pillar_values
            .as_ref()
            .map_or(self.discount_factors.len(), Vec::len);
        if pillar_labels.len() != expected_len {
            return Err(QSError::InvalidValueErr(
                "Pillar labels need to have the same size as the exposed pillar values".into(),
            ));
        }
        self.pillar_labels = Some(pillar_labels);
        Ok(self)
    }

    /// Stores the IFT sensitivity matrix so that `register_pillars` can
    /// rebuild AD-connected discount factors.
    ///
    /// Rows correspond to discount-factor nodes excluding the reference node;
    /// columns correspond to exposed source pillars. The matrix may be
    /// rectangular. Install the input pillar values before the matrix.
    ///
    /// # Errors
    /// Rejects missing source pillars, nonfinite derivatives or misaligned coordinates.
    pub fn with_ift_sensitivities(mut self, sensitivities: Vec<Vec<f64>>) -> Result<Self> {
        let inputs = self.pillar_values.as_ref().ok_or_else(|| {
            QSError::InvalidValueErr(
                "Set source pillar values before the sensitivity matrix".into(),
            )
        })?;
        if sensitivities.len() != self.discount_factors.len() - 1
            || sensitivities
                .iter()
                .any(|row| row.len() != inputs.len() || row.iter().any(|value| !value.is_finite()))
        {
            return Err(QSError::InvalidValueErr(format!(
                "Expected {} rows of {} finite discount sensitivities",
                self.discount_factors.len() - 1,
                inputs.len()
            )));
        }
        self.ift_sensitivities = Some(Arc::new(sensitivities));
        Ok(self)
    }

    /// Overrides the values exposed through the [`Pillars`] interface.
    ///
    /// # Errors
    /// Returns an error for empty values or a mismatch with existing labels.
    /// Source-pillar count need not equal curve-node count.
    pub fn with_pillar_values(mut self, pillar_values: Vec<T>) -> Result<Self> {
        if let Some(pillar_labels) = &self.pillar_labels {
            if pillar_values.len() != pillar_labels.len() {
                return Err(QSError::InvalidValueErr(
                    "Pillar values need to have the same size as pillar labels".into(),
                ));
            }
        }
        if self
            .ift_sensitivities
            .as_ref()
            .is_some_and(|rows| rows.iter().any(|row| row.len() != pillar_values.len()))
        {
            return Err(QSError::InvalidValueErr(
                "Pillar count conflicts with sensitivity matrix".into(),
            ));
        }
        if pillar_values.is_empty() {
            return Err(QSError::InvalidValueErr(
                "Pillar values cannot be empty".into(),
            ));
        }
        self.pillar_values = Some(pillar_values);
        Ok(self)
    }
}

impl<T: Scalar> DiscountTermStructure<T> {
    /// Differentiate the active interpolation segment, selecting the right
    /// segment at interior knots and the final segment at the last knot.
    fn local_forward(&self, maturity: f64) -> Result<T>
    where
        Self: InterestRatesTermStructure<T>,
    {
        let times = &self.year_fractions;
        if !maturity.is_finite() || maturity < 0.0 || times.len() < 2 {
            return Err(QSError::InvalidValueErr(
                "Local forward requires a nonnegative finite maturity and two curve nodes".into(),
            ));
        }
        let last = times.len() - 1;
        if maturity > times[last] && !self.enable_extrapolation {
            return Err(QSError::InterpolationErr(
                "Forward maturity exceeds the curve".into(),
            ));
        }
        let right = times.partition_point(|&time| time <= maturity).min(last);
        let left = right - 1;
        let width = T::scalar(times[right] - times[left]);
        let start = self.discount_factors[left];
        let end = self.discount_factors[right];
        match self.interpolator {
            Interpolator::LogLinear => Ok(start.ln().sub_val(end.ln()).div_val(width)),
            Interpolator::Linear => {
                let negative_slope = start.sub_val(end).div_val(width);
                let discount =
                    start.sub_val(negative_slope.mul_val(T::scalar(maturity - times[left])));
                if discount <= 0.0 {
                    return Err(QSError::InvalidValueErr(
                        "Nonpositive interpolated discount".into(),
                    ));
                }
                Ok(negative_slope.div_val(discount))
            }
            Interpolator::CubicSpline => numerical_local_forward(self, maturity),
        }
    }

    /// Creates a new `DiscountTermStructure` with the given dates, discount factors, day counter, interpolator, and extrapolation setting.
    ///
    /// ## Arguments
    ///
    /// * `dates` - Vector of dates for the discount factors
    /// * `discount_factors` - Vector of discount factors corresponding to the dates
    /// * `day_counter` - Day counter convention to use for year fraction calculations
    /// * `interpolator` - Interpolation method to use
    /// * `enable_extrapolation` - Whether to allow extrapolation beyond the given dates
    ///
    /// ## Errors
    ///
    /// Dates and factors are sorted together. Rejects empty or misaligned
    /// inputs, invalid factors, repeated times and a non-unit initial discount.
    pub fn new(
        dates: Vec<Date>,
        discount_factors: Vec<T>,
        day_counter: DayCounter,
        interpolator: Interpolator,
        enable_extrapolation: bool,
    ) -> Result<Self> {
        if dates.is_empty() || dates.len() != discount_factors.len() {
            return Err(QSError::InvalidValueErr(
                "Discount dates and factors must be nonempty and aligned".into(),
            ));
        }
        let mut nodes: Vec<_> = dates.into_iter().zip(discount_factors).collect();
        nodes.sort_by_key(|node| node.0);
        let (dates, discount_factors): (Vec<_>, Vec<_>) = nodes.into_iter().unzip();
        if discount_factors
            .iter()
            .any(|factor| !factor.value().is_finite() || factor.value() <= 0.0)
        {
            return Err(QSError::InvalidValueErr(
                "Discount factors must be positive and finite".into(),
            ));
        }
        if (discount_factors[0].value() - 1.0).abs() > 1e-12 {
            return Err(QSError::InvalidValueErr(
                "First discount factor needs to be 1.0".into(),
            ));
        }
        let reference_date = dates[0];
        let year_fractions: Vec<f64> = dates
            .iter()
            .map(|date| day_counter.year_fraction(reference_date, *date))
            .collect();
        if year_fractions.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(QSError::InvalidValueErr(
                "Discount curve times must be strictly increasing".into(),
            ));
        }

        Ok(Self {
            reference_date,
            dates,
            year_fractions,
            discount_factors,
            interpolator,
            day_counter,
            enable_extrapolation,
            pillar_labels: None,
            pillar_values: None,
            ift_sensitivities: None,
        })
    }
}

impl Pillars<Recorded> for DiscountTermStructure<Recorded> {
    /// Returns the labelled inputs used to report market sensitivities.
    fn pillars(&self) -> Option<Vec<(String, &Recorded)>> {
        self.pillar_labels.as_ref().map(|labels| {
            let values = self
                .pillar_values
                .as_ref()
                .unwrap_or(&self.discount_factors);
            labels.iter().cloned().zip(values.iter()).collect()
        })
    }

    fn pillar_labels(&self) -> Option<Vec<String>> {
        self.pillar_labels.clone()
    }

    /// Registers current labelled market pillars as independent compiler inputs.
    fn register_pillars(&mut self) {
        if let Some(pillar_values) = self.pillar_values.as_mut() {
            pillar_values.iter_mut().for_each(Recorded::register_input);

            // When IFT sensitivities are stored, rebuild discount_factors as
            // capture-connected expressions:
            //   DF(i+1) = df_val + Σ_j S[i][j] * (q_j - q_j_val)
            // The numeric result is exact (delta evaluates to 0) but the AD
            // graph now connects discount_factors → pillar_values.
            // The matrix may be non-square when cross-curve dependencies
            // have been pre-composed at bootstrap time (n_pillars > n_dfs).
            if let Some(ref sens) = self.ift_sensitivities {
                let n_pillars = pillar_values.len();
                let mut new_dfs = Vec::with_capacity(sens.len() + 1);
                new_dfs.push(Recorded::new(1.0)); // DF(0) = 1
                for (i, sens_row) in sens.iter().enumerate() {
                    let mut df_ad = Recorded::new(self.discount_factors[i + 1].value());
                    for j in 0..n_pillars {
                        let s = sens_row[j];
                        if s.abs() > 1e-16 {
                            let delta: Recorded =
                                pillar_values[j] - Recorded::new(pillar_values[j].value());
                            df_ad += Recorded::new(s) * delta;
                        }
                    }
                    new_dfs.push(df_ad);
                }
                self.discount_factors = new_dfs;
            }
        } else {
            self.discount_factors
                .iter_mut()
                .for_each(Recorded::register_input);
        }
    }
}

impl InterestRatesTermStructure<f64> for DiscountTermStructure<f64> {
    fn reference_date(&self) -> Date {
        self.reference_date
    }

    /// Returns the discount factor at a date under the curve conventions.
    fn discount_factor(&self, date: Date) -> Result<f64> {
        if date < self.reference_date() {
            return Err(QSError::InvalidValueErr(
                "Date needs to be greater than reference date".to_string(),
            ));
        }
        if date == self.reference_date() {
            return Ok(1.0);
        }

        let year_fraction = self
            .day_counter()
            .year_fraction(self.reference_date(), date);

        let discount_factor = self.interpolator.interpolate(
            year_fraction,
            &self.year_fractions,
            &self.discount_factors,
            self.enable_extrapolation,
        )?;
        Ok(discount_factor)
    }

    fn forward_rate(
        &self,
        start_date: Date,
        end_date: Date,
        comp: Compounding,
        freq: Frequency,
    ) -> Result<f64> {
        let discount_factor_to_star = self.discount_factor(start_date)?;
        let discount_factor_to_end = self.discount_factor(end_date)?;

        let comp_factor = discount_factor_to_star / discount_factor_to_end;
        let t = self.day_counter().year_fraction(start_date, end_date);

        Ok(
            InterestRate::<f64>::implied_rate(comp_factor, self.day_counter(), comp, freq, t)?
                .rate(),
        )
    }

    /// Returns the curve nodes in their interpolation order.
    fn nodes(&self) -> Option<Vec<(Date, f64)>> {
        Some(
            self.dates
                .iter()
                .copied()
                .zip(self.discount_factors.iter().copied())
                .collect(),
        )
    }

    fn day_counter(&self) -> Option<DayCounter> {
        Some(self.day_counter)
    }

    /// Returns the discount factor for a day-count year fraction.
    fn discount_factor_from_time(&self, t: f64) -> Result<f64> {
        if t < 0.0 {
            return Err(QSError::InvalidValueErr(
                "Time must be non-negative".to_string(),
            ));
        }
        if t == 0.0 {
            return Ok(1.0);
        }
        self.interpolator.interpolate(
            t,
            &self.year_fractions,
            &self.discount_factors,
            self.enable_extrapolation,
        )
    }

    fn instantaneous_forward_from_time(&self, maturity: f64) -> Result<f64> {
        self.local_forward(maturity)
    }

    /// Returns the forward rate between two day-count year fractions.
    fn forward_rate_from_time(&self, start: f64, end: f64) -> Result<f64> {
        let dt = end - start;
        let (s, e, dt) = if dt.abs() < 1e-10 {
            let eps = 1e-6;
            (start, start + eps, eps)
        } else {
            (start, end, dt)
        };
        let df_start = self.discount_factor_from_time(s)?;
        let df_end = self.discount_factor_from_time(e)?;
        let fwd = (df_start / df_end - 1.0) / dt;
        Ok(fwd)
    }
}

impl InterestRatesTermStructure<Recorded> for DiscountTermStructure<Recorded> {
    fn reference_date(&self) -> Date {
        self.reference_date
    }
    /// Returns the discount factor at a date under the curve conventions.
    fn discount_factor(&self, date: Date) -> Result<Recorded> {
        if date < self.reference_date() {
            return Err(QSError::InvalidValueErr(
                "Date needs to be greater than reference date".to_string(),
            ));
        }
        if date == self.reference_date() {
            return Ok(Recorded::one());
        }

        let year_fraction = Recorded::new(
            self.day_counter()
                .year_fraction(self.reference_date(), date),
        );

        let tmp_yfs = self
            .year_fractions
            .iter()
            .copied()
            .map(Recorded::new)
            .collect::<Vec<Recorded>>();

        let discount_factor = self.interpolator.interpolate(
            year_fraction,
            &tmp_yfs,
            &self.discount_factors,
            self.enable_extrapolation,
        )?;
        Ok(discount_factor)
    }

    fn forward_rate(
        &self,
        start_date: Date,
        end_date: Date,
        comp: Compounding,
        freq: Frequency,
    ) -> Result<Recorded> {
        let discount_factor_to_star = self.discount_factor(start_date)?;
        let discount_factor_to_end = self.discount_factor(end_date)?;

        let comp_factor = discount_factor_to_star / discount_factor_to_end;
        let t = self.day_counter().year_fraction(start_date, end_date);

        Ok(
            InterestRate::<Recorded>::implied_rate(comp_factor, self.day_counter(), comp, freq, t)?
                .rate(),
        )
    }

    /// Returns the curve nodes in their interpolation order.
    fn nodes(&self) -> Option<Vec<(Date, Recorded)>> {
        Some(
            self.dates
                .iter()
                .copied()
                .zip(self.discount_factors.iter().copied())
                .collect(),
        )
    }

    fn day_counter(&self) -> Option<DayCounter> {
        Some(self.day_counter)
    }

    /// Returns the discount factor for a day-count year fraction.
    fn discount_factor_from_time(&self, t: f64) -> Result<Recorded> {
        if t < 0.0 {
            return Err(QSError::InvalidValueErr(
                "Time must be non-negative".to_string(),
            ));
        }
        if t == 0.0 {
            return Ok(Recorded::one());
        }
        let yf = Recorded::new(t);
        let tmp_yfs: Vec<Recorded> = self
            .year_fractions
            .iter()
            .copied()
            .map(Recorded::new)
            .collect();
        self.interpolator.interpolate(
            yf,
            &tmp_yfs,
            &self.discount_factors,
            self.enable_extrapolation,
        )
    }

    fn instantaneous_forward_from_time(&self, maturity: f64) -> Result<Recorded> {
        self.local_forward(maturity)
    }

    /// Returns the forward rate between two day-count year fractions.
    fn forward_rate_from_time(&self, start: f64, end: f64) -> Result<Recorded> {
        let dt = end - start;
        let (s, e, dt) = if dt.abs() < 1e-10 {
            let eps = 1e-6;
            (start, start + eps, eps)
        } else {
            (start, end, dt)
        };
        let df_start = self.discount_factor_from_time(s)?;
        let df_end = self.discount_factor_from_time(e)?;
        let fwd = (df_start / df_end - 1.0) / dt;
        Ok(fwd)
    }
}

impl ADCurveElement for DiscountTermStructure<Recorded> {
    fn clone_curve(&self) -> Result<Box<dyn ADCurveElement>> {
        let mut curve = self.clone();
        for value in &mut curve.discount_factors {
            *value = Recorded::constant(value.value());
        }
        if let Some(values) = &mut curve.pillar_values {
            for value in values {
                *value = Recorded::constant(value.value());
            }
        }
        Ok(Box::new(curve))
    }

    fn ift_sensitivities(&self) -> Option<&[Vec<f64>]> {
        self.ift_sensitivities.as_deref().map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangular_discount_map_checks_both_axes() -> Result<()> {
        let date = Date::new(2026, 1, 15);
        let curve = || {
            DiscountTermStructure::<f64>::new(
                vec![date, date + 1],
                vec![1.0, 0.99],
                DayCounter::Actual365,
                Interpolator::LogLinear,
                false,
            )?
            .with_pillar_values(vec![0.03, 0.01])
        };
        for invalid in [
            vec![],
            vec![vec![1.0]],
            vec![vec![1.0, 2.0, 3.0]],
            vec![vec![1.0, f64::NAN]],
        ] {
            assert!(curve()?.with_ift_sensitivities(invalid).is_err());
        }
        let mapped = curve()?.with_ift_sensitivities(vec![vec![1.0, 2.0]])?;
        assert!(mapped.with_pillar_values(vec![0.01]).is_err());
        Ok(())
    }

    #[test]
    fn invalid_discount_grids_return_errors() {
        let date = Date::new(2026, 1, 15);
        for (dates, discounts) in [
            (vec![], vec![]),
            (vec![date, date], vec![1.0, 0.99]),
            (vec![date, date + 1], vec![1.0, f64::NAN]),
            (vec![date, date + 1], vec![1.0, 0.0]),
        ] {
            assert!(DiscountTermStructure::<f64>::new(
                dates.clone(),
                discounts.clone(),
                DayCounter::Actual365,
                Interpolator::LogLinear,
                false
            )
            .is_err());
            assert!(DiscountTermStructure::<Recorded>::new(
                dates,
                discounts.into_iter().map(Recorded::new).collect(),
                DayCounter::Actual365,
                Interpolator::LogLinear,
                false
            )
            .is_err());
        }
    }

    #[test]
    fn test_year_fractions() {
        let dates = vec![
            Date::new(2020, 1, 1),
            Date::new(2020, 4, 1),
            Date::new(2020, 7, 1),
            Date::new(2020, 10, 1),
            Date::new(2021, 1, 1),
        ];
        let discount_factors = vec![1.0, 0.99, 0.98, 0.97, 0.96];
        let day_counter = DayCounter::Actual360;

        let discount_term_structure = DiscountTermStructure::<f64>::new(
            dates,
            discount_factors,
            day_counter,
            Interpolator::Linear,
            true,
        )
        .unwrap_or_else(|e| {
            panic!("DiscountTermStructure::new should succeed in test_year_fractions: {e}")
        });

        assert_eq!(
            discount_term_structure.dates(),
            &vec![
                Date::new(2020, 1, 1),
                Date::new(2020, 4, 1),
                Date::new(2020, 7, 1),
                Date::new(2020, 10, 1),
                Date::new(2021, 1, 1)
            ]
        );
    }

    #[test]
    fn test_discount_dactors() {
        let dates = vec![
            Date::new(2020, 1, 1),
            Date::new(2020, 4, 1),
            Date::new(2020, 7, 1),
            Date::new(2020, 10, 1),
            Date::new(2021, 1, 1),
        ];
        let discount_factors = vec![1.0, 0.99, 0.98, 0.97, 0.96];
        let day_counter = DayCounter::Actual360;

        let discount_term_structure = DiscountTermStructure::<f64>::new(
            dates,
            discount_factors,
            day_counter,
            Interpolator::Linear,
            true,
        )
        .unwrap_or_else(|e| {
            panic!("DiscountTermStructure::new should succeed in test_discount_dactors: {e}")
        });

        assert_eq!(
            discount_term_structure.discount_factors(),
            &vec![1.0, 0.99, 0.98, 0.97, 0.96]
        );
    }

    #[test]
    fn test_reference_date() {
        let dates = vec![
            Date::new(2020, 1, 1),
            Date::new(2020, 4, 1),
            Date::new(2020, 7, 1),
            Date::new(2020, 10, 1),
            Date::new(2021, 1, 1),
        ];
        let discount_factors = vec![1.0, 0.99, 0.98, 0.97, 0.96];
        let day_counter = DayCounter::Actual360;

        let discount_term_structure = DiscountTermStructure::<f64>::new(
            dates,
            discount_factors,
            day_counter,
            Interpolator::Linear,
            true,
        )
        .unwrap_or_else(|e| {
            panic!("DiscountTermStructure::new should succeed in test_reference_date: {e}")
        });

        assert_eq!(
            discount_term_structure.reference_date(),
            Date::new(2020, 1, 1)
        );
    }

    #[test]
    fn test_interpolation() {
        let dates = vec![
            Date::new(2020, 1, 1),
            Date::new(2020, 4, 1),
            Date::new(2020, 7, 1),
            Date::new(2020, 10, 1),
            Date::new(2021, 1, 1),
        ];
        let discount_factors = vec![1.0, 0.99, 0.98, 0.97, 0.96];
        let day_counter = DayCounter::Actual360;

        let discount_term_structure = DiscountTermStructure::<f64>::new(
            dates,
            discount_factors,
            day_counter,
            Interpolator::Linear,
            true,
        )
        .unwrap_or_else(|e| {
            panic!("DiscountTermStructure::new should succeed in test_interpolation: {e}")
        });

        let df = discount_term_structure
            .discount_factor(Date::new(2020, 6, 1))
            .unwrap_or_else(|e| panic!("discount_factor failed in test_interpolation: {e}"));
        assert!((df - 0.9832967032967033).abs() < 1e-8);
    }

    #[test]

    fn test_forward_rate() {
        let dates = vec![
            Date::new(2020, 1, 1),
            Date::new(2020, 4, 1),
            Date::new(2020, 7, 1),
            Date::new(2020, 10, 1),
            Date::new(2021, 1, 1),
        ];
        let discount_factors = vec![1.0, 0.99, 0.98, 0.97, 0.96];
        let day_counter = DayCounter::Actual360;

        let discount_term_structure = DiscountTermStructure::<f64>::new(
            dates,
            discount_factors,
            day_counter,
            Interpolator::Linear,
            true,
        )
        .unwrap_or_else(|e| {
            panic!("DiscountTermStructure::new should succeed in test_forward_rate: {e}")
        });

        let comp = Compounding::Simple;
        let freq = Frequency::Annual;

        let fwd = discount_term_structure
            .forward_rate(Date::new(2020, 1, 1), Date::new(2020, 12, 31), comp, freq)
            .unwrap_or_else(|e| panic!("forward_rate failed in test_forward_rate: {e}"));
        assert!((fwd - 0.04097957689796514).abs() < 1e-8);
        println!("forward_rate: {fwd}");
    }

    #[test]
    fn order_dates() {
        let dates = vec![
            Date::new(2020, 1, 1),
            Date::new(2020, 4, 1),
            Date::new(2020, 7, 1),
            Date::new(2020, 10, 1),
            Date::new(2021, 1, 1),
        ];
        let discount_factors = vec![0.99, 0.98, 0.97, 0.96, 1.0];
        let day_counter = DayCounter::Actual360;

        let discount_term_structure = DiscountTermStructure::<f64>::new(
            dates,
            discount_factors,
            day_counter,
            Interpolator::Linear,
            true,
        );

        assert!(discount_term_structure.is_err());
    }
}
