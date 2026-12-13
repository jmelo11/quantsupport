//! Cross-checks a callable stepped-coupon bond against its equivalent script.
//!
//! The Hull-White/LGM volatility is zero so the exercise decision is
//! deterministic. This isolates contractual schedule and call-ordering logic
//! from Monte Carlo sampling error.

use std::{cell::RefCell, rc::Rc};

use quantsupport::prelude::{
    BondPricingAnchor, CallScheduleEntry, CashflowType, CodedEvent, Compounding,
    ConstructedElementStore, Currency, Date, DayCounter, DiscountCurveElement, Evaluator,
    EventStream, FixedIncomeDiscountPolicy, FixingStore, FlatForwardTermStructure, Frequency,
    GaussianRateModelParameters, InstrumentType, MakeInstrument, MakeSteppedCouponBond,
    MarketIndex, ModelConfiguration, ParameterSource, Pricer, PricerConfiguration,
    PricerImplementation, PricingContext, PricingModelConfiguration, QSError, QuoteStore,
    RateDefinition, Recorded, Request, Result, ScriptedProduct, ScriptedProductPricer,
    ScriptedTrade, Side, SteppedCouponBondTrade, TimeGridConfiguration, TreeBasedBondPricer,
};
use scripting_examples::simulation;

const FACE: f64 = 100.0;

fn reference_date() -> Date {
    Date::new(2025, 1, 1)
}

/// Builds a labelled flat discount curve for the benchmark market.
fn curve() -> FlatForwardTermStructure<Recorded> {
    FlatForwardTermStructure::new(
        reference_date(),
        Recorded::from(0.03),
        RateDefinition::new(
            DayCounter::Actual365,
            Compounding::Continuous,
            Frequency::Annual,
        ),
    )
    .with_pillar_label("SOFR.flat".into())
}

/// Builds the bond held by the investor. It starts with USD 100 of principal,
/// pays a fixed first coupon, then pays capped and floored floating coupons.
fn native_trade() -> Result<SteppedCouponBondTrade<Recorded>> {
    let instrument = MakeSteppedCouponBond::<Recorded>::default()
        .with_identifier("SCRIPT-CHECK-STEP-CALL".into())
        .with_start_date(reference_date())
        .with_maturity_date(Date::new(2029, 1, 1))
        .with_notional(FACE)
        .with_units(100.0)
        .with_currency(Currency::USD)
        .with_payment_frequency(Frequency::Annual)
        .with_coupons(vec![
            CashflowType::fixed(0.04),
            CashflowType::floating(MarketIndex::SOFR, 0.005, Some(0.0), Some(0.06)),
        ])
        .with_notional_percentages(vec![1.0, 0.8])
        .with_call_schedule(vec![CallScheduleEntry::new(Date::new(2027, 1, 1), 70.0)])
        .build()?;
    Ok(SteppedCouponBondTrade::new(
        instrument,
        reference_date(),
        FACE,
        Side::LongReceive,
        BondPricingAnchor::OAS(0.0),
    ))
}

fn native_context() -> PricingContext {
    let mut elements = ConstructedElementStore::default();
    elements.discount_curves_mut().insert(
        MarketIndex::SOFR,
        DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(curve()))),
    );
    let configuration = PricerConfiguration::new(
        InstrumentType::SteppedCouponBond,
        PricerImplementation::TreeBased {
            time_grid: TimeGridConfiguration::new(96, 4096, DayCounter::Actual365),
        },
        vec![PricingModelConfiguration::new(
            MarketIndex::SOFR,
            ModelConfiguration::HullWhite {
                alpha: 0.05,
                parameter_source: ParameterSource::Fixed(GaussianRateModelParameters::new(0.0)),
            },
        )],
    );
    PricingContext::new()
        .with_quote_store(QuoteStore::new(reference_date()))
        .with_fixing_store(FixingStore::default())
        .with_constructed_elements(elements)
        .with_pricer_configurations(vec![configuration])
        .with_base_currency(Currency::USD)
        .with_base_index(MarketIndex::SOFR)
}

