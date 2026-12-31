//! Generating Monte Carlo paths from [simulation settings](crate::models::modelconfiguration::SimulationConfiguration).
//!
//! The builder creates observation dates after the reference date up to the
//! horizon. It looks up the model's curves, fixings and volatility data, then
//! uses the specified or calibrated volatility to generate paths. It stores
//! the [simulation results](crate::core::elements::montecarlosimulationelement::MonteCarloSimulationElement) by market index.
//!
//! The model uses `f64` and seeded normal draws. The stored paths carry no
//! derivatives of the path generation step. For geometric Brownian motion,
//! the initial discount curve and the dividend yield determine the forward
//! price at each observation date.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use rand::{rngs::StdRng, SeedableRng};

use crate::{
    core::{
        elements::montecarlosimulationelement::MonteCarloSimulationElement,
        marketdatahandling::constructedelementstore::ConstructedElementStore,
    },
    indices::marketindex::MarketIndex,
    math::random::fill_std_normal,
    models::{
        brownianmotion::brownianmotionmodel::BrownianMotion,
        hullwhite::hullwhitemodel::HullWhite,
        lgm::lgmcomponents::LGMRateModel,
        modelconfiguration::{ModelConfiguration, ParameterSource, SimulationConfiguration},
        pathgeneratormodel::PathGeneratorModel,
    },
    quotes::{fixingstore::FixingStore, quote::Level, quoteselector::QuoteSelector},
    rates::yieldtermstructure::interestratestermstructure::InterestRatesTermStructure,
    simulations::generatedsimulation::GeneratedMonteCarloSimulation,
    time::{date::Date, schedule::MakeSchedule},
    utils::errors::{QSError, Result},
    volatility::{
        calibration::blacktermvolatility::bootstrap_black_term_volatility,
        volatilitysource::{ConstantVolatility, TimeDependentVolatility},
    },
};

/// Builds [`MonteCarloSimulationElement`]s from serde-enabled
/// [`SimulationConfiguration`]s.
pub struct SimulationBuilder {
    specs: Vec<SimulationConfiguration>,
}

impl SimulationBuilder {
    /// Creates a new simulation builder.
    #[must_use]
    pub const fn new(specs: Vec<SimulationConfiguration>) -> Self {
        Self { specs }
    }

    /// Builds one simulation per configuration, keyed by market index.
    ///
    /// # Errors
    /// Returns an error if required market data (curves, surfaces, cubes,
    /// fixings) is missing, if a model/volatility-source combination is
    /// unsupported, or if path generation fails.
    pub fn build(
        &self,
        store: &ConstructedElementStore,
        selector: &dyn QuoteSelector,
        fixing_store: &FixingStore,
        level: Level,
    ) -> Result<HashMap<MarketIndex, MonteCarloSimulationElement>> {
        let mut indices = std::collections::HashSet::new();
        for spec in &self.specs {
            let index = spec.market_index();
            if !indices.insert(index) {
                return Err(QSError::InvalidValueErr(format!(
                    "Duplicate simulation configuration for {index}"
                )));
            }
        }
        let mut simulations = HashMap::new();
        for spec in &self.specs {
            let element = Self::build_one(spec, store, selector, fixing_store, level)?;
            simulations.insert(spec.market_index().clone(), element);
        }
        Ok(simulations)
    }

