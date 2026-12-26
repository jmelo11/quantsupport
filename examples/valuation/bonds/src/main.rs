//! Prices a callable stepped-coupon bond with both numerical engines.

use std::{cell::RefCell, rc::Rc};

use quantsupport::prelude::*;

const FACE: f64 = 1_000_000.0;
const OAS: f64 = 0.0075;

/// Returns the valuation/origination date used by the bond and flat market curve.
fn reference_date() -> Date {
    Date::new(2025, 1, 1)
}

/// Constructs the amortizing fixed-to-floating callable bond with an OAS anchor.
///
/// # Errors
/// Propagates schedule or contractual coupon/principal validation errors.
fn trade() -> Result<SteppedCouponBondTrade<Recorded>> {
    let instrument = MakeSteppedCouponBond::<Recorded>::default()
        .with_identifier("USD-STEP-CALL-2031".into())
        .with_start_date(reference_date())
        .with_maturity_date(Date::new(2031, 1, 1))
        .with_notional(FACE)
        .with_units(100.0)
        .with_currency(Currency::USD)
        .with_payment_frequency(Frequency::Semiannual)
        // Entries are positional. The floating definition repeats from the
        // second generated coupon period through maturity.
        .with_coupons(vec![
            CashflowType::fixed(0.045),
            CashflowType::floating(MarketIndex::SOFR, 0.006, Some(0.0), Some(0.06)),
        ])
        // Original principal is outstanding in period one, then 90%, then
        // 75%; the final 75% repeats through maturity.
        .with_notional_percentages(vec![1.0, 0.90, 0.75])
        .with_call_schedule(vec![
            CallScheduleEntry::window(Date::new(2028, 1, 1), Date::new(2028, 6, 30), 101.0),
            CallScheduleEntry::window(Date::new(2029, 1, 1), Date::new(2030, 12, 31), 100.0),
        ])
        .build()?;
    Ok(SteppedCouponBondTrade::new(
        instrument,
        reference_date(),
        FACE,
        Side::LongReceive,
        BondPricingAnchor::OAS(OAS),
    ))
}

/// Supplies a flat 3% SOFR curve and fixed Hull-White parameters for the chosen engine.
fn context(pricer: PricerImplementation) -> PricingContext {
    let rate_definition = RateDefinition::new(
        DayCounter::Actual365,
        Compounding::Continuous,
        Frequency::Annual,
    );
    let curve =
        FlatForwardTermStructure::new(reference_date(), Recorded::from(0.03), rate_definition)
            .with_pillar_label("SOFR.flat".into());
    let mut elements = ConstructedElementStore::default();
    elements.discount_curves_mut().insert(
        MarketIndex::SOFR,
        DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(curve))),
    );
    let configuration = PricerConfiguration::new(
        InstrumentType::SteppedCouponBond,
        pricer,
        vec![PricingModelConfiguration::new(
            MarketIndex::SOFR,
            ModelConfiguration::HullWhite {
                alpha: 0.05,
                parameter_source: ParameterSource::Fixed(GaussianRateModelParameters::new(0.01)),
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

/// Both engines use a supplied OAS. Check the reported spread before comparing PVs.
fn report_engine(name: &str, results: &EvaluationResults) -> Result<f64> {
    let value = results
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr(format!("{name} bond value")))?;
    let spread = results
        .oas()
        .ok_or_else(|| QSError::ValueNotSetErr(format!("{name} OAS")))?;
    if !spread.is_finite() || (spread - OAS).abs() > 1e-12 {
        return Err(QSError::InvalidValueErr(format!(
            "{name} OAS {spread} differs from {OAS}"
        )));
    }
    println!("{name}: PV {value:.8} USD, OAS {:.2} bp", spread * 10_000.0);
    let risk = results
        .sensitivities()
        .ok_or_else(|| QSError::ValueNotSetErr(format!("{name} sensitivities")))?;
    for (pillar, derivative) in risk.instrument_keys().iter().zip(risk.exposure()) {
        println!("  {pillar}: dV/dq {derivative:.4} USD per quote unit");
    }
    Ok(value)
}

/// Keep the reference grid unless a smaller calculation is requested explicitly.
fn grid_dimensions(arguments: &[String]) -> Result<(usize, usize)> {
    match arguments {
        [] => Ok((96, 512)),
        [option] if option == "--quick" => Ok((12, 128)),
        [option] if option == "--intermediate" => Ok((24, 256)),
        _ => Err(QSError::InvalidValueErr(
            "Usage: valuation-bonds [--quick | --intermediate]".into(),
        )),
    }
}

/// Compares tree and Fourier bond values, OAS, and sensitivities on a shared market.
///
/// # Errors
/// Propagates construction/pricing errors, missing results, and engine differences
/// outside the example's numerical tolerance.
fn main() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let (steps_per_year, fourier_points) = grid_dimensions(&arguments)?;
    println!("Grid: {steps_per_year} time steps per year, {fourier_points} Fourier points");
    println!("The price gap compares engines on this grid. Refine the grid to test convergence.");
    let trade = trade()?;
    let time_grid = TimeGridConfiguration::new(steps_per_year, 4096, DayCounter::Actual365);
    let tree_context = context(PricerImplementation::TreeBased { time_grid });
    let fourier_context = context(PricerImplementation::BackwardFourierEvolution {
        time_grid,
        fourier_grid: FourierGridConfiguration::new(fourier_points, 10.0),
    });
    let requests = [Request::Value, Request::OAS, Request::Sensitivities];
    let policy = || -> Box<dyn DiscountPolicy> {
        Box::new(
            FixedIncomeDiscountPolicy::new(false)
                .with_discount_curve_index(Currency::USD, MarketIndex::SOFR),
        )
    };
    let mut tree_pricer = TreeBasedBondPricer::new();
    tree_pricer.set_discount_policy(policy());
    let mut fourier_pricer = BackwardFourierEvolutionBondPricer::new();
    fourier_pricer.set_discount_policy(policy());
    let tree = tree_pricer.evaluate(&trade, &requests, &tree_context)?;
    let fourier = fourier_pricer.evaluate(&trade, &requests, &fourier_context)?;
    let tree_value = report_engine("Tree", &tree)?;
    let fourier_value = report_engine("Backward Fourier", &fourier)?;
    let difference = (tree_value - fourier_value).abs();
    println!("Absolute difference: {difference:.4} USD");
    // Numerical agreement threshold for these grids, expressed as 15 bp of face value.
    const TOLERANCE: f64 = FACE * 0.0015;
    if !difference.is_finite() || difference > TOLERANCE {
        return Err(QSError::InvalidValueErr(format!(
            "tree and backward-Fourier prices differ by {difference}, tolerance is {TOLERANCE}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smaller_pricing_grids_require_an_explicit_choice() -> Result<()> {
        assert_eq!(grid_dimensions(&[])?, (96, 512));
        assert_eq!(grid_dimensions(&["--quick".into()])?, (12, 128));
        assert_eq!(grid_dimensions(&["--intermediate".into()])?, (24, 256));
        assert!(grid_dimensions(&["--quick".into(), "--intermediate".into()]).is_err());
        assert!(grid_dimensions(&["--unknown".into()]).is_err());
        Ok(())
    }
}
