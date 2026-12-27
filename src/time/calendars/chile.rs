//! Business days for Chilean bank fixings and Santiago exchange trading.
//!
//! Both markets observe national holidays and the 31 December closure.
//! Separate identifiers allow a market-specific closure to be added to one
//! calendar without changing the observation dates of the other.

use std::collections::HashSet;

use chrono::{Datelike, NaiveDate, Weekday};

use super::traits::{easter_monday, ImplCalendar, IsCalendar};
use crate::time::date::Date;

/// Market whose operating days determine observation or settlement dates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Market {
    /// Chilean banking days for overnight rates and the ICP.
    Banking,
    /// Santiago Stock Exchange.
    SSE,
}

/// Chilean business days for fixing, accrual and settlement schedules.
///
/// The default market is the Santiago Stock Exchange. For ICP observations,
/// use [`Market::Banking`]. The June solstice dates cover 2021 through 2100,
/// assuming Santiago observes UTC−4 in June. Apply any exceptional closures
/// announced for a specific market through [`ImplCalendar::add_holiday`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chile {
    market: Market,
    added_holidays: HashSet<Date>,
    removed_holidays: HashSet<Date>,
}

impl Chile {
    /// Creates a new Chile calendar instance for the specified market.
    #[must_use]
    pub fn new(market: Market) -> Self {
        Self {
            market,
            added_holidays: HashSet::new(),
            removed_holidays: HashSet::new(),
        }
    }

    /// Checks the regular Chilean holiday schedule before individual overrides.
    #[must_use]
    pub fn is_business_day(&self, date: NaiveDate) -> bool {
        let weekday = date.weekday();
        if matches!(weekday, Weekday::Sat | Weekday::Sun) {
            return false;
        }
        let year = date.year();
        let holiday = match (date.month(), date.day()) {
            (1, 2) => year >= 2017 && weekday == Weekday::Mon,
            (3 | 4, _) => i64::from(date.ordinal()) == i64::from(easter_monday(year)) - 3,
            // Law 21.357 observes the local winter solstice. In the first
            // year the holiday was Monday 21 June. Subsequent dates follow
            // the June solstice in Santiago (UTC−4).
            (6, day @ (20 | 21)) if (2021..=2100).contains(&year) => {
                let solstice = match year {
                    2021..=2023
                    | 2026..=2027
                    | 2030..=2031
                    | 2034..=2035
                    | 2038..=2039
                    | 2042..=2043
                    | 2046..=2047
                    | 2051
                    | 2055
                    | 2059
                    | 2063
                    | 2067
                    | 2071
                    | 2075
                    | 2100 => 21,
                    _ => 20,
                };
                day == solstice
            }
            // Law 19.668 moves 29 June and 12 October to the preceding
            // Monday for Tuesday–Thursday, or the next Monday for Friday.
            (6, 26..=29) | (7, 2) | (10, 9..=12 | 15) if year >= 2000 => weekday == Weekday::Mon,
            (1 | 11, 1)
            | (5, 1 | 21)
            | (6, 29)
            | (8, 15)
            | (9, 18 | 19)
            | (10, 12)
            | (12, 8 | 25 | 31) => true,
            (7, 16) => year >= 2007,
            (9, 16) => year == 2022,
            (9, 17) => {
                year == 2010
                    || (year >= 2007 && weekday == Weekday::Mon)
                    || (year >= 2017 && weekday == Weekday::Fri)
            }
            (9, 20) => year == 2010 || (year >= 2007 && weekday == Weekday::Fri),
            (10, 27) | (11, 2) => year >= 2008 && weekday == Weekday::Fri,
            (10, 31) => year >= 2008 && !matches!(weekday, Weekday::Tue | Weekday::Wed),
            _ => false,
        };
        !holiday
    }
}

impl ImplCalendar for Chile {
    fn impl_is_business_day(&self, date: &Date) -> bool {
        self.is_business_day(date.base_date())
    }

    fn impl_name(&self) -> String {
        format!("Chile({:?})", self.market)
    }

    fn added_holidays(&self) -> HashSet<Date> {
        self.added_holidays.clone()
    }

    fn removed_holidays(&self) -> HashSet<Date> {
        self.removed_holidays.clone()
    }

    fn add_holiday(&mut self, date: Date) {
        self.removed_holidays.remove(&date);
        self.added_holidays.insert(date);
    }

    fn remove_holiday(&mut self, date: Date) {
        self.added_holidays.remove(&date);
        self.removed_holidays.insert(date);
    }
}

impl IsCalendar for Chile {}

impl Default for Chile {
    fn default() -> Self {
        Self::new(Market::SSE)
    }
}

#[cfg(test)]
mod tests {
    use super::{Chile, Market};
    use crate::time::date::Date;

    #[test]
    fn santiago_exchange_observes_chilean_holidays() {
        let cal = Chile::new(Market::SSE);
        let expected_hol = vec![
            Date::new(2024, 1, 1),
            Date::new(2024, 3, 29),
            Date::new(2024, 5, 1),
            Date::new(2024, 5, 21),
            Date::new(2024, 6, 20),
            Date::new(2024, 7, 16),
            Date::new(2024, 8, 15),
            Date::new(2024, 9, 18),
            Date::new(2024, 9, 19),
            Date::new(2024, 9, 20),
            Date::new(2024, 10, 31),
            Date::new(2024, 11, 1),
            Date::new(2024, 12, 25),
            Date::new(2024, 12, 31),
        ];
        for d in expected_hol {
            assert!(!cal.is_business_day(d.base_date()));
        }
    }

    #[test]
    fn bank_holidays_follow_the_observation_year() {
        let banks = Chile::new(Market::Banking);
        for (year, month, day) in [
            (2024, 6, 20),
            (2024, 9, 20),
            (2025, 6, 20),
            (2026, 6, 29),
            (2026, 10, 12),
            (2027, 6, 28),
        ] {
            assert!(!banks.is_business_day(Date::new(year, month, day).base_date()));
        }
        for (year, month, day) in [
            (2024, 2, 29),
            (2024, 6, 21),
            (2026, 7, 2),
            (2026, 9, 17),
            (2027, 6, 29),
        ] {
            assert!(banks.is_business_day(Date::new(year, month, day).base_date()));
        }
    }
}
