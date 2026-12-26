use super::daycount::DayCount;
use crate::time::calendars::brazil::Market;
use crate::time::{
    calendar::Calendar,
    calendars::{brazil::Brazil, traits::IsCalendar},
    date::Date,
};

/// # `Business252`
///
/// Business/252 using the Brazil Settlement calendar.
///
/// Counts business days in `[start, end)` and divides by 252 for the year
/// fraction; this implementation does not accept an arbitrary calendar.
///
/// ## Example
/// ```
/// use quantsupport::time::date::Date;
/// use quantsupport::time::daycounters::business252::Business252;
/// use quantsupport::time::daycounters::daycount::DayCount;
///
/// let start = Date::new(2020, 1, 1);
/// let end = Date::new(2020, 2, 1);
/// assert_eq!(Business252::day_count(start, end), 22);
/// assert_eq!(Business252::year_fraction(start, end), 22.0 / 252.0);
/// ```
pub struct Business252;

impl DayCount for Business252 {
    fn day_count(start: Date, end: Date) -> i64 {
        let calendar = Calendar::Brazil(Brazil::new(Market::Settlement));

        calendar.business_days_between(start, end, true, false)
    }

    fn year_fraction(start: Date, end: Date) -> f64 {
        let days = i32::try_from(Self::day_count(start, end))
            .unwrap_or_else(|_| panic!("day count should fit in i32"));
        f64::from(days) / 252.0
    }
}

#[cfg(test)]
mod test {
    use crate::time::date::Date;
    use crate::time::daycounters::business252::Business252;
    use crate::time::daycounters::daycount::DayCount;

    #[test]
    fn test_business252() {
        let start = Date::new(2020, 1, 1);
        let end = Date::new(2020, 2, 1);
        assert_eq!(Business252::day_count(start, end), 22);
        let yf = Business252::year_fraction(start, end);
        assert!((yf - 22.0 / 252.0).abs() < 1e-12);
    }

    #[test]
    fn accrual_excludes_end_and_handles_reversed_dates() {
        let friday = Date::new(2026, 1, 9);
        let saturday = Date::new(2026, 1, 10);
        let monday = Date::new(2026, 1, 12);
        // Splitting at Saturday assigns Friday's accrual to the first interval.
        assert_eq!(Business252::day_count(friday, saturday), 1);
        assert_eq!(Business252::day_count(saturday, monday), 0);
        assert_eq!(Business252::day_count(friday, monday), 1);
        assert_eq!(Business252::day_count(monday, friday), -1);
        assert_eq!(Business252::day_count(friday, friday), 0);
        assert_eq!(Business252::day_count(monday, monday + 1), 1);
        assert_eq!(Business252::day_count(monday + 1, monday), -1);
    }
}
