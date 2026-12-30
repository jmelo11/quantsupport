//! Conditional loan prepayment rates shared by pricing, portfolio runoff and funding.

use serde::{Deserialize, Serialize};

use crate::{
    ad::scalar::Scalar,
    time::date::Date,
    utils::errors::{QSError, Result},
};

use super::{prepaymentmodel::PrepaymentModel, prepaymentmodelstate::PrepaymentModelState};

/// Borrower prepayment assumptions shared by loan valuation and balance sheet projection.
///
/// A conditional prepayment rate (CPR) is the annual fraction of principal
/// expected to repay early, conditional on the loan remaining outstanding.
/// For an exposure of `t` years the unscheduled share is `1 − (1 − CPR)^t`
/// on principal remaining after contractual amortization. A dated rate
/// applies from its effective date to intervals beginning before the next
/// change. A refinancing rule can raise CPR when a new loan is cheaper.
///
/// Use [`Self::constant_cpr`], [`Self::dated_cpr`] or [`Self::refinancing_incentive`]
/// for immediate input errors. These return the model itself, which can be
/// passed to a loan or a portfolio. For example, with 100,000 outstanding,
/// 20,000 due and 19% annual CPR over half a year, the borrower prepays
/// `(100,000 − 20,000) × (1 − √0.81) = 8,000` and 72,000 remains.
///
/// ```
/// use quantsupport::prelude::*;
/// let model = PrepaymentModelConfiguration::constant_cpr(0.19)?;
/// let exposure = PrepaymentModelState::new(
///     Date::new(2026, 1, 1), Date::new(2026, 7, 1), 0.5, 80_000.0, 0.05, 0.0,
/// );
/// let fraction = exposure.prepayment_probability(&model)?;
/// assert!((fraction * exposure.outstanding_principal() - 8_000.0).abs() < 1e-10);
/// # Ok::<(), QSError>(())
/// ```
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub enum PrepaymentModelConfiguration<T = f64> {
    /// No unscheduled principal payments.
    #[default]
    None,
    /// Constant annual conditional prepayment rate.
    #[serde(rename = "Cpr", alias = "CPR")]
    CPR(T),
    /// Annual CPR by effective date. Zero before the first date, flat afterwards.
    #[serde(rename = "CprCurve", alias = "CPRCurve")]
    CPRCurve(Vec<(Date, T)>),
    /// Capped response to the incentive to refinance.
    ///
    /// Use `min(maximum_cpr, base_cpr + multiplier × max(coupon − benchmark, 0))`.
    /// For a 5% coupon, 3% market rate, multiplier of two and 4% base CPR,
    /// annual CPR rises to 8% if the cap permits it.
    Refinancing {
        /// Annual CPR absent a positive refinancing incentive.
        base_cpr: T,
        /// CPR increase per unit of positive rate incentive.
        incentive_multiplier: T,
        /// Maximum annual CPR.
        maximum_cpr: T,
    },
}

impl PrepaymentModelConfiguration {
    /// Assigns risk inputs to every continuous prepayment assumption.
    /// The callback receives `cpr`, `cpr[YYYY-MM-DD]`, or each named
    /// refinancing parameter. Effective dates remain contractual constants.
    ///
    /// # Errors
    /// Rejects invalid transformed rates, incentive parameters or curve dates.
    pub fn map_parameters<T: Scalar>(
        &self,
        mut map_parameter: impl FnMut(&str, f64) -> T,
    ) -> Result<PrepaymentModelConfiguration<T>> {
        let rates = match self {
            Self::None => PrepaymentModelConfiguration::None,
            Self::CPR(rate) => PrepaymentModelConfiguration::CPR(map_parameter("cpr", *rate)),
            Self::CPRCurve(points) => {
                let mut curve = Vec::with_capacity(points.len());
                for &(date, rate) in points {
                    curve.push((date, map_parameter(&format!("cpr[{date}]"), rate)));
                }
                PrepaymentModelConfiguration::CPRCurve(curve)
            }
            Self::Refinancing {
                base_cpr,
                incentive_multiplier,
                maximum_cpr,
            } => PrepaymentModelConfiguration::Refinancing {
                base_cpr: map_parameter("base_cpr", *base_cpr),
                incentive_multiplier: map_parameter("incentive_multiplier", *incentive_multiplier),
                maximum_cpr: map_parameter("maximum_cpr", *maximum_cpr),
            },
        };
        rates.validate_parameters()?;
        Ok(rates)
    }
}