    /// Builds one model-driven simulation on its configured date grid and market inputs.
    fn build_one(
        spec: &SimulationConfiguration,
        store: &ConstructedElementStore,
        selector: &dyn QuoteSelector,
        fixing_store: &FixingStore,
        level: Level,
    ) -> Result<MonteCarloSimulationElement> {
        let reference_date = selector.reference_date();
        let index = spec.market_index().clone();
        let day_counter = spec.day_counter();

        // Simulation date grid: strictly after the reference date.
        let end_date = reference_date + spec.horizon();
        let schedule = MakeSchedule::new(reference_date, end_date)
            .with_frequency(spec.frequency())
            .build()?;
        let dates: Vec<Date> = schedule
            .dates()
            .iter()
            .copied()
            .filter(|d| *d > reference_date)
            .collect();
        if dates.is_empty() {
            return Err(QSError::InvalidValueErr(format!(
                "Simulation for {index} has an empty date grid"
            )));
        }
        let times: Vec<f64> = dates
            .iter()
            .map(|d| day_counter.year_fraction(reference_date, *d))
            .collect();

        let curve_element = store.discount_curve(&index).ok_or_else(|| {
            QSError::NotFoundErr(format!("Discount curve not found for index {index}"))
        })?;
        let curve = curve_element.to_f64_term_structure(day_counter)?;

        let mut calibration_quality = None;
        let paths = match spec.model() {
            ModelConfiguration::HullWhite {
                alpha,
                parameter_source,
            } => {
                let mut hw = HullWhite::new(*alpha, &curve);
                match parameter_source {
                    ParameterSource::Fixed(fixed) => {
                        fixed.validate()?;
                        hw = hw.with_constant_volatility(fixed.sigma());
                    }
                    ParameterSource::Calibrated(configuration) => {
                        hw.calibrate_with_configuration(
                            configuration,
                            store,
                            selector,
                            &curve,
                            level,
                        )?;
                    }
                }
                calibration_quality = hw.calibration_quality();
                generate_paths(&hw, &times, spec.n_paths(), spec.seed())?
            }
            ModelConfiguration::BrownianMotion {
                parameter_source,
                dividend_rate,
            } => {
                let spot = fixing_store.fixing(&index, reference_date)?;

                let vol_func: Box<dyn TimeDependentVolatility<f64>> = match parameter_source {
                    ParameterSource::Fixed(fixed) => {
                        fixed.validate()?;
                        Box::new(ConstantVolatility::new(fixed.volatility()))
                    }
                    ParameterSource::Calibrated(configuration) => {
                        Box::new(bootstrap_black_term_volatility(
                            configuration,
                            store,
                            reference_date,
                            day_counter,
                        )?)
                    }
                };
                // The cumulative product of the step carry ratios D(t_i)/D(t_{i+1})
                // telescopes to 1/D(t). Compute these factors once for the grid.
                let discounts = dates
                    .iter()
                    .map(|date| curve.discount_factor(*date))
                    .collect::<Result<Vec<_>>>()?;
                let model = BrownianMotion::new(spot, 0.0, vol_func, *dividend_rate);
                let mut scenarios = generate_paths(&model, &times, spec.n_paths(), spec.seed())?;
                for path in &mut scenarios {
                    for (level, discount) in path.iter_mut().zip(&discounts) {
                        *level /= discount;
                    }
                }
                scenarios
            }
            ModelConfiguration::LGM { .. } => {
                let lgm =
                    LGMRateModel::from_configuration(spec.model(), &curve, store, selector, level)?;
                generate_paths(&lgm, &times, spec.n_paths(), spec.seed())?
            }
        };

        #[allow(clippy::cast_precision_loss)]
        let dt = times.last().copied().unwrap_or(0.0) / times.len() as f64;
        let simulation = GeneratedMonteCarloSimulation::new(index.clone(), dates, paths, dt);
        Ok(
            MonteCarloSimulationElement::new(index, Rc::new(RefCell::new(simulation)))
                .with_calibration_quality(calibration_quality),
        )
    }
}

