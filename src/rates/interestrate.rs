//! Interest rates and conversions between annual rates and compound factors.

use serde::{Deserialize, Serialize};

use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    time::{date::Date, daycounter::DayCounter, enums::Frequency},
    utils::errors::{QSError, Result},
};

use super::compounding::Compounding;

/// Day-count convention, compounding method and compounding frequency for a rate.
///
/// The default is simple interest on ACT/360. The frequency field defaults to annual.
///
/// # Example
/// ```
/// use quantsupport::prelude::*;
///
/// let rate_definition = RateDefinition::new(DayCounter::Actual360, Compounding::Simple, Frequency::Annual);
/// assert_eq!(rate_definition.compounding(), Compounding::Simple);
/// assert_eq!(rate_definition.frequency(), Frequency::Annual);
/// assert_eq!(rate_definition.day_counter(), DayCounter::Actual360);
/// ```
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RateDefinition {
    day_counter: DayCounter,
    compounding: Compounding,
    frequency: Frequency,
}

impl RateDefinition {
    /// Creates a new [`RateDefinition`] with the specified day counter, compounding, and frequency.
    #[must_use]
    pub const fn new(
        day_counter: DayCounter,
        compounding: Compounding,
        frequency: Frequency,
    ) -> Self {
        Self {
            day_counter,
            compounding,
            frequency,
        }
    }

    /// Converts a compound factor into an annual rate in decimal units.
    ///
    /// For a forward rate, use the start discount factor divided by the end
    /// discount factor. Measure `years` on the index or contract day count.
    ///
    /// # Errors
    /// Rejects nonpositive or nonfinite factors, negative or nonfinite times,
    /// and invalid periodic frequencies. At zero time the factor must be
    /// within `1e-12` of one.
    pub fn rate_from_factor<T: Scalar>(self, factor: T, years: f64) -> Result<T> {
        if !factor.value().is_finite() || factor.value() <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Positive finite compound factor required".into(),
            ));
        }
        if !years.is_finite() || years < 0.0 {
            return Err(QSError::InvalidValueErr(
                "Non-negative finite time required".into(),
            ));
        }
        let periods_per_year = f64::from(self.frequency as i32);
        if !matches!(
            self.compounding,
            Compounding::Simple | Compounding::Continuous
        ) && matches!(
            self.frequency,
            Frequency::Once | Frequency::NoFrequency | Frequency::OtherFrequency
        ) {
            return Err(QSError::InvalidValueErr(
                "Periodic compounding requires a periodic frequency".into(),
            ));
        }
        if years == 0.0 {
            return if (factor.value() - 1.0).abs() < 1e-12 {
                Ok(T::zero())
            } else {
                Err(QSError::InvalidValueErr("Positive time required".into()))
            };
        }
        // Keep the derivative at a unit factor for positive accrual periods.
        let simple = || factor.sub_val(T::one()).div_val(T::scalar(years));
        let periodic = || {
            factor
                .powf(1.0 / (periods_per_year * years))
                .sub_val(T::one())
                .mul_val(T::scalar(periods_per_year))
        };
        Ok(match self.compounding {
            Compounding::Simple => simple(),
            Compounding::Continuous => factor.ln().div_val(T::scalar(years)),
            Compounding::SimpleThenCompounded if years <= 1.0 / periods_per_year => simple(),
            Compounding::CompoundedThenSimple if years > 1.0 / periods_per_year => simple(),
            Compounding::Compounded
            | Compounding::SimpleThenCompounded
            | Compounding::CompoundedThenSimple => periodic(),
        })
    }

    /// Returns the compounding method of this rate definition.
    #[must_use]
    pub const fn compounding(&self) -> Compounding {
        self.compounding
    }

    /// Returns the frequency of this rate definition.
    #[must_use]
    pub const fn frequency(&self) -> Frequency {
        self.frequency
    }

    /// Returns the day counter of this rate definition.
    #[must_use]
    pub const fn day_counter(&self) -> DayCounter {
        self.day_counter
    }

    /// Changes the day-count convention and keeps the compounding method and frequency.
    #[must_use]
    pub const fn with_day_counter(mut self, day_counter: DayCounter) -> Self {
        self.day_counter = day_counter;
        self
    }
}