/// Expresses the same contract as dated decisions and payments.
fn scripted_events() -> std::result::Result<EventStream, QSError> {
    EventStream::try_from(vec![
        // The first payment date brings USD 4 of interest and USD 20 of principal.
        // That leaves USD 80 outstanding for all subsequent coupons.
        CodedEvent::new(
            Date::new(2025, 1, 1),
            r#"
                bond = 0;
                alive = 1;
                bond pays 4.0 on "2026-01-01";
                bond pays 20.0 on "2026-01-01";
            "#
            .into(),
        ),
        // Set the next coupon to SOFR plus 50 basis points, floored at zero and
        // capped at 6%. This coupon is due even if the issuer calls on its payment date.
        CodedEvent::new(
            Date::new(2026, 1, 1),
            r#"
                a2 = cvg("2026-01-01", "2027-01-01", "Actual360");
                r2 = max(min(RateIndex("SOFR", "2026-01-01", "2027-01-01") + 0.005, 0.06), 0.0);
                bond pays 80.0 * r2 * a2 on "2027-01-01";
            "#
            .into(),
        ),
        // On the call date, compare the discounted remaining payments with the
        // cost of redemption. A call price of 70 per 100 on USD 80 outstanding
        // costs USD 56. The coupon due today is already scheduled.
        CodedEvent::new(
            Date::new(2027, 1, 1),
            r#"
                a3 = cvg("2027-01-01", "2028-01-01", "Actual360");
                a4 = cvg("2028-01-01", "2029-01-01", "Actual360");
                r3 = max(min(RateIndex("SOFR", "2027-01-01", "2028-01-01") + 0.005, 0.06), 0.0);
                r4 = max(min(RateIndex("SOFR", "2028-01-01", "2029-01-01") + 0.005, 0.06), 0.0);
                c3 = 80.0 * r3 * a3;
                c4 = 80.0 * r4 * a4;
                continuation = c3 * Df("2028-01-01") + (c4 + 80.0) * Df("2029-01-01");
                if continuation > 56.0 {
                    bond pays 56.0;
                    alive = 0;
                } else {
                    bond pays c3 on "2028-01-01";
                }
            "#
            .into(),
        ),
        // Only a surviving bond pays the final floating coupon and returns the USD 80.
        CodedEvent::new(
            Date::new(2028, 1, 1),
            r#"
                if alive > 0.5 {
                    a4_due = cvg("2028-01-01", "2029-01-01", "Actual360");
                    r4_due = max(min(RateIndex("SOFR", "2028-01-01", "2029-01-01") + 0.005, 0.06), 0.0);
                    bond pays 80.0 * r4_due * a4_due + 80.0 on "2029-01-01";
                }
            "#
            .into(),
        ),
    ])
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut pricer = TreeBasedBondPricer::new();
    pricer.set_discount_policy(Box::new(
        FixedIncomeDiscountPolicy::new(false)
            .with_discount_curve_index(Currency::USD, MarketIndex::SOFR),
    ));
    let context = native_context();
    let mut evaluator = Evaluator::default();
    // The native tree applies the issuer's call during backward valuation. At
    // zero volatility the script can price continuation directly on a single path.
    evaluator.register(pricer);
    evaluator.register(ScriptedProductPricer::new(simulation(0.0, 1)));
    let native = evaluator
        .evaluate(&native_trade()?, &[Request::Value], &context)?
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("native bond value".into()))?;
    let product = ScriptedProduct::new(
        "callable bond",
        scripted_events()?,
        reference_date(),
        Currency::USD,
        MarketIndex::SOFR,
    )?;
    let trade = ScriptedTrade::new(product, reference_date(), 1.0, Side::LongReceive)?;
    let scripted = evaluator
        .evaluate(&trade, &[Request::Value], &context)?
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("scripted bond value".into()))?;

    let difference = (native - scripted).abs();
    println!("Native tree PV:  {native:.10}");
    println!("Scripted PV:     {scripted:.10}");
    println!("Absolute error:  {difference:.3e}");
    const TOLERANCE: f64 = 5.0e-2;
    if difference > TOLERANCE {
        return Err(format!(
            "native and scripted stepped-bond PVs differ by {difference}, tolerance is {TOLERANCE}"
        )
        .into());
    }
    Ok(())
}