/// Generates `n_paths` scenarios from the model using deterministic,
/// seed-driven standard-normal draws.
fn generate_paths(
    model: &dyn PathGeneratorModel<f64>,
    times: &[f64],
    n_paths: usize,
    seed: u64,
) -> Result<Vec<Vec<f64>>> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut paths = Vec::with_capacity(n_paths);
    let mut draws = vec![0.0_f64; times.len()];
    for _ in 0..n_paths {
        fill_std_normal(&mut rng, &mut draws);
        let mut scenario = vec![0.0_f64; times.len()];
        model.generate(times, &draws, &mut scenario)?;
        paths.push(scenario);
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

    use super::SimulationBuilder;
    use crate::{
        ad::recorded::Recorded,
        core::{
            elements::{
                curveelement::DiscountCurveElement,
                volatilitysurfaceelement::VolatilitySurfaceElement,
            },
            marketdatahandling::constructedelementstore::ConstructedElementStore,
        },
        indices::marketindex::MarketIndex,
        math::interpolation::interpolator::Interpolator,
        models::modelconfiguration::{
            GaussianRateModelParameters, LognormalModelParameters, ModelConfiguration,
            ParameterSource, SimulationConfiguration,
        },
        quotes::{fixingstore::FixingStore, quote::Level, quotestore::QuoteStore},
        rates::yieldtermstructure::discounttermstructure::DiscountTermStructure,
        time::{
            date::Date,
            daycounter::DayCounter,
            enums::{Frequency, TimeUnit},
            period::Period,
        },
        utils::errors::{QSError, Result},
        volatility::{
            calibration::modelcalibration::{CalibrationSource, ModelCalibrationConfiguration},
            surfaces::interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            volatilityindexing::{F64Key, SmileType, Strike, VolatilityType},
        },
    };

    fn reference_date() -> Date {
        Date::new(2025, 1, 2)
    }

    fn setup_store(index: &MarketIndex) -> Result<ConstructedElementStore> {
        let dates = vec![
            reference_date(),
            reference_date() + Period::new(1, TimeUnit::Years),
            reference_date() + Period::new(10, TimeUnit::Years),
        ];
        let rate = 0.03_f64;
        let dc = DayCounter::Actual365;
        let dfs: Vec<Recorded> = dates
            .iter()
            .map(|d| Recorded::new((-rate * dc.year_fraction(reference_date(), *d)).exp()))
            .collect();
        let curve =
            DiscountTermStructure::<Recorded>::new(dates, dfs, dc, Interpolator::LogLinear, true)?;
        let mut store = ConstructedElementStore::default();
        store.discount_curves_mut().insert(
            index.clone(),
            DiscountCurveElement::new(index.clone(), Rc::new(RefCell::new(curve))),
        );
        Ok(store)
    }

    fn spec(index: &MarketIndex, model: ModelConfiguration) -> SimulationConfiguration {
        SimulationConfiguration::new(
            index.clone(),
            model,
            25,
            7,
            Period::new(2, TimeUnit::Years),
            Frequency::Monthly,
            DayCounter::Actual365,
        )
    }

    fn add_flat_surface(store: &mut ConstructedElementStore, index: &MarketIndex, vol: f64) {
        let labels = vec![
            "EquityCall_USD_SPX_6M_Absolute_0.05".to_string(),
            "EquityCall_USD_SPX_1Y_Absolute_0.05".to_string(),
        ];
        let smile = BTreeMap::from([
            (F64Key::new(0.0), Recorded::from(vol)),
            (F64Key::new(0.10), Recorded::from(vol)),
        ]);
        let mut points = BTreeMap::new();
        points.insert(Period::new(1, TimeUnit::Months), smile.clone());
        points.insert(Period::new(2, TimeUnit::Years), smile);
        let surface = InterpolatedVolatilitySurface::new(
            reference_date(),
            index.clone(),
            points,
            VolatilityType::Black,
            SmileType::Strike,
        )
        .with_calibration_instrument_ids(&labels);
        store.volatility_surfaces_mut().insert(
            index.clone(),
            VolatilitySurfaceElement::new(index.clone(), Rc::new(RefCell::new(surface))),
        );
    }

    fn calibrated_equity_model(index: &MarketIndex) -> ModelConfiguration {
        ModelConfiguration::BrownianMotion {
            parameter_source: ParameterSource::Calibrated(ModelCalibrationConfiguration::new(
                CalibrationSource::Surface {
                    market_index: index.clone(),
                },
            )),
            dividend_rate: None,
        }
    }

    fn spot_fixing(index: &MarketIndex) -> FixingStore {
        let mut fixings = FixingStore::default();
        fixings.add_fixing(index, reference_date(), 100.0);
        fixings
    }

    #[test]
    fn equity_carry_uses_each_grid_date_and_rejects_competing_horizons() -> Result<()> {
        let index = MarketIndex::Equity("SPX".into());
        let today = reference_date();
        let dates = vec![
            today,
            today + Period::new(1, TimeUnit::Years),
            today + Period::new(2, TimeUnit::Years),
        ];
        let curve = DiscountTermStructure::<Recorded>::new(
            dates,
            vec![Recorded::new(1.0), Recorded::new(0.95), Recorded::new(0.86)],
            DayCounter::Actual365,
            Interpolator::LogLinear,
            true,
        )?;
        let mut store = ConstructedElementStore::default();
        store.discount_curves_mut().insert(
            index.clone(),
            DiscountCurveElement::new(index.clone(), Rc::new(RefCell::new(curve))),
        );
        let fixings = spot_fixing(&index);
        let configuration = |years| {
            SimulationConfiguration::new(
                index.clone(),
                ModelConfiguration::BrownianMotion {
                    parameter_source: ParameterSource::Fixed(LognormalModelParameters::new(0.0)),
                    dividend_rate: None,
                },
                1,
                42,
                Period::new(years, TimeUnit::Years),
                Frequency::Annual,
                DayCounter::Actual365,
            )
        };
        let simulate = |configs| {
            SimulationBuilder::new(configs).build(
                &store,
                &QuoteStore::new(today),
                &fixings,
                Level::Mid,
            )
        };
        for years in [1, 2] {
            let simulations = simulate(vec![configuration(years)])?;
            let simulation = simulations[&index].simulation().borrow();
            assert!((simulation.path()[0][0].value() - 100.0 / 0.95).abs() < 1e-10);
            if years == 2 {
                assert!((simulation.path()[0][1].value() - 100.0 / 0.86).abs() < 1e-10);
            }
            let competing = vec![configuration(years), configuration(3 - years)];
            assert!(matches!(
                simulate(competing),
                Err(QSError::InvalidValueErr(message)) if message.contains("Duplicate")
            ));
        }
        Ok(())
    }

    #[test]
    fn fixed_and_calibrated_equity_volatility_produce_positive_monthly_spots() -> Result<()> {
        let index = MarketIndex::Equity("SPX".into());
        let fixed_store = setup_store(&index)?;
        let mut calibrated_store = fixed_store.clone();
        add_flat_surface(&mut calibrated_store, &index, 0.2);
        let quotes = QuoteStore::new(reference_date());
        let fixings = spot_fixing(&index);
        let fixed = ModelConfiguration::BrownianMotion {
            parameter_source: ParameterSource::Fixed(LognormalModelParameters::new(0.2)),
            dividend_rate: None,
        };
        for (model, store) in [
            (fixed, fixed_store),
            (calibrated_equity_model(&index), calibrated_store),
        ] {
            let builder = SimulationBuilder::new(vec![spec(&index, model)]);
            let simulations = builder.build(&store, &quotes, &fixings, Level::Mid)?;
            let simulation = simulations[&index].simulation().borrow();
            assert_eq!(simulation.n_paths(), 25);
            assert_eq!(simulation.path().len(), 25);
            assert_eq!(simulation.dates().len(), 24);
            for path in simulation.path() {
                assert_eq!(path.len(), 24);
                assert!(path
                    .iter()
                    .all(|spot| spot.value().is_finite() && spot.value() > 0.0));
            }
        }
        Ok(())
    }

    #[test]
    fn fixed_volatility_gaussian_models_generate_monthly_short_rates() -> Result<()> {
        let index = MarketIndex::SOFR;
        let store = setup_store(&index)?;
        let quotes = QuoteStore::new(reference_date());
        let fixings = FixingStore::default();
        let volatility = ParameterSource::Fixed(GaussianRateModelParameters::new(0.01));
        for model in [
            ModelConfiguration::HullWhite {
                alpha: 0.1,
                parameter_source: volatility.clone(),
            },
            ModelConfiguration::LGM {
                lambda: 0.05,
                parameter_source: volatility,
            },
        ] {
            let builder = SimulationBuilder::new(vec![spec(&index, model)]);
            let simulations = builder.build(&store, &quotes, &fixings, Level::Mid)?;
            let simulation = simulations[&index].simulation().borrow();
            assert_eq!(simulation.n_paths(), 25);
            assert_eq!(simulation.path().len(), 25);
            assert_eq!(simulation.dates().len(), 24);
            assert!(simulation.dt() > 0.0);
            for path in simulation.path() {
                assert_eq!(path.len(), 24);
                for rate in path {
                    assert!(
                        (rate.value() - 0.03).abs() < 0.05,
                        "unexpected short rate {}",
                        rate.value()
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn calibrated_asset_model_requires_constructed_volatility_market() -> Result<()> {
        let index = MarketIndex::Equity("SPX".into());
        let store = setup_store(&index)?;
        let quotes = QuoteStore::new(reference_date());
        let builder = SimulationBuilder::new(vec![spec(&index, calibrated_equity_model(&index))]);

        // Missing spot and missing surface are independent input failures.
        assert!(matches!(
            builder.build(&store, &quotes, &FixingStore::default(), Level::Mid),
            Err(QSError::NotFoundErr(message)) if message.contains("fixings data")
        ));
        assert!(matches!(
            builder.build(&store, &quotes, &spot_fixing(&index), Level::Mid),
            Err(QSError::NotFoundErr(message)) if message.contains("Volatility surface")
        ));
        Ok(())
    }

    #[test]
    fn simulation_configuration_serde_round_trip() -> Result<()> {
        let json = r#"{
            "market_index": "SOFR",
            "model": {
                "HullWhite": {
                    "alpha": 0.1,
                    "parameter_source": { "Fixed": { "sigma": 0.01 } }
                }
            },
            "horizon": "5Y"
        }"#;
        let parsed: SimulationConfiguration =
            serde_json::from_str(json).map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
        assert_eq!(parsed.n_paths(), 1000);
        assert_eq!(parsed.seed(), 42);
        assert_eq!(parsed.market_index(), &MarketIndex::SOFR);
        let round =
            serde_json::to_string(&parsed).map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
        let reparsed: SimulationConfiguration =
            serde_json::from_str(&round).map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
        assert_eq!(reparsed.horizon(), parsed.horizon());
        Ok(())
    }

    #[test]
    fn calibrated_configuration_uses_explicit_section_names() -> Result<()> {
        let json = r#"{
            "market_index": "SOFR",
            "model": {
                "HullWhite": {
                    "alpha": 0.1,
                    "parameter_source": {
                        "Calibrated": {
                            "source": { "Surface": { "market_index": "SOFR" } },
                            "calibration_basket": {
                                "expiries": ["1Y", "2Y"],
                                "tenors": ["3M"],
                                "strike": "Atm"
                            }
                        }
                    }
                }
            },
            "horizon": "5Y"
        }"#;
        let parsed: SimulationConfiguration =
            serde_json::from_str(json).map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
        let ModelConfiguration::HullWhite {
            parameter_source: ParameterSource::Calibrated(calibration),
            ..
        } = parsed.model()
        else {
            return Err(QSError::UnexpectedErr(
                "expected calibrated Hull-White configuration".into(),
            ));
        };
        assert_eq!(
            calibration.calibration_basket().expiries().map(<[_]>::len),
            Some(2)
        );
        assert_eq!(
            calibration.calibration_basket().tenors().map(<[_]>::len),
            Some(1)
        );
        assert_eq!(calibration.calibration_basket().strike(), Some(Strike::ATM));

        let ambiguous_name = json.replace("calibration_basket", "basket");
        assert!(serde_json::from_str::<SimulationConfiguration>(&ambiguous_name).is_err());
        let ambiguous_source = json.replace("parameter_source", "parameters");
        assert!(serde_json::from_str::<SimulationConfiguration>(&ambiguous_source).is_err());
        Ok(())
    }
}
