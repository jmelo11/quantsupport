//! Par rates and market prices implied by a set of calibrated yield curves.

use std::{collections::HashMap, hash::BuildHasher};

use crate::{
    calibration::calibrationpricer::CalibrationInstrumentPricer,
    core::{elements::curveelement::DiscountCurveElement, pricingcontext::PricingContext},
    indices::marketindex::MarketIndex,
    quotes::{
        calibrationinstrument::CalibrationInstrument,
        quote::{
            BondCalibrationStrategy, Level, Quote, QuoteDetails, QuoteInstrument, QuoteLevels,
        },
    },
    rates::bootstrapping::{
        bootstrapcalibrationinstrument::BootstrapStepEvaluation,
        bootstrapdiscountpolicy::BootstrapDiscountPolicy, bootstrappedcurve::BootstrappedCurve,
        bootstrapstep::BootstrapStep,
    },
    utils::errors::{QSError, Result},
};

// Newton starting values follow each instrument's market quotation convention.
const INITIAL_FUTURES_PRICE: f64 = 95.0;
const INITIAL_BOND_PRICE_PER_100: f64 = 100.0;
const INITIAL_RATE: f64 = 0.03;
const MAX_ITERATIONS: usize = 80;
const MIN_ABS_QUOTE_SENSITIVITY: f64 = 1e-14;
const QUOTE_STEP_TOLERANCE: f64 = 1e-12;

/// Finds the quote that makes a calibration instrument trade at fair value
/// on the supplied discount and projection curves.
///
/// Use these quotes to express risk in a different set of market instruments
/// or to quote a market projected to a future valuation date. The pricing
/// context supplies the valuation date, historical fixings and FX spot rates.
pub struct ImpliedQuotePricer<'a, S> {
    context: &'a PricingContext,
    curves: &'a HashMap<MarketIndex, DiscountCurveElement, S>,
}

impl<'a, S: BuildHasher> ImpliedQuotePricer<'a, S> {
    /// Selects the valuation context and the curves used to reprice each instrument.
    #[must_use]
    pub const fn new(
        context: &'a PricingContext,
        curves: &'a HashMap<MarketIndex, DiscountCurveElement, S>,
    ) -> Self {
        Self { context, curves }
    }

    /// Solves for each quote in input order, keeping the supplied curves fixed.
    ///
    /// Newton's method divides the pricing residual by the instrument's
    /// sensitivity to its quote. The convergence tolerance applies to the
    /// resulting step in the instrument's own quote units.
    ///
    /// # Errors
    /// Returns an error for missing dependencies, incompatible dates, or failed convergence.
    pub fn quotes(&self, instruments: &[QuoteDetails]) -> Result<Vec<f64>> {
        let context = self.context;
        let curves = self.curves;
        if curves
            .values()
            .any(|element| element.curve().reference_date() != context.evaluation_date())
        {
            return Err(QSError::InvalidValueErr(
                "Implied quotation curves must share the context evaluation date".into(),
            ));
        }
        let snapshots: HashMap<_, _> = curves
            .iter()
            .map(|(index, curve)| {
                Ok((
                    index.clone(),
                    BootstrappedCurve::from_runtime_curve(
                        index.clone(),
                        curve.curve().clone_curve()?,
                    )?,
                ))
            })
            .collect::<Result<_>>()?;
        let trial = snapshots
            .values()
            .next()
            .ok_or_else(|| QSError::InvalidValueErr("No curves for implied quotation".into()))?;
        let policy =
            BootstrapDiscountPolicy::new(context.base_index().clone(), context.base_currency());
        let step = BootstrapStep::new(trial, &snapshots, &policy, context.fx_store())
            .with_fixing_store(Some(context.fixing_store()));
        let evaluator = BootstrapStepEvaluation::new(&step);
        instruments
            .iter()
            .map(|details| {
                let fx = details
                    .pay_currency()
                    .zip(details.receive_currency())
                    .map(|(pay, receive)| {
                        context
                            .fx_store()
                            .get_fx_rate(pay, receive)
                            .map(|value| value.value())
                    })
                    .transpose()?;
                let mut value = if *details.instrument() == QuoteInstrument::Future {
                    INITIAL_FUTURES_PRICE
                } else if *details.instrument() == QuoteInstrument::FixedRateBond
                    && details.bond_calibration_strategy()
                        == Some(BondCalibrationStrategy::AnchorPrice)
                {
                    INITIAL_BOND_PRICE_PER_100
                } else {
                    INITIAL_RATE
                };
                for _ in 0..MAX_ITERATIONS {
                    let quote = Quote::new(details.clone(), QuoteLevels::with_mid(value));
                    let built =
                        quote.build_instrument(context.evaluation_date(), Level::Mid, fx)?;
                    let pillar = quote.calibration_pillar_date(&built)?;
                    let instrument =
                        CalibrationInstrument::new(quote, Level::Mid, built, value, pillar);
                    let residual = evaluator.price(&instrument)?;
                    let derivative = evaluator.sensitivity(&instrument)?;
                    if !residual.is_finite()
                        || !derivative.is_finite()
                        || derivative.abs() < MIN_ABS_QUOTE_SENSITIVITY
                    {
                        break;
                    }
                    let delta = residual / derivative;
                    if delta.abs() < QUOTE_STEP_TOLERANCE {
                        return Ok(value);
                    }
                    value -= delta;
                }
                Err(QSError::InvalidValueErr(format!(
                    "Cannot solve implied quote {}",
                    details.identifier()
                )))
            })
            .collect()
    }
}
