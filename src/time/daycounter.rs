use serde::{Deserialize, Serialize};

use super::daycounters::{
    actual360::Actual360,
    actual365::Actual365,
    actualactual::ActualActual,
    business252::Business252,
    thirty360::{Thirty360, Thirty360US},
};
use crate::{
    time::{date::Date, daycounters::daycount::DayCount},
    utils::errors::{QSError, Result},
};

/// Day-count convention used to measure the interval between two dates.
///
/// [`Self::day_count`] returns the number of days under the convention.
/// [`Self::year_fraction`] expresses the same interval in years. For a
/// coupon, this year fraction is the accrual fraction applied to the rate.
///
/// A 90-day deposit at 4% simple interest pays 1% of principal under ACT/360.
/// ACT/365 Fixed counts the same 90 days but divides by 365.
///
/// ```
/// use quantsupport::prelude::{Date, DayCounter};
///
/// let start = Date::new(2025, 1, 2);
/// let end = Date::new(2025, 4, 2);
/// let act_360 = DayCounter::Actual360;
/// let act_365_fixed = DayCounter::Actual365;
/// assert_eq!(act_360.day_count(start, end), 90);
/// assert_eq!(act_365_fixed.day_count(start, end), 90);
/// assert_eq!(act_360.year_fraction(start, end), 90.0 / 360.0);
/// assert_eq!(act_365_fixed.year_fraction(start, end), 90.0 / 365.0);
/// let interest = 100_000.0 * 0.04 * act_360.year_fraction(start, end);
/// assert!((interest - 1_000.0).abs() < 1e-10);
/// ```
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DayCounter {
    /// ACT/360 divides elapsed calendar days by 360.
    Actual360,
    /// ACT/365 Fixed divides elapsed calendar days by 365, even in a leap year.
    Actual365,
    /// 30/360 (ISMA) applies the month-end adjustments in [`Thirty360`].
    Thirty360,
    /// This 30/360 variant treats each February month-end as day 30.
    /// See [`Thirty360US`] for differences from US/NASD rules.
    Thirty360US,
    /// ACT/ACT (ISDA) divides days in each calendar year by 365 or 366
    /// according to that year, then adds the fractions.
    ActualActual,
    /// Business/252 counts business days on the Brazil settlement calendar.
    Business252,
}

impl DayCounter {
    /// Calculates the day count between two dates using the selected day count convention.
    #[must_use]
    pub fn day_count(&self, start: Date, end: Date) -> i64 {
        match self {
            Self::Actual360 => Actual360::day_count(start, end),
            Self::Actual365 => Actual365::day_count(start, end),
            Self::Thirty360 => Thirty360::day_count(start, end),
            Self::Thirty360US => Thirty360US::day_count(start, end),
            Self::ActualActual => ActualActual::day_count(start, end),
            Self::Business252 => Business252::day_count(start, end),
        }
    }

    /// Calculates the year fraction between two dates using the selected day count convention.
    #[must_use]
    pub fn year_fraction(&self, start: Date, end: Date) -> f64 {
        match self {
            Self::Actual360 => Actual360::year_fraction(start, end),
            Self::Actual365 => Actual365::year_fraction(start, end),
            Self::Thirty360 => Thirty360::year_fraction(start, end),
            Self::Thirty360US => Thirty360US::year_fraction(start, end),
            Self::ActualActual => ActualActual::year_fraction(start, end),
            Self::Business252 => Business252::year_fraction(start, end),
        }
    }
}

impl TryFrom<String> for DayCounter {
    type Error = QSError;

    fn try_from(s: String) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "actual360" => Ok(Self::Actual360),
            "actual365" => Ok(Self::Actual365),
            "thirty360" => Ok(Self::Thirty360),
            "thirty360us" => Ok(Self::Thirty360US),
            "actualactual" => Ok(Self::ActualActual),
            "business252" => Ok(Self::Business252),
            _ => Err(QSError::InvalidValueErr(format!(
                "Invalid day counter: {s}"
            ))),
        }
    }
}

impl From<DayCounter> for String {
    fn from(day_counter: DayCounter) -> Self {
        match day_counter {
            DayCounter::Actual360 => "Actual360".to_string(),
            DayCounter::Actual365 => "Actual365".to_string(),
            DayCounter::Thirty360 => "Thirty360".to_string(),
            DayCounter::Thirty360US => "Thirty360US".to_string(),
            DayCounter::ActualActual => "ActualActual".to_string(),
            DayCounter::Business252 => "Business252".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversing_a_one_day_accrual_reverses_the_day_count_and_fraction() {
        let start = Date::new(2020, 1, 1);
        let end = Date::new(2020, 1, 2);
        for (basis, denominator) in [
            (DayCounter::Actual360, 360.0),
            (DayCounter::Actual365, 365.0),
            (DayCounter::Thirty360, 360.0),
            (DayCounter::Thirty360US, 360.0),
            (DayCounter::ActualActual, 366.0),
        ] {
            assert_eq!(basis.day_count(start, end), 1, "{basis:?}");
            assert_eq!(basis.day_count(end, start), -1, "{basis:?}");
            assert!(
                (basis.year_fraction(start, end) - 1.0 / denominator).abs() < 1e-12,
                "{basis:?}"
            );
            assert!(
                (basis.year_fraction(end, start) + 1.0 / denominator).abs() < 1e-12,
                "{basis:?}"
            );
        }
    }

    #[test]
    fn thirty_360_adjusts_an_ending_31st_only_for_late_month_starts() {
        let december_10 = Date::new(2023, 12, 10);
        let december_30 = Date::new(2023, 12, 30);
        let december_31 = Date::new(2023, 12, 31);
        let january_1 = Date::new(2024, 1, 1);
        for (start, end, days) in [
            (december_10, december_30, 20.0),
            (december_10, december_31, 21.0),
            (december_10, january_1, 21.0),
            (december_30, december_31, 0.0),
            (december_30, january_1, 1.0),
            (december_31, january_1, 1.0),
        ] {
            let fraction = DayCounter::Thirty360.year_fraction(start, end);
            assert!((fraction - days / 360.0).abs() < 1e-12, "{start} to {end}");
        }
    }

    #[test]
    fn thirty_360_counts_february_end_without_a_month_end_adjustment() {
        for (year, last_day, days) in [(2023, 28, 18.0), (2024, 29, 19.0)] {
            let start = Date::new(year, 2, 10);
            let february_end =
                DayCounter::Thirty360.year_fraction(start, Date::new(year, 2, last_day));
            let march_start = DayCounter::Thirty360.year_fraction(start, Date::new(year, 3, 1));
            assert!((february_end - days / 360.0).abs() < 1e-12, "{year}");
            assert!((march_start - 21.0 / 360.0).abs() < 1e-12, "{year}");
        }
    }
}