impl<P: Scalar> PrepaymentModelConfiguration<P> {
    /// Set a constant annual conditional prepayment rate in decimal units.
    ///
    /// For example, `0.19` prepays 10% of surviving principal in six months.
    /// A recorded rate keeps its sensitivity to the annual assumption.
    ///
    /// # Errors
    /// Rejects a nonfinite rate or a rate outside `[0, 1]`.
    pub fn constant_cpr(annual_cpr: P) -> Result<Self> {
        let assumption = Self::CPR(annual_cpr);
        assumption.validate_parameters()?;
        Ok(assumption)
    }

    /// Set a step curve of annual CPRs, effective at the start of each interval.
    ///
    /// A change during an interval first affects the next interval. Prepayments
    /// start at zero before the first date and use the final rate thereafter.
    ///
    /// # Errors
    /// Rejects an empty curve, invalid or unordered dates and invalid annual rates.
    pub fn dated_cpr(effective_rates: Vec<(Date, P)>) -> Result<Self> {
        let assumption = Self::CPRCurve(effective_rates);
        assumption.validate_parameters()?;
        Ok(assumption)
    }

    /// Increase annual CPR when the borrower can refinance at a lower rate.
    ///
    /// Each percentage point by which the coupon exceeds the benchmark adds
    /// `incentive_multiplier` percentage points to the base CPR, up to the cap.
    ///
    /// # Errors
    /// Requires finite parameters, `0 ≤ base_cpr ≤ maximum_cpr ≤ 1` and
    /// a nonnegative multiplier.
    pub fn refinancing_incentive(
        base_cpr: P,
        incentive_multiplier: P,
        maximum_cpr: P,
    ) -> Result<Self> {
        let assumption = Self::Refinancing {
            base_cpr,
            incentive_multiplier,
            maximum_cpr,
        };
        assumption.validate_parameters()?;
        Ok(assumption)
    }

    /// Compute the conditional fraction with market observations in a different scalar.
    ///
    /// A signed loan can keep its `f64` terms while its cashflows use
    /// recorded coupon and benchmark rates. The conversion retains the risk
    /// of these observations without copying the entire CPR curve on each date.
    ///
    /// # Errors
    /// Rejects invalid assumptions, intervals and missing refinancing observations.
    pub fn prepayment_probability_for<T: Scalar + From<P>>(
        &self,
        state: &PrepaymentModelState<T>,
    ) -> Result<T> {
        self.validate_parameters()?;
        let exposure_years = state.interval_year_fraction();
        let interval_start = state.interval_start_date();
        if !exposure_years.is_finite()
            || exposure_years < 0.0
            || interval_start == Date::empty()
            || state.interval_end_date() <= interval_start
        {
            return Err(QSError::InvalidValueErr(
                "Invalid prepayment interval".into(),
            ));
        }
        let annual_cpr = match self {
            Self::None => T::zero(),
            Self::CPR(rate) => T::from(*rate),
            Self::CPRCurve(points) => {
                let effective_count = points.partition_point(|(date, _)| *date <= interval_start);
                match effective_count {
                    0 => T::zero(),
                    count => T::from(points[count - 1].1),
                }
            }
            Self::Refinancing {
                base_cpr,
                incentive_multiplier,
                maximum_cpr,
            } => {
                let rate_saving = state
                    .contractual_coupon_rate()
                    .sub_val(state.refinancing_benchmark_rate());
                if !rate_saving.value().is_finite() {
                    return Err(QSError::InvalidValueErr(format!(
                        "Nonfinite refinancing incentive over the interval starting {interval_start}"
                    )));
                }
                let incremental_cpr = rate_saving
                    .max_val(T::zero())
                    .mul_val(T::from(*incentive_multiplier));
                T::from(*base_cpr)
                    .add_val(incremental_cpr)
                    .min_val(T::from(*maximum_cpr))
            }
        };
        // Full prepayment saturates the probability at one for a positive term.
        let interval_probability = if exposure_years == 0.0 {
            T::zero()
        } else if annual_cpr >= 1.0 {
            T::one()
        } else {
            T::one().sub_val(T::one().sub_val(annual_cpr).powf(exposure_years))
        };
        if !interval_probability.value().is_finite() {
            return Err(QSError::InvalidValueErr(
                "Nonfinite prepayment probability".into(),
            ));
        }
        Ok(interval_probability)
    }
}

