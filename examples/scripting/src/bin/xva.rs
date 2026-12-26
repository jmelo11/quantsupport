//! Calculate quarterly exposure, CVA and FVA for the scripted receive-fixed swap.
use std::collections::HashMap;

use quantsupport::prelude::*;
use scripting_examples::{discount_curve, pricing_context, reference_date, scripted_swap_events};

fn csa_terms() -> CsaTerms {
    CsaTerms {
        collateral_index: MarketIndex::SOFR,
        collateral_currency: Currency::USD,
        variation_margin: false,
        counterparty_threshold: 0.0,
        own_threshold: 0.0,
        minimum_transfer_amount: 0.0,
        credit_spread: 0.01,
        recovery: 0.4,
        funding_spread: 0.005,
        funding_spread_curve: None,
        funding_index: None,
        credit_index: None,
    }
}

fn run_xva(
    context: &PricingContext,
    config: XvaEngineConfig,
    claims: Vec<ContingentClaim>,
) -> Result<ExposureResult> {
    let mut netting_sets = HashMap::from([(
        "swap".to_string(),
        NettingSet::with_csa_terms(claims, csa_terms()),
    )]);
    XvaEngine::new(context, config)?.run(&mut netting_sets)
}

fn swap_cube(result: &ExposureResult) -> Result<&NpvCube> {
    result
        .cubes
        .iter()
        .find(|cube| cube.trade_id == "swap")
        .ok_or_else(|| QSError::NotFoundErr("swap exposure cube".to_string()))
}

fn adjustment(result: &ExposureResult, measure: &str) -> Result<f64> {
    result
        .xva_values
        .as_ref()
        .and_then(|values| {
            values
                .iter()
                .find(|row| row.netting_set == "swap" && row.measure == measure)
        })
        .map(|row| row.value)
        .ok_or_else(|| QSError::NotFoundErr(format!("{measure} for swap")))
}

fn scripted_claims() -> Result<Vec<ContingentClaim>> {
    ScriptedProduct::new(
        "scripted_swap",
        scripted_swap_events()?,
        reference_date(),
        Currency::USD,
        MarketIndex::SOFR,
    )?
    .contingent_claims()
}

fn quarterly_simulation() -> XvaEngineConfig {
    XvaEngineConfig {
        model_configs: vec![LgmModelConfig {
            market_index: MarketIndex::SOFR,
            lambda: Some(0.05),
            parameter_source: Some(ParameterSource::Fixed(GaussianRateModelParameters::new(
                0.01,
            ))),
            driver: None,
        }],
        fx_configs: Vec::new(),
        n_paths: 1_000,
        seed: 42,
        frequency: Frequency::Quarterly,
    }
}

