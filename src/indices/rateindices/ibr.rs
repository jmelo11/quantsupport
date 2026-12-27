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
        calendars::colombia::Colombia,
        daycounter::DayCounter,
        enums::{BusinessDayConvention, Frequency, TimeUnit},
        period::Period,
    },
};

use super::macros::rate_index;

/// Regular swaps use a single fixed coupon through 18 months, then quarterly.
/// Overnight swaps take both frequencies from their own OIS conventions.
const fn ibr_fixed_frequency(tenor: Period) -> Frequency {
    let months = match tenor.units() {
        TimeUnit::Days => tenor.length() / 30,
        TimeUnit::Weeks => tenor.length() * 7 / 30,
        TimeUnit::Months => tenor.length(),
        TimeUnit::Years => tenor.length() * 12,
    };
    if months <= 18 {
        Frequency::Once
    } else {
        Frequency::Quarterly
    }
}

rate_index! {
    /// Details for the overnight IBR (Indicador Bancario de Referencia, COP) index.
    ///
    /// IBR overnight swaps compound daily fixings in arrears on the Colombian
    /// (BVC) business-day calendar.
    IBRIndex {
        market_index: IBR,
        currency: COP,
        calendar: Calendar::Colombia(Colombia::default()),
        fixing_lag: 0,
        day_counter: Actual360,
        compounding: Simple,
        compounding_frequency: Annual,
        frequency: Daily,
        is_in_arrears: true,
        swap_conventions: {
            fixed_day_counter: Actual360,
            fixed_frequency: ibr_fixed_frequency,
            floating_frequency: Quarterly,
            settlement_days: 2,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ibr_fixed_frequency_is_bullet_up_to_eighteen_months() {
        assert_eq!(
            ibr_fixed_frequency(Period::new(18, TimeUnit::Months)),
            Frequency::Once
        );
        assert_eq!(
            ibr_fixed_frequency(Period::new(1, TimeUnit::Years)),
            Frequency::Once
        );
        assert_eq!(
            ibr_fixed_frequency(Period::new(2, TimeUnit::Years)),
            Frequency::Quarterly
        );
    }

    #[test]
    fn regular_and_overnight_ibr_use_their_own_schedules() -> crate::utils::errors::Result<()> {
        use crate::{
            core::makeinstrument::MakeInstrument,
            instruments::{
                cashflows::cashflowtype::CashflowType,
                rates::{makeovernightindexswap::MakeOvernightIndexSwap, makeswap::MakeSwap},
            },
            quotes::quote::QuoteDetails,
            time::date::Date,
        };
        let reference = Date::new(2026, 1, 13);
        for (months, fixed_count, floating_count) in [(18, 1, 6), (24, 8, 8)] {
            let tenor = Period::new(months, TimeUnit::Months);
            let swap = MakeSwap::<f64>::default()
                .with_identifier("COP_IBR".into())
                .with_start_date(reference)
                .with_maturity_date(reference + tenor)
                .with_fixed_rate(0.05)
                .with_notional(1.0)
                .with_market_index(MarketIndex::IBR)
                .with_currency(Currency::COP)
                .build()?;
            let fixed = swap
                .fixed_leg()
                .cashflows()
                .iter()
                .filter(|flow| matches!(flow, CashflowType::FixedRateCoupon(_)))
                .count();
            let floating = swap
                .floating_leg()
                .cashflows()
                .iter()
                .filter(|flow| matches!(flow, CashflowType::FloatingRateCoupon(_)))
                .count();
            assert_eq!((fixed, floating), (fixed_count, floating_count));
            let overnight =
                MakeOvernightIndexSwap::<f64>::new(MarketIndex::IBR, reference, tenor, 0.05)
                    .build()?;
            assert_eq!(overnight.fixed_leg().cashflows().len(), 2);
            assert_eq!(overnight.floating_leg().cashflows().len(), 2);
        }

        let quote: QuoteDetails = "OIS_COP_IBR_2Y_Quarterly_Quarterly".parse()?;
        let quarterly = MakeOvernightIndexSwap::<f64>::new(
            MarketIndex::IBR,
            reference,
            Period::new(2, TimeUnit::Years),
            0.05,
        )
        .with_conventions(quote.ois_conventions()?)
        .build()?;
        assert_eq!(quarterly.fixed_leg().cashflows().len(), 8);
        assert_eq!(quarterly.floating_leg().cashflows().len(), 8);
        assert!(quarterly.floating_leg().cashflows().iter().all(|flow| {
            matches!(flow, CashflowType::FloatingRateCoupon(coupon) if coupon.overnight_conventions().is_some())
        }));
        Ok(())
    }

    #[test]
    fn ibr_is_a_cop_rate_index() -> crate::utils::errors::Result<()> {
        let index = MarketIndex::IBR;
        assert_eq!(index.to_string(), "IBR");
        assert_eq!("ibr".parse::<MarketIndex>()?, index);
        let details = index.rate_index_details()?;
        assert_eq!(details.market_index(), MarketIndex::IBR);
        assert_eq!(
            details
                .swap_conventions(Period::new(5, TimeUnit::Years))
                .fixed_frequency(),
            Frequency::Quarterly
        );
        assert_eq!(details.calendar(), Calendar::Colombia(Colombia::default()));
        Ok(())
    }
}