impl<T: Scalar> PrepaymentModel<T> for PrepaymentModelConfiguration<T> {
    /// Validates annual CPRs and chronological effective dates.
    ///
    /// # Errors
    /// Rejects nonfinite values, CPRs outside `[0, 1]`, empty, missing or
    /// unordered curve dates and inconsistent refinancing parameters.
    fn validate_parameters(&self) -> Result<()> {
        let is_valid_cpr = |rate: T| (0.0..=1.0).contains(&rate.value());
        match self {
            Self::CPR(rate) if !is_valid_cpr(*rate) => Err(QSError::InvalidValueErr(format!(
                "Annual CPR {rate} must be between zero and one"
            ))),
            Self::None | Self::CPR(_) => Ok(()),
            Self::CPRCurve(effective_rates) => {
                if effective_rates.is_empty() {
                    return Err(QSError::InvalidValueErr(
                        "A CPR curve requires at least one dated rate".into(),
                    ));
                }
                let mut previous_date = Date::empty();
                for &(date, rate) in effective_rates {
                    if date <= previous_date || !is_valid_cpr(rate) {
                        return Err(QSError::InvalidValueErr(format!(
                            "Expected an increasing effective date and CPR in [0, 1], got {rate} on {date}"
                        )));
                    }
                    previous_date = date;
                }
                Ok(())
            }
            Self::Refinancing {
                base_cpr,
                incentive_multiplier,
                maximum_cpr,
            } => {
                if !is_valid_cpr(*base_cpr)
                    || !is_valid_cpr(*maximum_cpr)
                    || base_cpr > maximum_cpr
                    || !incentive_multiplier.value().is_finite()
                    || *incentive_multiplier < 0.0
                {
                    return Err(QSError::InvalidValueErr(format!(
                        "Invalid refinancing terms with base CPR {base_cpr}, multiplier {incentive_multiplier} and maximum CPR {maximum_cpr}"
                    )));
                }
                Ok(())
            }
        }
    }

    fn configuration(&self) -> Option<&Self> {
        Some(self)
    }

    fn requires_refinancing_benchmark(&self) -> bool {
        matches!(self, Self::Refinancing { .. })
    }

    /// Converts the annual CPR at the interval start into a conditional
    /// repayment fraction. Before the first dated rate the CPR is zero.
    ///
    /// # Errors
    /// Propagates invalid model parameters, interval dates or refinancing observations.
    fn conditional_prepayment_probability(&self, state: &PrepaymentModelState<T>) -> Result<T> {
        self.prepayment_probability_for(state)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        ad::{Recorded, Recording, RecordingScope},
        models::{prepaymentmodel::PrepaymentModel, prepaymentmodelstate::PrepaymentModelState},
        time::date::Date,
        utils::errors::Result,
    };

    use super::PrepaymentModelConfiguration;

    fn sample_monthly_prepayment_state() -> PrepaymentModelState<f64> {
        PrepaymentModelState::new(
            Date::new(2026, 1, 1),
            Date::new(2026, 2, 1),
            1.0 / 12.0,
            100.0,
            0.06,
            0.03,
        )
    }