impl Default for RateDefinition {
    fn default() -> Self {
        Self {
            day_counter: DayCounter::Actual360,
            compounding: Compounding::Simple,
            frequency: Frequency::Annual,
        }
    }
}

/// Decimal interest-rate value with its day-count and compounding conventions.
///
/// For example, `0.05` denotes 5%.
///
/// ## Example
/// ```
/// use quantsupport::rates::interestrate::InterestRate;
/// use quantsupport::time::{date::Date, daycounter::DayCounter, enums::Frequency};
/// use quantsupport::rates::compounding::Compounding;
///
/// let rate = InterestRate::new(0.05, Compounding::Simple, Frequency::Annual, DayCounter::Actual360);
/// assert_eq!(rate.rate(), 0.05);
/// assert_eq!(rate.compounding(), Compounding::Simple);
/// assert_eq!(rate.frequency(), Frequency::Annual);
/// assert_eq!(rate.day_counter(), DayCounter::Actual360);
/// ```
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterestRate<T>
where
    T: Scalar,
{
    rate: T,
    rate_definition: RateDefinition,
}

impl<T> InterestRate<T>
where
    T: Scalar,
{
    /// Creates a new [`InterestRate<T>`] with the specified rate value and rate definition parameters.
    #[must_use]
    pub const fn new(
        rate: T,
        compounding: Compounding,
        frequency: Frequency,
        day_counter: DayCounter,
    ) -> Self {
        Self {
            rate,
            rate_definition: RateDefinition::new(day_counter, compounding, frequency),
        }
    }

    /// Creates a new [`InterestRate<T>`] from a rate value and a [`RateDefinition`].
    #[must_use]
    pub const fn from_rate_definition(rate: T, rate_definition: RateDefinition) -> Self {
        Self {
            rate,
            rate_definition,
        }
    }

    /// Calculates the annual rate implied by a compound factor over `t` years
    /// and retains the conventions for subsequent accruals.
    ///
    /// # Errors
    /// Returns an error if the factor, time or frequency is invalid for
    /// [the requested compounding convention](RateDefinition::rate_from_factor).
    pub fn implied_rate(
        compound: T,
        result_dc: DayCounter,
        comp: Compounding,
        freq: Frequency,
        t: f64,
    ) -> Result<Self> {
        let rate_definition = RateDefinition::new(result_dc, comp, freq);
        let rate = rate_definition.rate_from_factor(compound, t)?;
        Ok(Self {
            rate,
            rate_definition,
        })
    }

    /// Returns the rate value of this interest rate.
    #[must_use]
    pub const fn rate_ref(&self) -> &T {
        &self.rate
    }

    /// Returns a mutable reference to the decimal rate value.
    #[must_use]
    pub const fn rate_mut(&mut self) -> &mut T {
        &mut self.rate
    }

    /// Returns the rate value of this interest rate.
    #[must_use]
    pub const fn rate(&self) -> T {
        self.rate
    }

    /// Returns the rate definition of this interest rate.
    #[must_use]
    pub const fn rate_definition(&self) -> RateDefinition {
        self.rate_definition
    }

    /// Returns the compounding method of this interest rate.
    #[must_use]
    pub const fn compounding(&self) -> Compounding {
        self.rate_definition.compounding
    }

    /// Returns the frequency of this interest rate.
    #[must_use]
    pub const fn frequency(&self) -> Frequency {
        self.rate_definition.frequency
    }

    /// Returns the day counter of this interest rate.
    #[must_use]
    pub const fn day_counter(&self) -> DayCounter {
        self.rate_definition.day_counter
    }
}