fn main() -> Result<()> {
    let curve = discount_curve()?;
    let context = pricing_context(&curve);
    let result = run_xva(&context, quarterly_simulation(), scripted_claims()?)?;
    let cube = swap_cube(&result)?;
    let (positive, negative, net) = cube.exposure_profiles();
    println!("Quarterly exposure before margin (USD)");
    println!("{:<10} {:>14} {:>14} {:>14}", "Date", "EPE", "ENE", "EE");
    for (index, date) in cube.dates.iter().enumerate() {
        println!(
            "{date} {:>14.2} {:>14.2} {:>14.2}",
            positive[index], negative[index], net[index]
        );
    }
    for measure in ["CVA", "FVA"] {
        println!("{measure}: USD {:.4}", adjustment(&result, measure)?);
    }
    println!("Combined CVA/FVA sensitivities (USD per input unit)");
    let risk = result
        .sensitivities
        .ok_or_else(|| QSError::ValueNotSetErr("XVA sensitivities".into()))?;
    for (label, derivative) in risk {
        println!("  {label:<30} {derivative:>14.6}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use scripting_examples::{
        accrual_periods, discount_curve_with_terminal_factor, maturity_date,
        test_support::{checked_difference, compare_sensitivities, native_swap},
        FIXED_RATE, NOTIONAL,
    };

    use std::collections::BTreeMap;

    fn checked_cube(result: &ExposureResult) -> Result<&NpvCube> {
        let cube = swap_cube(result)?;
        if cube.dates.is_empty()
            || cube.npvs.is_empty()
            || cube.npvs.iter().any(|path| {
                path.len() != cube.dates.len() || path.iter().any(|value| !value.is_finite())
            })
        {
            return Err(QSError::InvalidValueErr(
                "Incomplete or nonfinite swap exposure cube".into(),
            ));
        }
        Ok(cube)
    }

    fn sensitivities(result: &ExposureResult) -> Result<BTreeMap<String, f64>> {
        let rows = result
            .sensitivities
            .as_ref()
            .ok_or_else(|| QSError::ValueNotSetErr("XVA sensitivities".to_string()))?;
        let sensitivities: BTreeMap<_, _> = rows.iter().cloned().collect();
        if sensitivities.len() != rows.len() {
            return Err(QSError::InvalidValueErr("Duplicate XVA risk labels".into()));
        }
        Ok(sensitivities)
    }

    fn compare_swaps(context: &PricingContext) -> Result<(ExposureResult, ExposureResult)> {
        let config = quarterly_simulation();
        let native_claims = native_swap()?.into_contingent_claims()?;
        let native = run_xva(context, config.clone(), native_claims)?;
        let scripted = run_xva(context, config, scripted_claims()?)?;
        Ok((native, scripted))
    }

    /// The fixed coupons use Actual/360. In a single-curve swap starting today,
    /// the discounted floating coupons telescope to one minus the final discount.
    fn initial_swap_value(curve: &DiscountTermStructure<Recorded>) -> Result<f64> {
        let mut annuity = 0.0;
        for (start, end) in accrual_periods() {
            let accrual = DayCounter::Actual360.year_fraction(start, end);
            annuity += accrual * curve.discount_factor(end)?.value();
        }
        let floating_leg = 1.0 - curve.discount_factor(maturity_date())?.value();
        Ok(NOTIONAL * (FIXED_RATE * annuity - floating_leg))
    }

    fn check_initial_value(cube: &NpvCube, expected: f64) -> Result<()> {
        if cube.dates.first() != Some(&reference_date()) {
            return Err(QSError::InvalidValueErr(
                "Missing swap valuation date".into(),
            ));
        }
        for path in &cube.npvs {
            checked_difference("Initial swap value (USD)", expected, path[0], 1e-8)?;
        }
        Ok(())
    }

    fn compare_exposure(native: &NpvCube, scripted: &NpvCube) -> Result<()> {
        if native.dates != scripted.dates || native.npvs.len() != scripted.npvs.len() {
            return Err(QSError::InvalidValueErr(
                "Swap dates or path counts differ".into(),
            ));
        }
        let (native_epe, native_ene, _) = native.exposure_profiles();
        let (scripted_epe, scripted_ene, _) = scripted.exposure_profiles();
        for (index, date) in native.dates.iter().enumerate() {
            checked_difference(
                &format!("EPE on {date}"),
                native_epe[index],
                scripted_epe[index],
                1e-8,
            )?;
            checked_difference(
                &format!("ENE on {date}"),
                native_ene[index],
                scripted_ene[index],
                1e-8,
            )?;
        }
        Ok(())
    }

    fn total_adjustment(result: &ExposureResult) -> Result<f64> {
        Ok(adjustment(result, "CVA")? + adjustment(result, "FVA")?)
    }

    fn assert_same_exposure_signs(higher: &NpvCube, lower: &NpvCube, bump: f64) {
        assert_eq!(higher.dates, lower.dates);
        assert_eq!(higher.npvs.len(), lower.npvs.len());
        let higher_values = higher.npvs.iter().flatten();
        let lower_values = lower.npvs.iter().flatten();
        assert!(
            higher_values
                .zip(lower_values)
                .all(|(&higher_npv, &lower_npv)| (higher_npv > 0.0) == (lower_npv > 0.0)),
            "exposure crossed zero for bump {bump}"
        );
    }

    #[test]
    fn scripted_swap_matches_initial_value_and_native_exposures_and_adjustments() -> Result<()> {
        let curve = discount_curve()?;
        let expected = initial_swap_value(&curve)?;
        let (native, scripted) = compare_swaps(&pricing_context(&curve))?;
        for result in [&native, &scripted] {
            check_initial_value(checked_cube(result)?, expected)?;
        }
        compare_exposure(checked_cube(&native)?, checked_cube(&scripted)?)?;
        for measure in ["CVA", "FVA"] {
            checked_difference(
                measure,
                adjustment(&native, measure)?,
                adjustment(&scripted, measure)?,
                1e-8,
            )?;
        }
        compare_sensitivities(&sensitivities(&native)?, &sensitivities(&scripted)?, 1e-8)
    }

    #[test]
    fn native_and_scripted_direct_node_risk_match_revaluation() -> Result<()> {
        let price = |terminal_discount| {
            let curve = discount_curve_with_terminal_factor(terminal_discount)?;
            compare_swaps(&pricing_context(&curve))
        };
        let base = price(0.957)?;
        // Use the same Sobol draws on both sides. A large bump may cross
        // zero exposure, where the CVA positive-part function changes slope.
        for bump in [1.0e-7, 1.0e-8] {
            let up = price(0.957 + bump)?;
            let down = price(0.957 - bump)?;
            for (result, higher, lower) in [(&base.0, &up.0, &down.0), (&base.1, &up.1, &down.1)] {
                assert_same_exposure_signs(checked_cube(higher)?, checked_cube(lower)?, bump);
                let central = (total_adjustment(higher)? - total_adjustment(lower)?) / (2.0 * bump);
                let risk = sensitivities(result)?;
                assert!((total_adjustment(result)? + 185.868_778_21).abs() < 1e-6);
                assert!(
                    (central - 41_814.227_65).abs() < 0.01,
                    "central = {central}"
                );
                assert!((risk["SOFR.12M"] - central).abs() < 0.01, "risk = {risk:?}");
                assert!(risk["SOFR.0M"].abs() < 1e-12);
            }
        }
        Ok(())
    }
}
