//! Construct a joint Gaussian rate model from valuation curves and fixed or fitted parameters.

use std::{cell::Ref, collections::HashSet};

use crate::{
    ad::{scalar::Scalar, Recorded},
    core::{
        elements::curveelement::ADCurveElement,
        marketdatahandling::{
            constructedelementstore::ConstructedElementStore,
            marketdata::{MarketDataProvider, MarketDataRequest},
        },
        pricingcontext::PricingContext,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    models::{
        lgm::{lgmcomponents::LGMRateModel, lgmmarketmodel::LGMMarketModel},
        modelconfiguration::ModelConfiguration,
    },
    quotes::{quote::Level, quoteselector::QuoteSelector},
    rates::yieldtermstructure::{
        interestratestermstructure::InterestRatesTermStructure, primalcurve::PrimalCurve,
    },
    simulations::{MarketModel, MarketRequirements},
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
};

/// Resolved Gaussian parameters. Calibration is fixed when differentiating
/// a subsequent projection with respect to the fitted parameters.
struct RateDynamics {
    index: MarketIndex,
    mean_reversion: f64,
    volatility: Vec<(f64, f64)>,
}

/// Build an LGM market model for a script or a balance-sheet projection.
///
/// A reference rate, for example ESTR, drives the domestic short rate.
/// Each additional stochastic curve has its own mean reversion in inverse
/// years and volatility schedule in annual rate units per square-root year.
/// For example 0.01 means 100 bp per square-root year. A liquidity curve
/// can instead roll down deterministically without adding a factor.
///
/// [`MarketDataRequest::for_rate_models`] obtains the valuation curves and
/// option markets first. This builder resolves each Gaussian parameter
/// once and lends the curves to the numeric or recorded model for a run.
/// Neither the market observation grid nor business decisions belong here.
///
/// The built-in configurations use a joint Gaussian rate model. Other factor
/// structures and measures can implement [`MarketModel`] and be passed directly
/// to [`MarketRequirements::prepare`].
pub struct LGMMarketModelBuilder {
    currency: Currency,
    reference: MarketIndex,
    opening: Date,
    day_counter: DayCounter,
    elements: ConstructedElementStore,
    dynamics: Vec<RateDynamics>,
}

impl LGMMarketModelBuilder {
    /// Resolve only the configured dynamics required by a projection. Use the
    /// reference first and retain configuration order for all other factors
    /// so that hash-map iteration cannot change the random coordinates.
    ///
    /// # Errors
    /// Rejects inconsistent market dates, a missing or ambiguous rate
    /// configuration or unavailable curves and calibration inputs.
    pub fn for_projection(
        base: &PricingContext,
        market: &(impl MarketDataProvider + QuoteSelector),
        reference: &MarketIndex,
        schedule: &MarketRequirements,
    ) -> Result<Self> {
        let cut = market.evaluation_date();
        if base.evaluation_date() != cut || schedule.opening_date() != cut {
            return Err(QSError::InvalidValueErr(
                "Rate market valuation dates differ".into(),
            ));
        }
        let models = base.simulation_configurations();
        let mut domestic = models
            .iter()
            .filter(|model| model.market_index() == reference);
        let reference_model = domestic.next().ok_or_else(|| {
            QSError::NotFoundErr(format!("No simulation configured for {reference}"))
        })?;
        if domestic.next().is_some() {
            return Err(QSError::InvalidValueErr(format!(
                "Multiple simulations configured for {reference}"
            )));
        }
        let required: HashSet<_> = schedule.required_indices().collect();
        let mut assignments = vec![(reference.clone(), reference_model.model().clone())];
        for model in models {
            let index = model.market_index();
            if index != reference && required.contains(index) {
                assignments.push((index.clone(), model.model().clone()));
            }
        }
        let mut opening_only: Vec<_> = schedule.roll_down_indices().cloned().collect();
        for index in schedule.historical_projection_indices(market.anchor_fixings()) {
            if !opening_only.contains(index) && !assignments.iter().any(|(curve, _)| curve == index)
            {
                opening_only.push(index.clone());
            }
        }
        Self::from_assignments(
            market,
            base.quote_level(),
            base.base_currency(),
            reference,
            &assignments,
            &opening_only,
        )
    }

    /// Build a joint rate market from explicitly selected models, for example
    /// after a scripted payoff has overridden the context's defaults.
    ///
    /// # Errors
    /// Reports duplicate assignments, incompatible dynamics, unavailable
    /// curves or day counts, and calibration failures.
    pub fn from_assignments(
        market: &(impl MarketDataProvider + QuoteSelector),
        level: Level,
        currency: Currency,
        reference: &MarketIndex,
        assignments: &[(MarketIndex, ModelConfiguration)],
        roll_down: &[MarketIndex],
    ) -> Result<Self> {
        let mut indices = HashSet::new();
        for (index, configuration) in assignments {
            if !configuration.is_rate_model() || !indices.insert(index) || roll_down.contains(index)
            {
                return Err(QSError::InvalidValueErr(format!(
                    "Invalid or conflicting rate dynamics for {index}"
                )));
            }
        }
        if !indices.contains(reference) || market.reference_date() != market.evaluation_date() {
            return Err(QSError::InvalidValueErr(format!(
                "Inconsistent reference market for {reference}"
            )));
        }
        let request = MarketDataRequest::for_rate_models(assignments, roll_down);
        let response = market.handle_request(&request)?;
        let elements = response.constructed_elements();
        let day_counter = elements
            .discount_curve(reference)
            .ok_or_else(|| QSError::NotFoundErr(format!("Reference discount curve {reference}")))?
            .curve()
            .day_counter()
            .ok_or_else(|| QSError::ValueNotSetErr(format!("Day count for {reference}")))?;
        let mut dynamics = Vec::with_capacity(assignments.len());
        for (index, configuration) in assignments {
            let element = elements
                .discount_curve(index)
                .ok_or_else(|| QSError::NotFoundErr(format!("Rate curve {index}")))?;
            // Preserve the calibration convention for fitted parameters. Fixed
            // parameters need no interpolation or even observable curve nodes.
            let calibration_curve = configuration
                .calibration()
                .map(|_| element.to_f64_term_structure(day_counter))
                .transpose()?;
            let curve = element.curve();
            let numeric = PrimalCurve::new(&*curve);
            let resolved = LGMRateModel::from_configuration(
                configuration,
                calibration_curve
                    .as_ref()
                    .map_or(&numeric as &dyn InterestRatesTermStructure<f64>, |curve| {
                        curve
                    }),
                elements,
                market,
                level,
            )
            .map_err(|error| error.context(format!("Rate model for {index}")))?;
            dynamics.push(RateDynamics {
                index: index.clone(),
                mean_reversion: resolved.mean_reversion(),
                volatility: resolved.sigma_schedule().to_vec(),
            });
        }
        Ok(Self {
            currency,
            reference: reference.clone(),
            opening: market.evaluation_date(),
            day_counter,
            elements: elements.clone(),
            dynamics,
        })
    }

    /// Curves and calibration inputs resolved from the active market.
    #[must_use]
    pub const fn elements(&self) -> &ConstructedElementStore {
        &self.elements
    }

    /// Replace opening curves with independent recorded copies for a risk run.
    pub const fn elements_mut(&mut self) -> &mut ConstructedElementStore {
        &mut self.elements
    }

    /// Borrow each driving curve in model order for the duration of a simulation.
    ///
    /// # Errors
    /// Reports a missing model curve.
    fn curves(&self) -> Result<Vec<Ref<'_, dyn ADCurveElement>>> {
        self.dynamics
            .iter()
            .map(|model| {
                self.elements
                    .discount_curve(&model.index)
                    .map(|element| element.curve())
                    .ok_or_else(|| QSError::NotFoundErr(format!("Rate curve {}", model.index)))
            })
            .collect()
    }

    /// Run a numerical projection against the resolved opening curves.
    ///
    /// The callback owns the model while its term structures are borrowed.
    /// Pass it to [`MarketRequirements::prepare`] and reuse the resulting
    /// scenarios for policies with compatible dates and market requirements.
    ///
    /// # Errors
    /// Returns model construction errors and any error raised by the projection.
    pub fn with_numeric_model<Output>(
        &self,
        paths: usize,
        seed: u64,
        project: impl FnOnce(Box<dyn MarketModel<f64> + '_>) -> Result<Output>,
    ) -> Result<Output> {
        let curves = self.curves()?;
        let numeric: Vec<_> = curves
            .iter()
            .map(|curve| PrimalCurve::new(&**curve))
            .collect();
        let references: Vec<_> = numeric
            .iter()
            .map(|curve| curve as &dyn InterestRatesTermStructure<f64>)
            .collect();
        let model = self.build_model(&references, paths, seed, |_, value| value)?;
        project(model)
    }

    /// Run the same projection or a script with differentiable curves.
    ///
    /// The caller selects which resolved parameters to record. Use
    /// [`Recorded::new`] for risk to mean reversion and volatility, or
    /// [`Recorded::constant`] for curve risk alone. The callback receives
    /// the factors and their labelled inputs in construction order. This
    /// measures risk to fitted values with calibration held fixed.
    ///
    /// # Errors
    /// Rejects missing curves, invalid model parameters or zero paths and
    /// propagates errors from the valuation.
    pub fn with_recorded_model<Output>(
        &self,
        paths: usize,
        seed: u64,
        mut parameter: impl FnMut(f64) -> Recorded,
        project: impl FnOnce(
            Box<dyn MarketModel<Recorded> + '_>,
            Vec<(String, Recorded)>,
        ) -> Result<Output>,
    ) -> Result<Output> {
        let curves = self.curves()?;
        let references: Vec<_> = curves
            .iter()
            .map(|curve| &**curve as &dyn InterestRatesTermStructure<Recorded>)
            .collect();
        let mut parameters = Vec::new();
        let model = self.build_model(&references, paths, seed, |name, value| {
            let input = parameter(value);
            parameters.push((name, input));
            input
        })?;
        project(model, parameters)
    }

    /// Supply numeric or recorded curves in [`Self::curves`] order and choose
    /// which model parameters are active risk inputs. A fixed path count,
    /// seed, grid and assignment order give comparable scenarios.
    ///
    /// # Errors
    /// Rejects zero paths, missing curves or invalid volatility schedules.
    fn build_model<'a, T: Scalar + 'static>(
        &self,
        curves: &[&'a dyn InterestRatesTermStructure<T>],
        paths: usize,
        seed: u64,
        mut parameter: impl FnMut(String, f64) -> T,
    ) -> Result<Box<dyn MarketModel<T> + 'a>> {
        if paths == 0 || curves.len() != self.dynamics.len() {
            return Err(QSError::InvalidValueErr(
                "Expected positive paths and a curve per rate model".into(),
            ));
        }
        let mut model = LGMMarketModel::new(
            self.currency,
            self.reference.clone(),
            self.opening,
            self.day_counter,
        )
        .with_n_paths(paths)
        .with_seed(seed);
        for (dynamics, &curve) in self.dynamics.iter().zip(curves) {
            let index = &dynamics.index;
            let reversion = parameter(
                format!("model.{index}.mean_reversion"),
                dynamics.mean_reversion,
            );
            let volatility = dynamics
                .volatility
                .iter()
                .map(|&(start, sigma)| {
                    (
                        start,
                        parameter(format!("model.{index}.sigma[{start}]"), sigma),
                    )
                })
                .collect();
            model.add_curve_model(
                index.clone(),
                LGMRateModel::new_piecewise(reversion, volatility, curve)?,
            );
        }
        Ok(Box::new(model))
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use crate::prelude::*;

    fn gaussian(use_hull_white: bool) -> ModelConfiguration {
        let parameter_source = ParameterSource::Fixed(GaussianRateModelParameters::new(0.012));
        if use_hull_white {
            ModelConfiguration::HullWhite {
                alpha: 0.035,
                parameter_source,
            }
        } else {
            ModelConfiguration::LGM {
                lambda: 0.035,
                parameter_source,
            }
        }
    }

    fn flat_market(opening: Date) -> PricingContext {
        let mut elements = ConstructedElementStore::default();
        for (index, level) in [
            (MarketIndex::ESTR, 0.025),
            (MarketIndex::Other("LP".into()), 0.004),
        ] {
            let curve = FlatForwardTermStructure::new(
                opening,
                Recorded::constant(level),
                RateDefinition::new(
                    DayCounter::Actual365,
                    Compounding::Continuous,
                    Frequency::Annual,
                ),
            );
            elements.discount_curves_mut().insert(
                index.clone(),
                DiscountCurveElement::new(index, Rc::new(RefCell::new(curve))),
            );
        }
        PricingContext::new()
            .with_base_currency(Currency::EUR)
            .with_quote_store(QuoteStore::new(opening))
            .with_constructed_elements(elements)
    }

    #[test]
    fn fixed_hull_white_and_lgm_models_share_paths_and_parameter_labels() -> Result<()> {
        let opening = Date::new(2026, 1, 15);
        let reference = MarketIndex::ESTR;
        let premium = MarketIndex::Other("LP".into());
        let project = |use_hull_white| -> Result<_> {
            let base = flat_market(opening).with_simulation_configurations(vec![
                SimulationConfiguration::new(
                    reference.clone(),
                    gaussian(use_hull_white),
                    4,
                    73,
                    Period::new(1, TimeUnit::Years),
                    Frequency::Monthly,
                    DayCounter::Actual365,
                ),
            ]);
            let mut schedule = MarketRequirements::new(opening, opening + 30)?;
            schedule.roll_down(premium.clone());
            schedule.observe_discount(
                opening + 30,
                DiscountRequest::new(reference.clone(), opening + 365),
            )?;
            schedule.observe_discount(
                opening + 30,
                DiscountRequest::new(premium.clone(), opening + 365),
            )?;
            let market = LGMMarketModelBuilder::for_projection(
                &base,
                &MarketView::base(&base),
                &reference,
                &schedule,
            )?;
            let curves = market.curves()?;
            assert_eq!(curves.len(), 1);
            let numeric = PrimalCurve::new(&*curves[0]);
            let mut parameters = Vec::new();
            let model = market.build_model(&[&numeric], 4, 73, |label, value| {
                parameters.push((label, value));
                value
            })?;
            assert_eq!(
                parameters,
                vec![
                    (format!("model.{reference}.mean_reversion"), 0.035),
                    (format!("model.{reference}.sigma[0]"), 0.012),
                ]
            );
            let scenarios = schedule.prepare(&base, model)?;
            let mut discounts = Vec::new();
            for path in 0..4 {
                let factors = scenarios.discount_factors(path)?;
                let observations = scenarios.observations_on(opening + 30, &factors)?;
                assert!(
                    (observations
                        .discount_factor(&DiscountRequest::new(premium.clone(), opening + 365))?
                        - (-0.004_f64 * 335.0 / 365.0).exp())
                    .abs()
                        < 1e-12
                );
                discounts.push(
                    observations
                        .discount_factor(&DiscountRequest::new(reference.clone(), opening + 365))?,
                );
            }
            assert_eq!(discounts.len(), 4);
            assert_ne!(discounts[0], discounts[1]);
            Ok(discounts)
        };
        assert_eq!(project(false)?, project(true)?);
        Ok(())
    }

    #[test]
    fn script_and_risk_models_reproduce_the_numeric_path_prices() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let opening = Date::new(2026, 1, 15);
        let reference = MarketIndex::ESTR;
        let base = flat_market(opening);
        let builder = LGMMarketModelBuilder::from_assignments(
            &MarketView::base(&base),
            base.quote_level(),
            Currency::EUR,
            &reference,
            &[(reference.clone(), gaussian(false))],
            &[],
        )?;
        let quote = opening + 90;
        let payment = DiscountRequest::new(reference.clone(), opening + 455);
        let requirements = || -> Result<_> {
            let mut prices = MarketRequirements::new(opening, quote)?;
            prices.observe_discount(quote, payment.clone())?;
            Ok(prices)
        };
        let numeric = builder.with_numeric_model(8, 73, |model| {
            let scenarios = requirements()?.prepare(&base, model)?;
            (0..scenarios.path_count())
                .map(|path| {
                    let discounts = scenarios.discount_factors(path)?;
                    let market = scenarios.observations_on(quote, &discounts)?;
                    market.discount_factor(&payment)
                })
                .collect::<Result<Vec<_>>>()
        })?;
        // A script holds dynamics fixed. A risk run records the same fitted
        // values, retaining sensitivities without changing a single price.
        for record_risk in [false, true] {
            let input = if record_risk {
                Recorded::new
            } else {
                Recorded::constant
            };
            builder.with_recorded_model(8, 73, input, |model, parameters| {
                let scenarios = requirements()?.prepare(&base, model)?;
                assert_eq!(parameters.len(), 2);
                assert_eq!(parameters[0].0, format!("model.{reference}.mean_reversion"));
                assert_eq!(parameters[1].0, format!("model.{reference}.sigma[0]"));
                for (path, expected) in numeric.iter().enumerate() {
                    let discounts = scenarios.discount_factors(path)?;
                    let observed = scenarios.observations_on(quote, &discounts)?;
                    let price = observed.discount_factor(&payment)?;
                    assert!((price.value() - expected).abs() < 1e-14);
                    if record_risk && path == 0 {
                        price.differentiate()?;
                        let vega = parameters[1].1.derivative()?.value();
                        assert!(vega.is_finite() && vega.abs() > 1e-8);
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn projection_rejects_ambiguous_reference_dynamics_before_loading_curves() -> Result<()> {
        let opening = Date::new(2026, 1, 15);
        let reference = MarketIndex::ESTR;
        let schedule = MarketRequirements::new(opening, opening + 30)?;
        let configuration = |use_hull_white| {
            SimulationConfiguration::new(
                reference.clone(),
                gaussian(use_hull_white),
                4,
                73,
                Period::new(1, TimeUnit::Years),
                Frequency::Monthly,
                DayCounter::Actual365,
            )
        };
        for choices in [vec![], vec![configuration(true), configuration(false)]] {
            let base = flat_market(opening).with_simulation_configurations(choices);
            assert!(LGMMarketModelBuilder::for_projection(
                &base,
                &MarketView::base(&base),
                &reference,
                &schedule
            )
            .is_err());
        }
        Ok(())
    }

    #[test]
    fn conflicting_or_invalid_rate_assignments_fail_before_projection() -> Result<()> {
        let opening = Date::new(2026, 1, 15);
        let base = flat_market(opening);
        let market = MarketView::base(&base);
        let reference = MarketIndex::ESTR;
        let prepare = |assignments: &[(MarketIndex, ModelConfiguration)],
                       roll_down: &[MarketIndex]| {
            LGMMarketModelBuilder::from_assignments(
                &market,
                Level::Mid,
                Currency::EUR,
                &reference,
                assignments,
                roll_down,
            )
        };
        let single = (reference.clone(), gaussian(true));
        assert!(prepare(&[], &[]).is_err());
        assert!(prepare(&[single.clone(), single.clone()], &[]).is_err());
        assert!(prepare(
            std::slice::from_ref(&single),
            std::slice::from_ref(&reference)
        )
        .is_err());
        for alpha in [-0.01, f64::NAN] {
            let invalid = ModelConfiguration::HullWhite {
                alpha,
                parameter_source: ParameterSource::Fixed(GaussianRateModelParameters::new(0.01)),
            };
            assert!(prepare(&[(reference.clone(), invalid)], &[]).is_err());
        }
        let rates = prepare(&[single], &[])?;
        assert!(rates
            .build_model::<f64>(&[], 4, 73, |_, value| value)
            .is_err());
        let curves = rates.curves()?;
        let numeric = PrimalCurve::new(&*curves[0]);
        assert!(rates
            .build_model(&[&numeric], 0, 73, |_, value| value)
            .is_err());
        Ok(())
    }
}
