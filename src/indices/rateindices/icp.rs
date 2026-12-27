use serde::{Deserialize, Serialize};

use crate::{
    currencies::currency::Currency,
    indices::{
        marketindex::{MarketIndex, MarketIndexDetails},
        quotetype::QuoteType,
        rateindex::{RateIndexDetails, SwapConventions},
    },
    rates::{compounding::Compounding, interestrate::RateDefinition},
    time::{
        calendar::Calendar,
        calendars::chile::{Chile, Market},
        daycounter::DayCounter,
        enums::{BusinessDayConvention, Frequency},
        period::Period,
    },
};

use super::macros::rate_index;

rate_index! {
    /// Overnight CLP funding measured by the Índice de Cámara Promedio (ICP).
    ///
    /// The ICP is published on Chilean banking days. The interbank rate of
    /// the previous banking day accrues over all intervening calendar days
    /// on an ACT/360 basis, including weekends and bank holidays.
    ICPIndex {
        market_index: ICP,
        currency: CLP,
        calendar: Calendar::Chile(Chile::new(Market::Banking)),
        fixing_lag: 1,
        day_counter: Actual360,
        compounding: Simple,
        compounding_frequency: Annual,
        frequency: Daily,
        is_in_arrears: true,
        swap_conventions: {
            fixed_day_counter: Actual360,
            fixed_frequency: |_| Frequency::Annual,
            floating_frequency: Annual,
            settlement_days: 2,
        },
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        indices::marketindex::MarketIndex,
        instruments::{
            cashflows::floatingratecoupon::FloatingRateCoupon,
            rates::oisconventions::OvernightCouponConventions,
        },
        time::{calendars::traits::IsCalendar, date::Date, daycounter::DayCounter},
        utils::errors::Result,
    };

    #[test]
    fn icp_observations_skip_bank_closures_but_accrue_calendar_days() -> Result<()> {
        let index = MarketIndex::ICP.rate_index_details()?;
        let calendar = index.calendar();
        assert_eq!(calendar.name(), "Chile(Banking)");
        let basis = index.rate_definition().day_counter();
        assert_eq!(basis, DayCounter::Actual360);
        // Wednesday 30 December precedes the bank holiday, New Year and a weekend.
        let start = Date::new(2026, 12, 30);
        let next = Date::new(2027, 1, 4);
        let end = Date::new(2027, 1, 5);
        let mut coupon = FloatingRateCoupon::new(1.0, 0.0, MarketIndex::ICP, start, end, end)?;
        coupon.set_overnight_conventions(OvernightCouponConventions::default())?;
        assert_eq!(coupon.overnight_fixing_dates(end)?, vec![start, next]);
        assert_eq!(basis.year_fraction(start, next), 5.0 / 360.0);
        Ok(())
    }
}
