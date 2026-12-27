//! Script the coupon resets, partial repayment and issuer call of an amortizing bond.
//! With zero short-rate volatility the future resets are known at the call date.

use quantsupport::prelude::*;

const FACE: f64 = 100.0;

fn reference_date() -> Date {
    Date::new(2025, 1, 1)
}

/// Use a flat 3% continuously compounded SOFR curve.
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

/// The first payment amortizes 20 of the original 100 principal. The issuer
/// can redeem the outstanding 80 at 70% after the 2027 coupon, for 56.
/// With deterministic rates the 2029 forward coupon is known at the call date.
/// RateIndex annualizes the simple forward using the model's Actual/365
/// convention. Convert it to Actual/360 before applying the SOFR spread and cap.
fn scripted_events() -> Result<EventStream> {
    EventStream::try_from(vec![
        CodedEvent::new(
            Date::new(2025, 1, 1),
            r#"
                bond = 0;
                alive = 1;
                act365_to_act360 = 360.0 / 365.0;
                bond pays 4.0 on "2026-01-01";
                bond pays 20.0 on "2026-01-01";
            "#
            .into(),
        ),
        CodedEvent::new(
            Date::new(2026, 1, 1),
            r#"
                accrual_2027 = cvg("2026-01-01", "2027-01-01", "Actual360");
                rate_2027 = max(min(RateIndex("SOFR", "2026-01-01", "2027-01-01") * act365_to_act360 + 0.005, 0.06), 0.0);
                bond pays 80.0 * rate_2027 * accrual_2027 on "2027-01-01";
            "#
            .into(),
        ),
        CodedEvent::new(
            Date::new(2027, 1, 1),
            r#"
                accrual_2028 = cvg("2027-01-01", "2028-01-01", "Actual360");
                accrual_2029 = cvg("2028-01-01", "2029-01-01", "Actual360");
                rate_2028 = max(min(RateIndex("SOFR", "2027-01-01", "2028-01-01") * act365_to_act360 + 0.005, 0.06), 0.0);
                forward_2029 = max(min(RateIndex("SOFR", "2028-01-01", "2029-01-01") * act365_to_act360 + 0.005, 0.06), 0.0);
                coupon_2028 = 80.0 * rate_2028 * accrual_2028;
                projected_coupon_2029 = 80.0 * forward_2029 * accrual_2029;
                continuation = coupon_2028 * DF("2028-01-01") + (projected_coupon_2029 + 80.0) * DF("2029-01-01");
                if continuation > 56.0 {
                    bond pays 56.0;
                    alive = 0;
                } else {
                    bond pays coupon_2028 on "2028-01-01";
                }
            "#
            .into(),
        ),
        CodedEvent::new(
            Date::new(2028, 1, 1),
            r#"
                if alive > 0.5 {
                    accrual_2029 = cvg("2028-01-01", "2029-01-01", "Actual360");
                    reset_2029 = max(min(RateIndex("SOFR", "2028-01-01", "2029-01-01") * act365_to_act360 + 0.005, 0.06), 0.0);
                    bond pays 80.0 * reset_2029 * accrual_2029 + 80.0 on "2029-01-01";
                }
            "#
            .into(),
        ),
    ])
}

fn scripted_value() -> Result<f64> {
    let _scope = RecordingScope::new();

    let mut scripted_curve = curve();
    Recording::start();
    scripted_curve.register_pillars();
    let rate_model = LGMRateModel::new(Recorded::scalar(0.05), Recorded::zero(), &scripted_curve);
    let mut model = LGMMarketModel::new(
        Currency::USD,
        MarketIndex::SOFR,
        reference_date(),
        DayCounter::Actual365,
    )
    .with_n_paths(1)
    .with_seed(42);
    model.add_curve_model(MarketIndex::SOFR, rate_model);
    let scripted = ScriptEngine::new(
        scripted_events()?,
        reference_date(),
        Currency::USD,
        MarketIndex::SOFR,
    )?
    .evaluate(&mut model, Some("bond"))?
    .get("bond")
    .copied()
    .ok_or_else(|| QSError::ValueNotSetErr("scripted bond value".into()))?;
    Recording::stop();

    Ok(scripted)
}

fn main() -> Result<()> {
    let value = scripted_value()?;
    println!("Callable stepped-coupon bond PV: USD {value:.6} per USD {FACE:.0} face");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use scripting_examples::test_support::checked_difference;
    use std::{cell::RefCell, rc::Rc};

    /// Builds the ordinary trade used to compare scripted and native valuations.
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
                CashflowType::fixed(0.04, DayCounter::Actual365),
                CashflowType::floating(MarketIndex::SOFR, 0.005, Some(0.0), Some(0.06))?,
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
                // With zero volatility there is one state per date. A daily grid
                // puts the call and coupon dates on exact nodes, including leap years.
                time_grid: TimeGridConfiguration::new(365, 4096, DayCounter::Actual365),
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

    fn native_value() -> Result<f64> {
        let mut pricer = TreeBasedBondPricer::new();
        pricer.set_discount_policy(Box::new(
            FixedIncomeDiscountPolicy::new(false)
                .with_discount_curve_index(Currency::USD, MarketIndex::SOFR),
        ));
        pricer
            .evaluate(&native_trade()?, &[Request::Value], &native_context())?
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("native bond value".into()))
    }

    #[test]
    fn deterministic_exercise_pays_the_coupon_before_redemption() -> Result<()> {
        // The first two accruals are 365 days. The floating fixing lies
        // inside the floor and cap. The issuer redeems at 70% of USD 80.
        let first_payment = 4.0 + 20.0;
        let second_coupon = 80.0 * (0.03_f64.exp_m1() + 0.005 * 365.0 / 360.0);
        let redemption = 0.70 * 80.0;
        let expected =
            first_payment * (-0.03_f64).exp() + (second_coupon + redemption) * (-0.06_f64).exp();
        let native = native_value()?;
        let scripted = scripted_value()?;
        checked_difference("Tree bond PV", expected, native, 1e-8)?;
        checked_difference("Scripted bond PV", expected, scripted, 1e-8)?;
        checked_difference("Callable bond PV", native, scripted, 1e-8)?;
        Ok(())
    }
}