impl From<InterestRate<f64>> for InterestRate<Recorded> {
    /// Keeps the rate conventions when converting the numerical rate to a recorded value.
    fn from(value: InterestRate<f64>) -> Self {
        Self::from_rate_definition(Recorded::new(value.rate().value()), value.rate_definition())
    }
}

impl From<InterestRate<Recorded>> for InterestRate<f64> {
    /// Extracts the current rate and its conventions without carrying derivatives.
    fn from(value: InterestRate<Recorded>) -> Self {
        Self::from_rate_definition(value.rate().value(), value.rate_definition())
    }
}

impl InterestRate<f64> {
    /// Calculates the compound factor between two dates using the day counter.
    #[must_use]
    pub fn compound_factor(&self, start: Date, end: Date) -> f64 {
        let day_counter = self.day_counter();
        let year_fraction = day_counter.year_fraction(start, end);
        self.compound_factor_from_yf(year_fraction)
    }

    /// Calculates the compound factor from a year fraction.
    #[must_use]
    pub fn compound_factor_from_yf(&self, year_fraction: f64) -> f64 {
        let rate = self.rate();
        let compounding = self.compounding();
        let f = f64::from(self.frequency() as i32);
        match compounding {
            Compounding::Simple => rate.mul_add(year_fraction, 1.0),
            Compounding::Compounded => (1.0 + rate / f).powf(f * year_fraction),
            Compounding::Continuous => (rate * year_fraction).exp(),
            Compounding::SimpleThenCompounded => {
                if year_fraction <= 1.0 / f {
                    rate.mul_add(year_fraction, 1.0)
                } else {
                    (1.0 + rate / f).powf(year_fraction * f)
                }
            }
            Compounding::CompoundedThenSimple => {
                if year_fraction > 1.0 / f {
                    rate.mul_add(year_fraction, 1.0)
                } else {
                    (1.0 + rate / f).powf(year_fraction * f)
                }
            }
        }
    }

    /// Calculates the discount factor between two dates.
    #[must_use]
    pub fn discount_factor(&self, start: Date, end: Date) -> f64 {
        1.0 / self.compound_factor(start, end)
    }
}

impl InterestRate<Recorded> {
    /// Calculates the compound factor between two dates using the day counter.
    #[must_use]
    pub fn compound_factor(&self, start: Date, end: Date) -> Recorded {
        let day_counter = self.day_counter();
        let year_fraction = day_counter.year_fraction(start, end); // for now
        self.compound_factor_from_yf(year_fraction)
    }

    /// Calculates the compound factor from a year fraction.
    #[must_use]
    pub fn compound_factor_from_yf(&self, year_fraction: f64) -> Recorded {
        let rate = self.rate();
        let compounding = self.compounding();
        let f = f64::from(self.frequency() as i32);
        match compounding {
            Compounding::Simple => rate * year_fraction + 1.0_f64,
            Compounding::Compounded => (1.0_f64 + rate / f).powf(year_fraction * f),
            Compounding::Continuous => (rate * year_fraction).exp(),
            Compounding::SimpleThenCompounded => {
                if year_fraction <= 1.0 / f {
                    rate * year_fraction + 1.0_f64
                } else {
                    (1.0_f64 + rate / f).powf(year_fraction * f)
                }
            }
            Compounding::CompoundedThenSimple => {
                if year_fraction > 1.0 / f {
                    rate * year_fraction + 1.0_f64
                } else {
                    (1.0_f64 + rate / f).powf(year_fraction * f)
                }
            }
        }
    }

