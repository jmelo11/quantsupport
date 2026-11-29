//! Shared setup for the native and scripted swap examples.

use std::{cell::RefCell, rc::Rc};

use quantsupport::{
    prelude::{
        BusinessDayConvention, Calendar, CodedEvent, Compounding, ConstructedElementStore,
        Currency, Date, DayCounter, DiscountCurveElement, DiscountTermStructure, EventStream,
        FixingStore, Frequency, GaussianRateModelParameters, Interpolator, LgmModelConfig,
        LgmSimulationConfig, MakeInstrument, MakeSwap, MarketIndex, ParameterSource,
        PricingContext, QSError, QuoteStore, RateDefinition, Recorded, Result, ScriptedProduct,
        ScriptedTrade, Side, SwapTrade,
    },
    time::calendars::nullcalendar::NullCalendar,
};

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

/// Supplies the SOFR discount factors used to discount USD payments and project
/// the floating coupons. The pillar labels identify those inputs in the risk report.
pub fn discount_curve() -> Result<DiscountTermStructure<Recorded>> {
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
            Recorded::from(0.9570),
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
/// The null calendar keeps the native swap's accrual and payment dates aligned
/// with the dates written into the script, including dates that fall on holidays.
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

/// At each quarter's start, the script reads the SOFR forward for that period.
/// At quarter end it pays the fixed coupon less floating interest, using the
/// actual number of accrual days divided by 360.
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

/// Supplies the same USD market to both pricers. The swap starts on the valuation
/// date, so all four floating coupons can be projected from the curve.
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

/// Configures one Gaussian SOFR rate factor. Volatility is an annualized absolute
/// rate volatility. The fixed seed lets separate valuations reuse the same paths.
#[must_use]
pub fn simulation(volatility: f64, n_paths: usize) -> LgmSimulationConfig {
    LgmSimulationConfig {
        model_configs: vec![LgmModelConfig {
            market_index: MarketIndex::SOFR,
            lambda: Some(0.05),
            parameter_source: Some(ParameterSource::Fixed(GaussianRateModelParameters::new(
                volatility,
            ))),
            driver: None,
        }],
        fx_configs: Vec::new(),
        n_paths,
        seed: 42,
    }
}

/// Creates a unit position because each scripted coupon already includes the
/// USD 10 million principal. Changing the side reverses all four payments.
///
/// # Errors
/// Propagates script parsing, indexing and position errors.
pub fn scripted_swap(side: Side) -> Result<ScriptedTrade> {
    ScriptedTrade::new(
        ScriptedProduct::new(
            "scripted swap",
            scripted_swap_events()?,
            reference_date(),
            Currency::USD,
            MarketIndex::SOFR,
        )?,
        reference_date(),
        1.0,
        side,
    )
}
