use std::collections::HashSet;

use chrono::{Datelike, NaiveDate, Weekday};

use crate::time::date::Date;

use super::traits::{ImplCalendar, IsCalendar};

/// # Market
/// Defines the relevant market for the United States calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Market {
    /// Settlement market.
    Settlement,
    /// Libor Impact market.
    LiborImpact,
    /// New York Stock Exchange market.
    Nyse,
    /// Government Bond market.
    GovernmentBond,
    /// North American Electric Reliability Corporation market.
    Nerc,
    /// Federal Reserve market.
    FederalReserve,
    /// Secured Overnight Financing Rate market.
    Sofr,
}

/// # `UnitedStates`
/// A calendar for the United States.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitedStates {
    market: Market,
    added_holidays: HashSet<Date>,
    removed_holidays: HashSet<Date>,
}

impl UnitedStates {
    /// Creates a new `UnitedStates` calendar for the specified market.
    #[must_use]
    pub fn new(market: Market) -> Self {
        Self {
            market,
            added_holidays: HashSet::new(),
            removed_holidays: HashSet::new(),
        }
    }

    /// Checks whether the weekday is Saturday or Sunday.
    fn is_weekend(day: Weekday) -> bool {
        day == Weekday::Sat || day == Weekday::Sun
    }

    /// Checks the date against this calendar's Washington's Birthday observance rule.
    fn is_washington_birthday(day: u32, month: u32, year: i32, weekday: Weekday) -> bool {
        match year {
            y if y >= 1971 => (15..=21).contains(&day) && weekday == Weekday::Mon && month == 2,
            _ => {
                (day == 22
                    || (day == 23 && weekday == Weekday::Mon)
                    || (day == 21 && weekday == Weekday::Fri))
                    && month == 2
            }
        }
    }

    /// Checks the date against this calendar's Memorial Day observance rule.
    fn is_memorial_day(day: u32, month: u32, year: i32, weekday: Weekday) -> bool {
        match year {
            y if y >= 1971 => day >= 25 && weekday == Weekday::Mon && month == 5,
            _ => {
                (day == 30
                    || (day == 31 && weekday == Weekday::Mon)
                    || (day == 29 && weekday == Weekday::Fri))
                    && month == 5
            }
        }
    }

    /// Reserve Banks remain open on Friday when the holiday falls on Saturday.
    fn observes_fixed_holiday(&self, date: NaiveDate, month: u32, day: u32) -> bool {
        date.month() == month
            && (date.day() == day
                || (date.day() == day + 1 && date.weekday() == Weekday::Mon)
                || (date.day() + 1 == day
                    && date.weekday() == Weekday::Fri
                    && self.market != Market::FederalReserve))
    }

    /// Checks the date against this calendar's Thanksgiving observance rule.
    fn is_thanksgiving(day: u32, month: u32, weekday: Weekday) -> bool {
        (22..=28).contains(&day) && weekday == Weekday::Thu && month == 11
    }

    /// Columbus Day and Veterans Day close the Reserve Banks and the SOFR market.
    fn is_bank_holiday(date: NaiveDate) -> bool {
        let monday = date.weekday() == Weekday::Mon;
        let columbus_day =
            date.year() >= 1971 && date.month() == 10 && monday && (8..=14).contains(&date.day());
        let veterans_day = if (1971..=1977).contains(&date.year()) {
            date.month() == 10 && monday && (22..=28).contains(&date.day())
        } else {
            date.month() == 11 && (date.day() == 11 || (date.day() == 12 && monday))
        };
        columbus_day || veterans_day
    }

    /// Exceptional closures of the exchange, including the 2001 trading suspension,
    /// Hurricane Sandy and national days of mourning.
    fn is_exchange_closure(date: NaiveDate) -> bool {
        matches!(
            (date.year(), date.month(), date.day()),
            (2001, 9, 11..=14)
                | (2004, 6, 11)
                | (2007, 1, 2)
                | (2012, 10, 29 | 30)
                | (2018, 12, 5)
                | (2025, 1, 9)
        )
    }

