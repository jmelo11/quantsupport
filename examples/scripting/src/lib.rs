//! Shared setup for the native and scripted swap examples.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use quantsupport::{prelude::*, time::calendars::nullcalendar::NullCalendar};

/// Principal shared by the native swap and the scripted payments.
pub const NOTIONAL: f64 = 10_000_000.0;
/// Annual fixed coupon shared by both representations.
pub const FIXED_RATE: f64 = 0.035;

/// Returns the common valuation and swap start date.
#[must_use]
pub fn reference_date() -> Date {
    Date::new(2025, 1, 1)
}

/// Returns the final payment date for both representations.
#[must_use]
pub fn maturity_date() -> Date {
    Date::new(2026, 1, 1)
}

/// Returns the four unadjusted quarterly accrual intervals used by the script.
#[must_use]
pub fn accrual_periods() -> [(Date, Date); 4] {
    [
        (Date::new(2025, 1, 1), Date::new(2025, 4, 1)),
        (Date::new(2025, 4, 1), Date::new(2025, 7, 1)),
        (Date::new(2025, 7, 1), Date::new(2025, 10, 1)),
        (Date::new(2025, 10, 1), Date::new(2026, 1, 1)),
    ]
}

/// Curve shared by both valuation routes.
pub fn discount_curve() -> Result<DiscountTermStructure<Recorded>> {
    discount_curve_with_terminal_factor(0.9570)
}

/// Varies only the final discount for an independent XVA risk check.
///
/// # Errors
/// Returns any invalid curve layout or pillar label error.
pub fn discount_curve_with_terminal_factor(
    terminal_discount: f64,
) -> Result<DiscountTermStructure<Recorded>> {
    DiscountTermStructure::<Recorded>::new(
        vec![
            reference_date(),
            Date::new(2025, 4, 1),
            Date::new(2025, 7, 1),
            Date::new(2025, 10, 1),
            maturity_date(),
        ],
        vec![
            Recorded::one(),
            Recorded::from(0.9900),
            Recorded::from(0.9795),
            Recorded::from(0.9685),
            Recorded::from(terminal_discount),
        ],
        DayCounter::Actual360,
        Interpolator::LogLinear,
        true,
    )?
    .with_pillar_labels(vec![
        "SOFR.0M".to_string(),
        "SOFR.3M".to_string(),
        "SOFR.6M".to_string(),
        "SOFR.9M".to_string(),
        "SOFR.12M".to_string(),
    ])
}

/// Builds the native receive-fixed, pay-SOFR swap on the script's schedule.
///
/// The comparison deliberately uses unadjusted dates in both representations.
/// Index-default holiday adjustments would change the native contract and its
/// exposure timeline relative to the explicit dates in the script.
pub fn native_swap() -> Result<SwapTrade<f64>> {
    let rate_definition = RateDefinition::new(
        DayCounter::Actual360,
        Compounding::Simple,
        Frequency::Annual,
    );
    let swap = MakeSwap::<f64>::default()
        .with_identifier("USD_SOFR_SWAP".to_string())
        .with_start_date(reference_date())
        .with_maturity_date(maturity_date())
        .with_fixed_rate(FIXED_RATE)
        .with_notional(NOTIONAL)
        .with_rate_definition(rate_definition)
        .with_currency(Currency::USD)
        .with_market_index(MarketIndex::SOFR)
        .with_side(Side::LongReceive)
        .with_fixed_leg_frequency(Frequency::Quarterly)
        .with_floating_leg_frequency(Frequency::Quarterly)
        .with_floating_day_counter(DayCounter::Actual360)
        .with_calendar(Calendar::NullCalendar(NullCalendar::new()))
        .with_business_day_convention(BusinessDayConvention::Unadjusted)
        .build()?;

    Ok(SwapTrade::new(
        swap,
        reference_date(),
        NOTIONAL,
        Side::LongReceive,
    ))
}