    /// Calculates the discount factor between two dates.
    #[must_use]
    pub fn discount_factor(&self, start: Date, end: Date) -> Recorded {
        1.0_f64 / self.compound_factor(start, end)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
        },
        rates::{
            compounding::Compounding,
            interestrate::{InterestRate, RateDefinition},
        },
        time::{daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    struct InterestRateData {
        rate: f64,
        compounding: Compounding,
        frequency: Frequency,
        time: f64,
        compounding2: Compounding,
        frequency2: Frequency,
        rate2: f64,
        precision: i64,
    }
    #[allow(clippy::too_many_lines)]
    fn test_cases() -> Vec<InterestRateData> {
        let test_cases = vec![
            InterestRateData {
                rate: 0.0800,
                compounding: Compounding::Compounded,
                frequency: Frequency::Quarterly,
                time: 1.00,
                compounding2: Compounding::Continuous,
                frequency2: Frequency::Annual,
                rate2: 0.0792,
                precision: 4,
            },
            InterestRateData {
                rate: 0.1200,
                compounding: Compounding::Continuous,
                frequency: Frequency::Annual,
                time: 1.00,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Annual,
                rate2: 0.1275,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0800,
                compounding: Compounding::Compounded,
                frequency: Frequency::Quarterly,
                time: 1.00,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Annual,
                rate2: 0.0824,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0700,
                compounding: Compounding::Compounded,
                frequency: Frequency::Quarterly,
                time: 1.00,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Semiannual,
                rate2: 0.0706,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0100,
                compounding: Compounding::Compounded,
                frequency: Frequency::Annual,
                time: 1.00,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Annual,
                rate2: 0.0100,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0200,
                compounding: Compounding::Simple,
                frequency: Frequency::Annual,
                time: 1.00,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Annual,
                rate2: 0.0200,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0300,
                compounding: Compounding::Compounded,
                frequency: Frequency::Semiannual,
                time: 0.50,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Annual,
                rate2: 0.0300,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Simple,
                frequency: Frequency::Annual,
                time: 0.50,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Semiannual,
                rate2: 0.0400,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0500,
                compounding: Compounding::Compounded,
                frequency: Frequency::EveryFourthMonth,
                time: 1.0 / 3.0,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Annual,
                rate2: 0.0500,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0600,
                compounding: Compounding::Simple,
                frequency: Frequency::Annual,
                time: 1.0 / 3.0,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::EveryFourthMonth,
                rate2: 0.0600,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0500,
                compounding: Compounding::Compounded,
                frequency: Frequency::Quarterly,
                time: 0.25,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Annual,
                rate2: 0.0500,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0600,
                compounding: Compounding::Simple,
                frequency: Frequency::Annual,
                time: 0.25,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Quarterly,
                rate2: 0.0600,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0700,
                compounding: Compounding::Compounded,
                frequency: Frequency::Bimonthly,
                time: 1.0 / 6.0,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Annual,
                rate2: 0.0700,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0800,
                compounding: Compounding::Simple,
                frequency: Frequency::Annual,
                time: 1.0 / 6.0,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Bimonthly,
                rate2: 0.0800,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0900,
                compounding: Compounding::Compounded,
                frequency: Frequency::Monthly,
                time: 1.0 / 12.0,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Annual,
                rate2: 0.0900,
                precision: 4,
            },
            InterestRateData {
                rate: 0.1000,
                compounding: Compounding::Simple,
                frequency: Frequency::Annual,
                time: 1.0 / 12.0,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Monthly,
                rate2: 0.1000,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0300,
                compounding: Compounding::SimpleThenCompounded,
                frequency: Frequency::Semiannual,
                time: 0.25,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Annual,
                rate2: 0.0300,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0300,
                compounding: Compounding::SimpleThenCompounded,
                frequency: Frequency::Semiannual,
                time: 0.25,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Semiannual,
                rate2: 0.0300,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0300,
                compounding: Compounding::SimpleThenCompounded,
                frequency: Frequency::Semiannual,
                time: 0.25,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Quarterly,
                rate2: 0.0300,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0300,
                compounding: Compounding::SimpleThenCompounded,
                frequency: Frequency::Semiannual,
                time: 0.50,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Annual,
                rate2: 0.0300,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0300,
                compounding: Compounding::SimpleThenCompounded,
                frequency: Frequency::Semiannual,
                time: 0.50,
                compounding2: Compounding::Simple,
                frequency2: Frequency::Semiannual,
                rate2: 0.0300,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0300,
                compounding: Compounding::SimpleThenCompounded,
                frequency: Frequency::Semiannual,
                time: 0.75,
                compounding2: Compounding::Compounded,
                frequency2: Frequency::Semiannual,
                rate2: 0.0300,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Simple,
                frequency: Frequency::Semiannual,
                time: 0.25,
                compounding2: Compounding::SimpleThenCompounded,
                frequency2: Frequency::Quarterly,
                rate2: 0.0400,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Simple,
                frequency: Frequency::Semiannual,
                time: 0.25,
                compounding2: Compounding::SimpleThenCompounded,
                frequency2: Frequency::Semiannual,
                rate2: 0.0400,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Simple,
                frequency: Frequency::Semiannual,
                time: 0.25,
                compounding2: Compounding::SimpleThenCompounded,
                frequency2: Frequency::Annual,
                rate2: 0.0400,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Compounded,
                frequency: Frequency::Quarterly,
                time: 0.50,
                compounding2: Compounding::SimpleThenCompounded,
                frequency2: Frequency::Quarterly,
                rate2: 0.0400,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Simple,
                frequency: Frequency::Semiannual,
                time: 0.50,
                compounding2: Compounding::SimpleThenCompounded,
                frequency2: Frequency::Semiannual,
                rate2: 0.0400,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Simple,
                frequency: Frequency::Semiannual,
                time: 0.50,
                compounding2: Compounding::SimpleThenCompounded,
                frequency2: Frequency::Annual,
                rate2: 0.0400,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Compounded,
                frequency: Frequency::Quarterly,
                time: 0.75,
                compounding2: Compounding::SimpleThenCompounded,
                frequency2: Frequency::Quarterly,
                rate2: 0.0400,
                precision: 4,
            },
            InterestRateData {
                rate: 0.0400,
                compounding: Compounding::Compounded,
                frequency: Frequency::Semiannual,
                time: 0.75,
                compounding2: Compounding::SimpleThenCompounded,
                frequency2: Frequency::Semiannual,
                rate2: 0.0400,
                precision: 4,
            },
        ];
        test_cases
    }
    #[test]
    fn test_all_cases() {
        let test_cases = test_cases();
        for test_case in test_cases {
            let rate: InterestRate<f64> = InterestRate::new(
                test_case.rate,
                test_case.compounding,
                test_case.frequency,
                DayCounter::Actual360,
            );
            let implied_rate: InterestRate<f64> = InterestRate::<f64>::implied_rate(
                rate.compound_factor_from_yf(test_case.time),
                DayCounter::Actual360,
                test_case.compounding2,
                test_case.frequency2,
                test_case.time,
            )
            .unwrap_or_else(|e| {
                panic!(
                    "implied_rate should succeed in test_implied_rate_for_compounding_and_frequency: {e}"
                )
            });
            let precision_i32 = i32::try_from(test_case.precision)
                .unwrap_or_else(|_| panic!("precision should fit in i32"));
            let precision_limit = f64::from(precision_i32);
            assert!((implied_rate.rate() - test_case.rate2).abs() < precision_limit / 100.0);
        }
    }

    #[test]
    fn test_rate_definition_new() {
        let rd = RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        );
        assert_eq!(rd.compounding(), Compounding::Simple);
        assert_eq!(rd.frequency(), Frequency::Annual);
        assert_eq!(rd.day_counter(), DayCounter::Actual360);
    }