    #[test]
    fn transformed_risk_parameters_must_still_satisfy_the_model() -> Result<()> {
        let dated_cpr = PrepaymentModelConfiguration::dated_cpr(vec![
            (Date::new(2026, 1, 1), 0.06),
            (Date::new(2026, 7, 1), 0.11),
        ])?;
        assert!(dated_cpr.map_parameters(|_, _| f64::NAN).is_err());
        let refinancing = PrepaymentModelConfiguration::refinancing_incentive(0.04, 2.0, 0.15)?;
        let lowered_cap = refinancing.map_parameters(|parameter, rate| {
            if parameter == "maximum_cpr" {
                0.02
            } else {
                rate
            }
        });
        assert!(lowered_cap.is_err());
        Ok(())
    }

    #[test]
    fn only_the_effective_cpr_pillar_carries_risk() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let date = Date::new(2026, 3, 1);
        let rates = PrepaymentModelConfiguration::CPRCurve(vec![
            (date - 30, 0.05),
            (date, 0.19),
            (date + 30, 0.11),
        ]);
        let mut inputs = Vec::new();
        let model = rates.map_parameters(|label, rate| {
            let input = Recorded::new(rate);
            inputs.push((label.to_owned(), input));
            input
        })?;
        let state = PrepaymentModelState::new(
            date,
            date + 180,
            0.5,
            100.0.into(),
            0.04.into(),
            0.02.into(),
        );
        let probability = model.conditional_prepayment_probability(&state)?;
        probability.differentiate()?;
        assert_eq!(inputs[1].0, "cpr[2026-03-01]");
        assert_eq!(inputs[0].1.derivative()?.value(), 0.0);
        assert!((inputs[1].1.derivative()?.value() - 1.0 / 1.8).abs() < 1e-14);
        assert_eq!(inputs[2].1.derivative()?.value(), 0.0);
        Ok(())
    }

    #[test]
    fn refinancing_risk_moves_to_the_cap_when_it_binds() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let terms = PrepaymentModelConfiguration::Refinancing {
            base_cpr: 0.03,
            incentive_multiplier: 5.0,
            maximum_cpr: 0.15,
        };
        let mut inputs = Vec::new();
        let model = terms.map_parameters(|_, value| {
            let input = Recorded::new(value);
            inputs.push(input);
            input
        })?;
        assert!(model.requires_refinancing_benchmark());
        let start = Date::new(2026, 1, 15);
        for (coupon, expected) in [(0.04, [1.0, 0.01, 0.0]), (0.08, [0.0, 0.0, 1.0])] {
            let state = PrepaymentModelState::new(
                start,
                start + 365,
                1.0,
                100.0.into(),
                coupon.into(),
                0.03.into(),
            );
            model
                .conditional_prepayment_probability(&state)?
                .differentiate()?;
            for (input, slope) in inputs.iter().zip(expected) {
                assert!((input.derivative()?.value() - slope).abs() < 1e-14);
            }
        }
        Ok(())
    }

    #[test]
    fn empty_dated_models_and_missing_observations_fail_closed() {
        let rates = PrepaymentModelConfiguration::<f64>::CPRCurve(Vec::new());
        assert!(rates.validate_parameters().is_err());
        let invalid = PrepaymentModelConfiguration::CPRCurve(vec![(Date::empty(), 0.05)]);
        assert!(invalid.validate_parameters().is_err());
        let start = Date::new(2026, 1, 15);
        let state = PrepaymentModelState::new(start, start + 30, 0.1, 100.0, 0.04, f64::NAN);
        let model = PrepaymentModelConfiguration::Refinancing {
            base_cpr: 0.03,
            incentive_multiplier: 5.0,
            maximum_cpr: 0.15,
        };
        assert!(model.conditional_prepayment_probability(&state).is_err());
    }

    #[test]
    fn active_cpr_retains_the_derivative_of_annual_survival() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let rate = Recorded::new(0.19);
        let model = PrepaymentModelConfiguration::constant_cpr(rate)?;
        assert!(!model.requires_refinancing_benchmark());
        let state = PrepaymentModelState::new(
            Date::new(2026, 1, 15),
            Date::new(2026, 7, 15),
            0.5,
            Recorded::constant(100.0),
            Recorded::constant(0.06),
            Recorded::constant(0.03),
        );
        let probability = model.conditional_prepayment_probability(&state)?;
        probability.differentiate()?;
        // Half-year survival is sqrt(0.81), with probability slope 1 / (2 * 0.9).
        assert!((probability.value() - 0.10).abs() < 1e-14);
        assert!((rate.derivative()?.value() - 1.0 / 1.8).abs() < 1e-14);
        Ok(())
    }

    #[test]
    fn constant_cpr_validates_rates_and_conversion_intervals() -> Result<()> {
        for rate in [f64::NAN, -0.01, 1.01] {
            assert!(PrepaymentModelConfiguration::constant_cpr(rate).is_err());
        }
        let model = PrepaymentModelConfiguration::constant_cpr(1.0)?;
        let start = Date::new(2026, 1, 15);
        let probability = |end, years| {
            model.conditional_prepayment_probability(&PrepaymentModelState::new(
                start, end, years, 100.0, 0.03, 0.01,
            ))
        };
        assert_eq!(probability(start + 1, 0.0)?, 0.0);
        assert_eq!(probability(start + 1, 1.0 / 365.0)?, 1.0);
        assert!(probability(start, 0.0).is_err());
        assert!(probability(start + 1, f64::NAN).is_err());
        assert!(probability(start + 1, -0.1).is_err());
        Ok(())
    }

    #[test]
    fn annual_cpr_converts_to_conditional_monthly_probability() -> Result<()> {
        let probability = PrepaymentModelConfiguration::CPR(0.12)
            .conditional_prepayment_probability(&sample_monthly_prepayment_state())?;
        assert!((probability - (1.0 - 0.88_f64.powf(1.0 / 12.0))).abs() < 1e-14);
        Ok(())
    }

    #[test]
    fn dated_cpr_uses_interval_start_and_validates_dates() -> Result<()> {
        let date = Date::new(2026, 1, 1);
        let curve = PrepaymentModelConfiguration::CPRCurve(vec![
            (date, 0.12),
            (Date::new(2026, 2, 1), 0.24),
        ]);
        assert_eq!(
            curve.conditional_prepayment_probability(&sample_monthly_prepayment_state())?,
            PrepaymentModelConfiguration::CPR(0.12)
                .conditional_prepayment_probability(&sample_monthly_prepayment_state())?
        );
        assert!(
            PrepaymentModelConfiguration::CPRCurve(vec![(date, 0.1), (date, 0.2)])
                .conditional_prepayment_probability(&sample_monthly_prepayment_state())
                .is_err()
        );
        assert!(PrepaymentModelConfiguration::CPR(f64::NAN)
            .conditional_prepayment_probability(&sample_monthly_prepayment_state())
            .is_err());
        Ok(())
    }

    #[test]
    fn refinancing_incentive_increases_prepayment_and_caps_at_one() -> Result<()> {
        let model = PrepaymentModelConfiguration::Refinancing {
            base_cpr: 0.05,
            incentive_multiplier: 10.0,
            maximum_cpr: 1.0,
        };
        assert!(
            model.conditional_prepayment_probability(&sample_monthly_prepayment_state())?
                > PrepaymentModelConfiguration::CPR(0.05)
                    .conditional_prepayment_probability(&sample_monthly_prepayment_state())?
        );
        assert_eq!(
            PrepaymentModelConfiguration::CPR(1.0)
                .conditional_prepayment_probability(&sample_monthly_prepayment_state())?,
            1.0
        );
        Ok(())
    }
}