    fn is_market_holiday(&self, date: NaiveDate) -> bool {
        let first_king_day = match self.market {
            Market::Nyse => 1998,
            Market::FederalReserve => 1986,
            Market::Sofr => 1983,
            _ => return false,
        };
        let monday = date.weekday() == Weekday::Mon;
        let new_year = date.month() == 1 && (date.day() == 1 || (date.day() == 2 && monday));
        let king_day = date.year() >= first_king_day
            && date.month() == 1
            && monday
            && (15..=21).contains(&date.day());
        let juneteenth = date.year() >= 2022 && self.observes_fixed_holiday(date, 6, 19);
        let labor_day = date.month() == 9 && monday && date.day() <= 7;
        if new_year || king_day || juneteenth || labor_day {
            return true;
        }

        if self.market != Market::Nyse && Self::is_bank_holiday(date) {
            return true;
        }
        if self.market == Market::FederalReserve {
            return false;
        }
        let good_friday =
            i64::from(date.ordinal()) == i64::from(super::traits::easter_monday(date.year()) - 3);
        good_friday
            || if self.market == Market::Nyse {
                Self::is_exchange_closure(date)
            } else {
                matches!(
                    (date.year(), date.month(), date.day()),
                    (2018, 12, 5) | (2012, 10, 30) | (2004, 6, 11)
                )
            }
    }

    /// Determines if the given date is a business day for this calendar's market.
    ///
    /// # Panics
    /// The NYSE and SOFR Good Friday rules require a Gregorian year from 1 to 9999.
    #[must_use]
    pub fn is_business_day(&self, date: NaiveDate) -> bool {
        let weekday = date.weekday();
        let day = date.day();
        let month = date.month();
        let year = date.year();
        !(Self::is_weekend(weekday)
            || Self::is_washington_birthday(day, month, year, weekday)
            || Self::is_memorial_day(day, month, year, weekday)
            || self.observes_fixed_holiday(date, 7, 4)
            || Self::is_thanksgiving(day, month, weekday)
            || self.observes_fixed_holiday(date, 12, 25)
            || self.is_market_holiday(date))
    }
}

impl ImplCalendar for UnitedStates {
    fn impl_is_business_day(&self, date: &Date) -> bool {
        self.is_business_day(date.base_date())
    }
    fn impl_name(&self) -> String {
        format!("UnitedStates({:?})", self.market)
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

impl IsCalendar for UnitedStates {}

impl Default for UnitedStates {
    fn default() -> Self {
        Self::new(Market::Sofr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_us_weekday_closures_for_2026_differ_by_market() {
        let common = [
            (1, 1),
            (1, 19),
            (2, 16),
            (5, 25),
            (6, 19),
            (9, 7),
            (11, 26),
            (12, 25),
        ];
        for (market, specific) in [
            (Market::Nyse, [(4, 3), (7, 3)]),
            (Market::FederalReserve, [(10, 12), (11, 11)]),
        ] {
            let calendar = UnitedStates::new(market);
            let mut expected = common
                .into_iter()
                .chain(specific)
                .map(|(month, day)| Date::new(2026, month, day))
                .collect::<Vec<_>>();
            expected.sort_unstable();
            let closures =
                calendar.holiday_list(Date::new(2026, 1, 1), Date::new(2026, 12, 31), false);
            assert_eq!(closures, expected, "{}", calendar.name());
        }
    }

    #[test]
    fn reserve_banks_and_nyse_observe_weekend_holidays_differently() {
        let banks = UnitedStates::new(Market::FederalReserve);
        let exchange = UnitedStates::new(Market::Nyse);
        for friday in [Date::new(2027, 6, 18), Date::new(2027, 12, 24)] {
            assert!(banks.is_business_day(friday.base_date()));
            assert!(exchange.is_holiday(&friday));
        }
        for calendar in [banks, exchange] {
            assert!(calendar.is_business_day(Date::new(2027, 12, 31).base_date()));
            assert!(calendar.is_holiday(&Date::new(2027, 7, 5)));
            assert!(calendar.is_holiday(&Date::new(2023, 1, 2)));
        }
    }

    #[test]
    fn sofr_calendar_matches_holidays_and_observances() {
        let calendar = UnitedStates::new(Market::Sofr);
        for (year, month, day) in [
            (2026, 1, 1),
            (2026, 1, 19),
            (2026, 4, 3),
            (2026, 6, 19),
            (2026, 7, 3),
            (2026, 9, 7),
            (2026, 10, 12),
            (2026, 11, 11),
            (2026, 11, 26),
            (2026, 12, 25),
            (2027, 6, 18),
        ] {
            assert!(!calendar.is_business_day(Date::new(year, month, day).base_date()));
        }
        for (year, month, day) in [
            (2026, 1, 2),
            (2026, 10, 8),
            (2026, 10, 9),
            (2026, 10, 13),
            (2026, 11, 12),
            (2027, 12, 31),
        ] {
            assert!(calendar.is_business_day(Date::new(year, month, day).base_date()));
        }
    }
}
