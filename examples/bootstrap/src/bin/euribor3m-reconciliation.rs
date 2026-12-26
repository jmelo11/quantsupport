//! Project quarterly EURIBOR 3M coupons under €STR discounting.

use quantsupport::prelude::*;

const TENORS: [&str; 4] = ["3M", "6M", "9M", "1Y"];
const PAR_RATES: [f64; 4] = [0.02598, 0.02781542, 0.029203, 0.0302858];

fn main() -> Result<()> {
    // Use an illustrative one-day settlement lag for both swap families.
    let reference = Date::new(2026, 10, 1);
    let settlement_days = 1;
    let element = build_euribor_curve(
        reference,
        settlement_days,
        Frequency::Annual,
        DayCounter::Thirty360,
        MarketIndex::ESTR,
    )?;
    let projection = element.curve();
    let index = MarketIndex::EURIBOR3m.rate_index_details()?;
    let calendar = index.calendar();
    let rate = index.rate_definition();
    let spot = calendar.advance(
        reference,
        Period::new(settlement_days, TimeUnit::Days),
        Some(BusinessDayConvention::Following),
        false,
    )?;

    // Express the projection factors relative to spot. The €STR curve is used
    // to discount the swap payments when bootstrapping this projection curve.
    let spot_factor = projection.discount_factor(spot)?.value();
    println!("EURIBOR 3M on {reference} | €STR discounting | spot {spot}");
    println!("Start        End          Factor from spot    3M forward (ACT/360)");
    let mut start = spot;
    for tenor in TENORS {
        let end = calendar.advance(
            spot,
            tenor.parse::<Period>()?,
            Some(BusinessDayConvention::ModifiedFollowing),
            false,
        )?;
        let factor = projection.discount_factor(end)?.value() / spot_factor;
        // The projection curve and index both use ACT/360.
        let forward = projection.forward_rate(start, end, rate.compounding(), rate.frequency())?;
        println!(
            "{start}   {end}   {factor:>16.9}   {:>18.5}%",
            100.0 * forward.value()
        );
        start = end;
    }
    Ok(())
}

fn estr_quotes(quotes: &mut QuoteStore, lag: i32) -> Result<Vec<String>> {
    let mut estr_ids = Vec::new();
    for (tenor, rate) in [
        ("1W", 0.02453),
        ("2W", 0.02451),
        ("1M", 0.02462),
        ("3M", 0.02499),
        ("6M", 0.02620),
        ("9M", 0.02741),
        ("1Y", 0.02839),
    ] {
        let identifier = format!("OIS_EUR_ESTR_{tenor}___{lag}_0");
        quotes.add_quote(Quote::new(identifier.parse()?, QuoteLevels::with_mid(rate)));
        estr_ids.push(identifier);
    }
    Ok(estr_ids)
}

fn euribor_quotes(
    quotes: &mut QuoteStore,
    lag: i32,
    fixed_frequency: Frequency,
    fixed_day_counter: DayCounter,
) -> Result<Vec<String>> {
    let mut euribor_ids = Vec::new();
    // The first frequency applies to the fixed leg. The floating leg pays quarterly.
    for (tenor, rate) in TENORS.into_iter().zip(PAR_RATES) {
        let identifier = format!(
            "Swap_EUR_EURIBOR3m_{tenor}_{fixed_frequency:?}_Quarterly_{lag}_{fixed_day_counter:?}"
        );
        quotes.add_quote(Quote::new(identifier.parse()?, QuoteLevels::with_mid(rate)));
        euribor_ids.push(identifier);
    }
    Ok(euribor_ids)
}

fn curve_spec(index: MarketIndex, identifiers: Vec<String>) -> CurveConfiguration {
    CurveConfiguration::new(
        index,
        DayCounter::Actual360,
        Interpolator::LogLinear,
        true,
        identifiers,
    )
}

fn build_euribor_curve(
    reference: Date,
    settlement_days: i32,
    fixed_frequency: Frequency,
    fixed_day_counter: DayCounter,
    discount_index: MarketIndex,
) -> Result<DiscountCurveElement> {
    let mut quotes = QuoteStore::new(reference);
    let euribor_ids = euribor_quotes(
        &mut quotes,
        settlement_days,
        fixed_frequency,
        fixed_day_counter,
    )?;
    let mut specs = vec![curve_spec(MarketIndex::EURIBOR3m, euribor_ids)];
    if discount_index == MarketIndex::ESTR {
        let estr_ids = estr_quotes(&mut quotes, settlement_days)?;
        specs.push(curve_spec(MarketIndex::ESTR, estr_ids));
    }
    let policy = BootstrapDiscountPolicy::new(discount_index, Currency::EUR);
    MultiCurveBootstrapper::new(specs, policy)
        .bootstrap(&quotes, Level::Mid)?
        .remove(&MarketIndex::EURIBOR3m)
        .ok_or_else(|| QSError::NotFoundErr("EURIBOR 3M curve".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maturities() -> [Date; 4] {
        [
            Date::new(2027, 1, 4),
            Date::new(2027, 4, 2),
            Date::new(2027, 7, 2),
            Date::new(2027, 10, 4),
        ]
    }

    // Keep a common base date even when the settlement lag moves the effective date.
    fn normalized_factors(element: &DiscountCurveElement) -> Result<[f64; 4]> {
        let curve = element.curve();
        let base = curve.discount_factor(Date::new(2026, 10, 2))?.value();
        let mut factors = [0.0; 4];
        for (factor, date) in factors.iter_mut().zip(maturities()) {
            *factor = curve.discount_factor(date)?.value() / base;
            assert!(
                factor.is_finite() && *factor > 0.0,
                "Invalid projection factor at {date}"
            );
        }
        Ok(factors)
    }

    #[test]
    fn common_effective_date_preserves_projection_factors() -> Result<()> {
        let spot = Date::new(2026, 10, 2);
        let previous_day = Date::new(2026, 10, 1);
        let annual = |reference, lag| {
            build_euribor_curve(
                reference,
                lag,
                Frequency::Annual,
                DayCounter::Actual360,
                MarketIndex::ESTR,
            )
        };
        let same_day = normalized_factors(&annual(spot, 0)?)?;
        let next_day = normalized_factors(&annual(previous_day, 1)?)?;
        for ((expected, actual), date) in same_day.into_iter().zip(next_day).zip(maturities()) {
            assert!(
                (actual - expected).abs() <= 1e-10,
                "Spot normalization at {date}: {actual} vs {expected}"
            );
        }
        Ok(())
    }

    #[test]
    fn projection_factors_are_positive_across_swap_conventions() -> Result<()> {
        use DayCounter::{Actual360, Thirty360};
        use Frequency::{Annual, Semiannual};
        use MarketIndex::{EURIBOR3m, ESTR};

        let spot = Date::new(2026, 10, 2);
        let previous_day = Date::new(2026, 10, 1);
        for (reference, lag, frequency, day_counter, discount_index) in [
            (spot, 0, Annual, Thirty360, ESTR),
            (spot, 0, Semiannual, Actual360, ESTR),
            (previous_day, 1, Semiannual, Actual360, ESTR),
            (previous_day, 2, Semiannual, Actual360, ESTR),
            (previous_day, 2, Annual, Actual360, ESTR),
            (spot, 0, Annual, Actual360, EURIBOR3m),
        ] {
            let curve =
                build_euribor_curve(reference, lag, frequency, day_counter, discount_index)?;
            normalized_factors(&curve)?;
        }
        Ok(())
    }
}
