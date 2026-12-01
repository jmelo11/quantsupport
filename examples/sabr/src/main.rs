//! SABR swaption smile, valuation and quote risk. Run: cargo run -p sabr

use std::fmt;

use quantsupport::prelude::*;

type ExampleResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Trade notional in USD.
const NOTIONAL: f64 = 10_000_000.0;
/// One basis point as a decimal rate or normal volatility.
const BASIS_POINT: f64 = 1e-4;
/// Strikes of the smile table, in basis points from the forward swap rate.
const STRIKE_OFFSETS_BP: [f64; 9] = [-150.0, -100.0, -50.0, -25.0, 0.0, 25.0, 50.0, 100.0, 150.0];

#[derive(serde::Deserialize)]
struct CurveFile {
    curve_specs: Vec<CurveConfiguration>,
}

#[derive(serde::Deserialize)]
struct VolatilityFile {
    volatility_cubes: Vec<VolatilityCubeConfiguration>,
}

/// Option expiry and underlying swap tenor of a swaption, in whole years.
#[derive(Clone, Copy)]
struct Underlying {
    expiry_years: i32,
    tenor_years: i32,
}

impl Underlying {
    /// Returns the option expiry date for a market dated `reference`.
    fn expiry(self, reference: Date) -> ExampleResult<Date> {
        Ok(reference.advance(self.expiry_years, TimeUnit::Years)?)
    }

    /// Returns the underlying swap tenor, the cube's second coordinate.
    fn tenor(self) -> Period {
        Period::new(self.tenor_years, TimeUnit::Years)
    }
}

impl fmt::Display for Underlying {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}Y into {}Y",
            self.expiry_years, self.tenor_years
        )
    }
}

/// One strike of a smile: the cube's volatility and the value of the
/// out-of-the-money swaption struck there.
struct SmilePoint {
    offset_bp: f64,
    strike: f64,
    normal_volatility: f64,
    option_type: SwaptionType,
    value: f64,
}

/// Bootstraps the SOFR curve and builds the SABR swaption cube from the
/// example's quotes and configurations.
///
/// # Errors
/// Propagates input decoding and market construction errors.
fn build_context() -> ExampleResult<PricingContext> {
    let records: QuoteStoreRecords = serde_json::from_str(include_str!("../data/quotes.json"))?;
    let curves: CurveFile = serde_json::from_str(include_str!("../data/curve_specs.json"))?;
    let volatilities: VolatilityFile =
        serde_json::from_str(include_str!("../data/vol_specs.json"))?;
    let mut context = PricingContext::new()
        .with_quote_store(records.try_into()?)
        .with_curve_configurations(curves.curve_specs)
        .with_volatility_cube_configurations(volatilities.volatility_cubes)
        .with_base_currency(Currency::USD)
        .with_base_index(MarketIndex::SOFR);
    context.initialize()?;
    Ok(context)
}

/// Returns the SOFR cube configuration and its SABR settings (`β` and shift).
///
/// # Errors
/// Returns an error when the context has no SOFR cube or it is not a SABR cube.
fn sabr_cube_configuration(
    context: &PricingContext,
) -> ExampleResult<(&VolatilityCubeConfiguration, SabrSmileConfiguration)> {
    let configuration = context
        .volatility_cube_configurations()
        .iter()
        .find(|configuration| *configuration.market_index() == MarketIndex::SOFR)
        .ok_or_else(|| QSError::NotFoundErr("SOFR volatility cube configuration".into()))?;
    let SmileModel::Sabr(sabr) = configuration.smile_model() else {
        return Err("The SOFR volatility cube is not configured with a SABR smile".into());
    };
    Ok((configuration, *sabr))
}