    #[test]
    fn test_rate_definition_common_definition() {
        let rd = RateDefinition::default();
        assert_eq!(rd.compounding(), Compounding::Simple);
        assert_eq!(rd.frequency(), Frequency::Annual);
        assert_eq!(rd.day_counter(), DayCounter::Actual360);
    }

    #[test]
    fn test_interest_rate_new() {
        let ir = InterestRate::new(
            0.05,
            Compounding::Simple,
            Frequency::Annual,
            DayCounter::Actual360,
        );
        assert!((ir.rate() - 0.05).abs() < 1e-12);
        assert_eq!(ir.compounding(), Compounding::Simple);
        assert_eq!(ir.frequency(), Frequency::Annual);
        assert_eq!(ir.day_counter(), DayCounter::Actual360);
    }

    #[test]
    fn test_interest_rate_from_rate_definition() {
        let rd = RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        );
        let ir = InterestRate::from_rate_definition(0.05, rd);
        assert!((ir.rate() - 0.05).abs() < 1e-12);
        assert_eq!(ir.compounding(), Compounding::Simple);
        assert_eq!(ir.frequency(), Frequency::Annual);
        assert_eq!(ir.day_counter(), DayCounter::Actual360);
    }

    const EPSILON: f64 = 1e-9; // or any other small value that you choose

    #[test]
    fn unit_factor_retains_the_forward_sensitivity_over_a_positive_period() -> Result<()> {
        let definition = RateDefinition::default();
        let _scope = RecordingScope::new();
        Recording::start();
        let start = Recorded::new(0.5);
        let end = Recorded::new(0.5);
        let rate = definition.rate_from_factor(start / end, 0.25)?;
        Recording::stop();
        rate.differentiate()?;

        // For (start / end - 1) / years, equal discounts give opposite
        // derivatives of magnitude 1 / (end * years). All inputs are exact.
        assert_eq!(rate.value(), 0.0);
        assert_eq!(start.derivative()?.value(), 8.0);
        assert_eq!(end.derivative()?.value(), -8.0);
        Ok(())
    }

    #[test]
    fn zero_time_requires_a_unit_compound_factor() -> Result<()> {
        let definition = RateDefinition::default();
        assert_eq!(definition.rate_from_factor(1.0, 0.0)?, 0.0);
        assert!(matches!(
            definition.rate_from_factor(1.01, 0.0),
            Err(QSError::InvalidValueErr(_))
        ));
        Ok(())
    }

    #[test]
    fn only_periodic_rates_require_a_periodic_frequency() {
        for frequency in [
            Frequency::Once,
            Frequency::NoFrequency,
            Frequency::OtherFrequency,
        ] {
            for compounding in [
                Compounding::Simple,
                Compounding::Continuous,
                Compounding::Compounded,
                Compounding::SimpleThenCompounded,
                Compounding::CompoundedThenSimple,
            ] {
                let allowed = matches!(compounding, Compounding::Simple | Compounding::Continuous);
                assert_eq!(
                    InterestRate::<f64>::implied_rate(
                        1.04,
                        DayCounter::Actual360,
                        compounding,
                        frequency,
                        1.0
                    )
                    .is_ok(),
                    allowed
                );
                assert_eq!(
                    InterestRate::<Recorded>::implied_rate(
                        Recorded::new(1.04),
                        DayCounter::Actual360,
                        compounding,
                        frequency,
                        1.0
                    )
                    .is_ok(),
                    allowed
                );
            }
        }
    }

    #[test]
    fn test_implied_rate() -> Result<()> {
        // Choose parameters that make sense for your implied_rate function
        // For example:
        let ir = InterestRate::<f64>::implied_rate(
            1.05,
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
            1.0,
        )?;
        let expected_rate = 0.05;
        assert!((ir.rate() - expected_rate).abs() < EPSILON);
        Ok(())
    }

    #[test]
    fn test_implied_rate_panic() {
        let err = InterestRate::<f64>::implied_rate(
            0.0,
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
            1.0,
        );
        assert!(err.is_err());
    }
}