/// The same swap expressed as four scripted net coupon payments.
pub fn scripted_swap_events() -> std::result::Result<EventStream, QSError> {
    let events: Vec<CodedEvent> = accrual_periods()
        .into_iter()
        .enumerate()
        .map(|(period, (start, end))| {
            let initialization = if period == 0 {
                format!("swap = 0; fixed_rate = {FIXED_RATE};")
            } else {
                String::new()
            };
            let source = format!(
                r#"
                {initialization}
                accrual = cvg("{start}", "{end}", "Actual360");
                floating_rate = RateIndex("SOFR", "{start}", "{end}");
                swap pays {NOTIONAL} * (fixed_rate - floating_rate) * accrual on "{end}";
                "#
            );
            CodedEvent::new(start, source)
        })
        .collect();

    EventStream::try_from(events)
}

/// Supplies the shared discount curve and empty fixing store to the native pricer.
#[must_use]
pub fn pricing_context(curve: &DiscountTermStructure<Recorded>) -> PricingContext {
    let mut elements = ConstructedElementStore::default();
    elements.discount_curves_mut().insert(
        MarketIndex::SOFR,
        DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(curve.clone()))),
    );

    PricingContext::new()
        .with_quote_store(QuoteStore::new(reference_date()))
        .with_fixing_store(FixingStore::default())
        .with_constructed_elements(elements)
        .with_base_currency(Currency::USD)
        .with_base_index(MarketIndex::SOFR)
}

/// Check an absolute tolerance in the same units as the reported values.
///
/// # Errors
/// Returns an error for a nonfinite value, an invalid tolerance or a discrepancy
/// above the tolerance. A NaN must never pass a numerical comparison.
pub fn checked_difference(
    label: &str,
    expected: f64,
    observed: f64,
    tolerance: f64,
) -> Result<f64> {
    let difference = (expected - observed).abs();
    if !difference.is_finite()
        || !tolerance.is_finite()
        || tolerance < 0.0
        || difference > tolerance
    {
        return Err(QSError::InvalidValueErr(format!(
            "{label} expected {expected}, observed {observed}, absolute tolerance {tolerance}"
        )));
    }
    Ok(difference)
}

/// Match risks by label before comparing their values in USD per unit change.
///
/// # Errors
/// Returns an error when a risk is missing or the values disagree.
pub fn compare_sensitivities(
    native: &BTreeMap<String, f64>,
    scripted: &BTreeMap<String, f64>,
    tolerance: f64,
) -> Result<()> {
    if native.is_empty() || native.keys().ne(scripted.keys()) {
        return Err(QSError::InvalidValueErr(
            "Missing or mismatched risk factors".into(),
        ));
    }
    println!(
        "  {:<24} {:>18} {:>18} {:>12}",
        "Risk factor", "Native", "Scripted", "Abs. error"
    );
    for (label, &native_value) in native {
        let scripted_value = scripted[label];
        let error = checked_difference(label, native_value, scripted_value, tolerance)?;
        println!("  {label:<24} {native_value:>18.8} {scripted_value:>18.8} {error:>12.3e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_accepts_the_tolerance_boundary_and_rejects_nonfinite_values() {
        assert_eq!(checked_difference("PV", 1.0, 1.5, 0.5).ok(), Some(0.5));
        assert!(checked_difference("PV", 1.0, 1.6, 0.5).is_err());
        assert!(checked_difference("PV", f64::NAN, 1.0, 0.5).is_err());
        assert!(checked_difference("PV", 1.0, f64::INFINITY, 0.5).is_err());
    }

    #[test]
    fn equal_risk_amounts_on_different_pillars_are_not_equivalent() {
        let native = BTreeMap::from([("SOFR.3M".into(), 1.0)]);
        let scripted = BTreeMap::from([("SOFR.6M".into(), 1.0)]);
        assert!(compare_sensitivities(&native, &scripted, 0.0).is_err());
    }
}