/// Builds a long physically settled swaption on an annual SOFR swap.
///
/// # Errors
/// Propagates date and instrument construction errors.
fn swaption(
    context: &PricingContext,
    underlying: Underlying,
    option_type: SwaptionType,
    strike: f64,
) -> ExampleResult<EuropeanSwaptionTrade<Recorded>> {
    let reference = context.quote_store().reference_date();
    let expiry = underlying.expiry(reference)?;
    let instrument = MakeSwaption::<Recorded>::default()
        .with_identifier(format!(
            "USD-SWAPTION-{}Y-{}Y",
            underlying.expiry_years, underlying.tenor_years
        ))
        .with_expiry(expiry)
        .with_swap_tenor_date(expiry.advance(underlying.tenor_years, TimeUnit::Years)?)
        .with_strike(strike)
        .with_notional(NOTIONAL)
        .with_rate_definition(RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        ))
        .with_market_index(MarketIndex::SOFR)
        .with_currency(Currency::USD)
        .with_swaption_type(option_type)
        .with_fixed_leg_frequency(Frequency::Annual)
        .with_floating_leg_frequency(Frequency::Annual)
        .build()?;
    Ok(EuropeanSwaptionTrade::new(
        instrument,
        reference,
        NOTIONAL,
        Side::LongReceive,
    ))
}

/// Returns the forward rate of the swap underlying a swaption.
///
/// The pricer reports it as the swaption's fair rate, which does not depend
/// on the strike of the trade used to ask for it.
///
/// # Errors
/// Propagates pricing errors, or reports a missing fair rate.
fn forward_swap_rate(context: &PricingContext, underlying: Underlying) -> ExampleResult<f64> {
    let trade = swaption(context, underlying, SwaptionType::Payer, 0.04)?;
    let results =
        ClosedFormBlackSwaptionPricer::new().evaluate(&trade, &[Request::FairRate(0)], context)?;
    Ok(results
        .fair_rate()
        .ok_or_else(|| QSError::ValueNotSetErr("Forward swap rate".into()))?)
}

/// Reads the cube's normal volatility at `strike` for an underlying whose
/// forward swap rate is `forward`.
///
/// # Errors
/// Returns an error when the cube is missing or cannot evaluate the point.
fn cube_volatility(
    context: &PricingContext,
    underlying: Underlying,
    strike: f64,
    forward: f64,
) -> ExampleResult<f64> {
    let element = context
        .constructed_elements()
        .volatility_cube(&MarketIndex::SOFR)
        .ok_or_else(|| QSError::NotFoundErr("SOFR volatility cube".into()))?;
    let expiry = underlying.expiry(context.quote_store().reference_date())?;
    let volatility = element.cube().volatility_with_forward(
        expiry,
        underlying.tenor(),
        strike,
        Recorded::from(forward),
    )?;
    Ok(volatility.value())
}

/// Evaluates the smile of one underlying at [`STRIKE_OFFSETS_BP`] and values
/// the out-of-the-money swaption at each strike: a receiver below the forward
/// and a payer at or above it.
///
/// # Errors
/// Propagates volatility, instrument and pricing errors.
fn smile(
    context: &PricingContext,
    underlying: Underlying,
    forward: f64,
) -> ExampleResult<Vec<SmilePoint>> {
    let pricer = ClosedFormBlackSwaptionPricer::new();
    let mut points = Vec::with_capacity(STRIKE_OFFSETS_BP.len());
    for offset_bp in STRIKE_OFFSETS_BP {
        let strike = offset_bp.mul_add(BASIS_POINT, forward);
        let option_type = if strike < forward {
            SwaptionType::Receiver
        } else {
            SwaptionType::Payer
        };
        let trade = swaption(context, underlying, option_type, strike)?;
        let value = pricer
            .evaluate(&trade, &[Request::Value], context)?
            .price()
            .ok_or_else(|| QSError::ValueNotSetErr("Swaption value".into()))?;
        points.push(SmilePoint {
            offset_bp,
            strike,
            normal_volatility: cube_volatility(context, underlying, strike, forward)?,
            option_type,
            value,
        });
    }
    Ok(points)
}

/// Returns the mid level of a quote in the context's quote store.
///
/// # Errors
/// Returns an error when the quote or its mid level is missing.
fn mid_quote(context: &PricingContext, identifier: &str) -> ExampleResult<f64> {
    let quote = context
        .quote_store()
        .quote(identifier)
        .ok_or_else(|| QSError::NotFoundErr(format!("Quote {identifier}")))?;
    Ok(quote.levels().value(Level::Mid)?)
}

/// Returns the time to expiry that the cube uses in the SABR formula:
/// calendar days divided by 365.
///
/// # Errors
/// Propagates date errors.
fn smile_expiry_time(context: &PricingContext, underlying: Underlying) -> ExampleResult<f64> {
    let reference = context.quote_store().reference_date();
    let days = i32::try_from(underlying.expiry(reference)? - reference)?;
    Ok(Period::new(days, TimeUnit::Days).period_in_year())
}

/// Rebuilds the SABR parameters of a quoted cube node from its ATM
/// volatility, `ρ` and `ν` quotes, implying `α` at `forward`.
///
/// This is the calculation the cube performs at a node, written with the
/// formula types so the implied `α` can be inspected.
///
/// # Errors
/// Returns an error for a missing quote or when no `α` reproduces the ATM
/// volatility.
fn node_parameters(
    context: &PricingContext,
    underlying: Underlying,
    forward: f64,
) -> ExampleResult<SabrParameters<f64>> {
    let (configuration, sabr) = sabr_cube_configuration(context)?;
    let node = format!(
        "Swaption_USD_SOFR_{}Y_{}Y",
        underlying.expiry_years, underlying.tenor_years
    );
    let atm_volatility = mid_quote(context, &format!("{node}_ATM_Normal"))?;
    let rho = mid_quote(context, &format!("SabrRho_{node}"))?;
    let nu = mid_quote(context, &format!("SabrNu_{node}"))?;
    let shape = SabrShape::new(sabr.beta(), rho, nu)?.with_shift(sabr.shift())?;
    let alpha = shape.alpha_from_atm(
        atm_volatility,
        forward,
        smile_expiry_time(context, underlying)?,
        configuration.volatility_type(),
    )?;
    Ok(shape.with_alpha(alpha)?)
}

/// Values a payer swaption struck `offset_bp` above the forward swap rate and
/// computes its sensitivities to every curve and SABR quote.
///
/// # Errors
/// Propagates instrument and pricing errors.
fn payer_value_and_risk(
    context: &PricingContext,
    underlying: Underlying,
    offset_bp: f64,
) -> ExampleResult<EvaluationResults> {
    let forward = forward_swap_rate(context, underlying)?;
    let strike = offset_bp.mul_add(BASIS_POINT, forward);
    let trade = swaption(context, underlying, SwaptionType::Payer, strike)?;
    Ok(ClosedFormBlackSwaptionPricer::new().evaluate(
        &trade,
        &[Request::Value, Request::Sensitivities],
        context,
    )?)
}

/// Returns the customary bump of a quote and its description.
fn customary_bump(identifier: &str) -> (f64, &'static str) {
    if identifier.starts_with("SabrRho_") {
        (0.01, "+0.01 rho")
    } else if identifier.starts_with("SabrNu_") {
        (0.01, "+0.01 nu")
    } else if identifier.starts_with("Swaption_") {
        (BASIS_POINT, "+1bp normal vol")
    } else {
        (BASIS_POINT, "+1bp rate")
    }
}

/// Prints the smile of a quoted node and the risk of an interpolated swaption.
///
/// # Errors
/// Propagates market construction and pricing errors, or a missing result.
fn main() -> ExampleResult<()> {
    let context = build_context()?;
    let (configuration, sabr) = sabr_cube_configuration(&context)?;
    println!(
        "Illustrative SOFR market as of {}",
        context.quote_store().reference_date()
    );
    println!(
        "SABR swaption cube: {:?} volatilities, beta {}, shift {}",
        configuration.volatility_type(),
        sabr.beta(),
        sabr.shift()
    );

    // 1. The smile at a quoted node. The cube implies alpha from the ATM
    // quote at the forward swap rate of the swaption being priced.
    let quoted = Underlying {
        expiry_years: 1,
        tenor_years: 5,
    };
    let forward = forward_swap_rate(&context, quoted)?;
    let parameters = node_parameters(&context, quoted, forward)?;
    println!(
        "\n{quoted} smile, forward swap rate {:.4}%",
        forward * 100.0
    );
    println!(
        "Implied alpha {:.6} with rho {:.2} and nu {:.2}",
        parameters.alpha(),
        parameters.shape().rho(),
        parameters.shape().nu()
    );
    println!(
        "\n{:>9} {:>12} {:>16} {:>10} {:>14}",
        "Strike", "Offset (bp)", "Normal vol (bp)", "Option", "PV (USD)"
    );
    for point in smile(&context, quoted, forward)? {
        println!(
            "{:>8.4}% {:>12.0} {:>16.2} {:>10} {:>14.2}",
            point.strike * 100.0,
            point.offset_bp,
            point.normal_volatility / BASIS_POINT,
            format!("{:?}", point.option_type),
            point.value
        );
    }

    // 2. Risk of a swaption between the quoted nodes. Its ATM volatility, rho
    // and nu are interpolated, so every node's quotes carry risk.
    let interpolated = Underlying {
        expiry_years: 2,
        tenor_years: 7,
    };
    let offset_bp = 50.0;
    let results = payer_value_and_risk(&context, interpolated, offset_bp)?;
    let value = results
        .price()
        .ok_or_else(|| QSError::ValueNotSetErr("Swaption value".into()))?;
    let risk = results
        .sensitivities()
        .ok_or_else(|| QSError::ValueNotSetErr("Swaption sensitivities".into()))?;
    println!(
        "\n{interpolated} payer struck {offset_bp:.0}bp above the forward, notional USD {:.0} million",
        NOTIONAL / 1e6
    );
    println!("PV: USD {value:.2}");
    println!(
        "\n{:<38} {:>16} {:>18} {:>16}",
        "Quote", "dPV/dQuote", "Bump", "PV change (USD)"
    );
    for (quote, derivative) in risk.instrument_keys().iter().zip(risk.exposure()) {
        let (bump, description) = customary_bump(quote);
        println!(
            "{quote:<38} {derivative:>16.2} {description:>18} {:>16.2}",
            derivative * bump
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use quantsupport::prelude::*;

    use super::{
        build_context, forward_swap_rate, mid_quote, node_parameters, payer_value_and_risk,
        sabr_cube_configuration, smile, smile_expiry_time, ExampleResult, Underlying,
    };

    /// At a quoted node the cube returns the ATM quote at the forward and the
    /// Hagan normal volatility of the implied parameters at every other strike.
    #[test]
    fn quoted_node_smile_matches_the_atm_quote_and_the_sabr_formula() -> ExampleResult<()> {
        let context = build_context()?;
        let quoted = Underlying {
            expiry_years: 1,
            tenor_years: 5,
        };
        let forward = forward_swap_rate(&context, quoted)?;
        let parameters = node_parameters(&context, quoted, forward)?;
        let expiry_time = smile_expiry_time(&context, quoted)?;
        let atm_quote = mid_quote(&context, "Swaption_USD_SOFR_1Y_5Y_ATM_Normal")?;

        for point in smile(&context, quoted, forward)? {
            let formula = parameters.implied_volatility(
                forward,
                point.strike,
                expiry_time,
                &VolatilityType::Normal,
            )?;
            // Both sides evaluate the same closed form, so they agree to rounding.
            assert!(
                (point.normal_volatility - formula).abs() < 1e-12,
                "offset {}bp: cube {} != formula {formula}",
                point.offset_bp,
                point.normal_volatility
            );
            assert!(point.value > 0.0);
            if point.offset_bp == 0.0 {
                // Alpha is solved to a 1e-14 relative tolerance.
                assert!((point.normal_volatility - atm_quote).abs() < 1e-12);
            }
        }
        Ok(())
    }

    /// A swaption strictly inside the expiry-tenor grid interpolates all four
    /// nodes, so it has risk to each node's ATM volatility, `ρ` and `ν`.
    #[test]
    fn interpolated_swaption_has_risk_to_every_sabr_quote() -> ExampleResult<()> {
        let context = build_context()?;
        let interpolated = Underlying {
            expiry_years: 2,
            tenor_years: 7,
        };
        let results = payer_value_and_risk(&context, interpolated, 50.0)?;
        let risk = results
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("Swaption sensitivities".into()))?;
        let (configuration, _) = sabr_cube_configuration(&context)?;

        for quote in configuration.quotes() {
            let position = risk
                .instrument_keys()
                .iter()
                .position(|key| key == quote)
                .ok_or_else(|| QSError::NotFoundErr(format!("Sensitivity to {quote}")))?;
            let derivative = risk.exposure()[position];
            assert!(derivative != 0.0, "{quote} carries no risk");
            if quote.starts_with("Swaption_") {
                // A long option gains value when ATM volatility rises.
                assert!(derivative > 0.0, "{quote}: vega {derivative}");
            }
        }
        Ok(())
    }
}
