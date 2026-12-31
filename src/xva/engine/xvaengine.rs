//! Valuation adjustments for collateralized netting sets.
//!
//! The domestic discount curve sets the time scale for joint interest rate and
//! foreign exchange scenarios. Survival probabilities and funding spreads retain
//! the day-count conventions of their respective market curves.

use std::collections::HashMap;

use super::{
    configuration::{LGMModelConfig, XVAEngineConfig},
    execution::XVAExecution,
    volatilityrisk::VolatilityRisk,
};
use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    core::{
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            constructedelementstore::ConstructedElementStore,
            marketdata::{MarketDataProvider, MarketDataRequest},
            marketrequesttypes::{discountrequest::DiscountRequest, fxrequest::FXRequest},
        },
        pillars::Pillars,
        pricingcontext::PricingContext,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    math::interpolation::interpolator::Interpolator,
    models::{
        hullwhite::hullwhitemodel::HullWhite,
        lgm::{
            lgmcomponents::{LGMFXModel, LGMRateModel},
            lgmmarketmodel::LGMMarketModel,
        },
        modelconfiguration::{GaussianRateParameterSource, ParameterSource},
    },
    quotes::{fixingstore::FixingStore, quote::Level, quoteselector::QuoteSelector},
    rates::yieldtermstructure::{
        discounttermstructure::DiscountTermStructure,
        interestratestermstructure::InterestRatesTermStructure,
    },
    time::{date::Date, daycounter::DayCounter, enums::TimeUnit, schedule::MakeSchedule},
    utils::errors::{QSError, Result},
    volatility::calibration::modelcalibration::CalibrationSource,
    xva::{
        aggregation::{
            aggregator::XVAAggregatorFactory,
            credit::{CVAFactory, CreditCurveCVAFactory},
            funding::{FVAFactory, FundingCurveFVAFactory},
        },
        claims::contingentclaim::ContingentClaim,
        netting::{csa::CSATerms, nettingset::NettingSet},
        processors::{
            exposureevaluator::{
                evaluate_with_margin, ExposureResult, ModelCallback, VariationMarginSimulation,
                XVAModelSetup,
            },
            fixingpreprocessor::FixingPreprocessor,
            marketmodel::MarketModel,
            preprocessorexecutor::{PreprocessorExecutor, SimulationRequest},
        },
    },
};

/// First-order change in CVA for a 1 bp increase in a single CDS par spread.
#[derive(Debug)]
pub struct CDSSpreadSensitivity {
    netting_set: String,
    quote: String,
    currency: Currency,
    amount_per_bp: f64,
}

impl CDSSpreadSensitivity {
    /// Netting set whose exposures are adjusted.
    #[must_use]
    pub fn netting_set(&self) -> &str {
        &self.netting_set
    }

    /// Original CDS par-spread quote identifier.
    #[must_use]
    pub fn quote(&self) -> &str {
        &self.quote
    }

    /// Reporting currency of the adjustment.
    #[must_use]
    pub const fn currency(&self) -> Currency {
        self.currency
    }

    /// First-order change in the reporting currency per basis point.
    #[must_use]
    pub const fn amount_per_bp(&self) -> f64 {
        self.amount_per_bp
    }
}

/// High-level XVA engine.
///
/// Takes a fully initialised [`PricingContext`] (with bootstrapped curves)
/// and an [`XVAEngineConfig`] to produce exposure cubes, XVA values and first
/// sensitivities. Supported simulations prepare and reuse a native path program
/// inside this engine. Other layouts capture each path and execute native gradients.
///
/// [`Self::run`] accepts a mutable map of netting-set identifiers to
/// [`NettingSet`] values, each constructed with CSA terms; it does not accept
/// raw trades. Curves are rebuilt from node snapshots with `LogLinear`
/// interpolation. Deterministic system-curve discount factors applied to XVA
/// aggregators are frozen `f64` inputs and contribute no AD discounting risk.
///
/// The domestic discount curve determines the model year fractions. Each
/// simulated curve retains its dated discount factors, while interpolation
/// and volatility calibration use the domestic time scale. Credit and funding
/// curves use their own day counts. Coupon accruals follow the contract.
pub struct XVAEngine {
    setup: InternalModelSetup,
    /// Snapshots of the bootstrapped credit (survival) curves, keyed by
    /// [`MarketIndex::Credit`]. Used to build per-counterparty CVA
    /// aggregators when a netting set's CSA references a credit curve.
    credit_curves: HashMap<MarketIndex, CreditCurveSnapshot>,
    /// Snapshots of every bootstrapped discount curve in the context, keyed
    /// by index. Used to derive per-counterparty funding spreads when a
    /// netting set's CSA references a funding curve.
    funding_curves: HashMap<MarketIndex, CurveSnapshot>,
    execution: Option<XVAExecution>,
    execution_key: Option<String>,
    code_reused: bool,
}

/// Exposure dates and per-netting-set adjustments resolved for a single valuation.
struct XVARunInputs {
    dates: Vec<Date>,
    factories: HashMap<String, Vec<Box<dyn XVAAggregatorFactory>>>,
    margins: HashMap<String, VariationMarginSimulation>,
}

impl XVAEngine {
    /// Creates a new engine from an initialised [`PricingContext`].
    ///
    /// Snapshots the f64 curve data from every discount curve referenced in
    /// `config.model_configs`. The initialized context supplies the
    /// bootstrapped curves and constructed volatility surfaces or cubes.
    /// `Calibrated` model configurations are calibrated during construction.
    ///
    /// # Errors
    /// Returns an error if a required discount curve, volatility surface or
    /// cube is missing, a required curve lacks nodes or a day count, the
    /// domestic model is missing, or calibration fails.
    pub fn new(context: &PricingContext, config: XVAEngineConfig) -> Result<Self> {
        Self::from_market(
            context,
            context.constructed_elements(),
            context.quote_store(),
            config,
        )
    }

    /// Creates an XVA engine using an independent market-data provider.
    ///
    /// Model curves, credit and funding curves are requested without generating
    /// preconfigured Monte Carlo simulations. Volatility markets are requested
    /// only when a model calibrates to them.
    ///
    /// # Errors
    /// Returns an error when market construction or model calibration fails.
    pub fn with_market_provider(
        context: &PricingContext,
        provider: &(impl MarketDataProvider + QuoteSelector),
        config: XVAEngineConfig,
    ) -> Result<Self> {
        let mut requests: Vec<_> = context
            .curve_configurations()
            .iter()
            .map(|configuration| ConstructedElementRequest::DiscountCurve {
                market_index: configuration.market_index().clone(),
            })
            .chain(
                context
                    .credit_curve_configurations()
                    .iter()
                    .map(|configuration| ConstructedElementRequest::CreditCurve {
                        market_index: configuration.market_index().clone(),
                    }),
            )
            .collect();
        for model in config.model_configs() {
            if let Some(ParameterSource::Calibrated(calibration)) = model.parameter_source() {
                requests.push(match calibration.source() {
                    CalibrationSource::Surface { market_index } => {
                        ConstructedElementRequest::VolatilitySurface {
                            market_index: market_index.clone(),
                        }
                    }
                    CalibrationSource::Cube { market_index } => {
                        ConstructedElementRequest::VolatilityCube {
                            market_index: market_index.clone(),
                        }
                    }
                });
            }
        }
        let market = provider.handle_request(
            &MarketDataRequest::default().with_constructed_elements_request(requests),
        )?;
        Self::from_market(context, market.constructed_elements(), provider, config)
    }

    /// Builds the XVA market setup from resolved curves and configured model parameters.
    fn from_market(
        context: &PricingContext,
        store: &ConstructedElementStore,
        selector: &impl QuoteSelector,
        config: XVAEngineConfig,
    ) -> Result<Self> {
        let funding_curves = Self::snapshot_discount_curves(store)?;
        let domestic_index = context.base_index();
        let day_counter = funding_curves
            .get(domestic_index)
            .filter(|_| config.model_configs().iter().any(|mc| mc.market_index() == domestic_index))
            .ok_or_else(|| {
                QSError::NotFoundErr(format!(
                    "XVA requires a model and discount curve nodes for the domestic index {domestic_index}"
                ))
            })?
            .day_counter;

        let mut curves = HashMap::new();
        let mut model_params = HashMap::new();
        // Drivers supply the volatility schedule of each derived curve.
        let base_models = config
            .model_configs()
            .iter()
            .filter(|mc| mc.driver().is_none());
        let derived_models = config
            .model_configs()
            .iter()
            .filter(|mc| mc.driver().is_some());
        for mc in base_models.chain(derived_models) {
            let index = mc.market_index();
            let mut snapshot = funding_curves
                .get(index)
                .ok_or_else(|| {
                    QSError::NotFoundErr(format!("Missing discount curve nodes for {index}"))
                })?
                .clone();
            // The common model time must describe the same calendar date on every curve.
            snapshot.day_counter = day_counter;
            let params = if let Some(driver) = mc.driver() {
                Self::derived_parameters(mc, driver, &model_params)?
            } else {
                Self::model_parameters(store, selector, context.quote_level(), mc, &snapshot)?
            };
            curves.insert(index.clone(), snapshot);
            model_params.insert(index.clone(), params);
        }

        // Snapshot FX spots from the FXStore.
        let mut fx_spots = HashMap::new();
        let fx_store = context.fx_store();
        let domestic = context.base_currency();
        for fx_cfg in config.fx_configs() {
            if !(-1.0..=1.0).contains(&fx_cfg.rho())
                || fx_cfg.foreign_currency() == domestic
                || fx_spots.contains_key(&fx_cfg.foreign_currency())
            {
                return Err(QSError::InvalidValueErr(format!(
                    "expected a distinct foreign currency and rate/FX correlation in [-1, 1] for {}",
                    fx_cfg.foreign_currency()
                )));
            }
            // Get rate as: 1 foreign = X domestic (e.g. 1 CLP = 0.00111 USD)
            let rate = fx_store
                .get_fx_rate(fx_cfg.foreign_currency(), domestic)
                .map_err(|_| {
                    QSError::NotFoundErr(format!(
                        "FX spot not found for {}/{}",
                        fx_cfg.foreign_currency(),
                        domestic
                    ))
                })?;
            fx_spots.insert(fx_cfg.foreign_currency(), rate.value());
        }

        let credit_curves = Self::snapshot_credit_curves(store)?;

        Ok(Self {
            setup: InternalModelSetup {
                curves,
                model_params,
                configuration: config,
                fx_spots,
                domestic_currency: domestic,
                domestic_index: domestic_index.clone(),
                reference_date: context.evaluation_date(),
                day_counter,
                requests: Vec::new(), // filled in run()
                fixing_store: context.fixing_store().clone(),
            },
            execution: None,
            execution_key: None,
            code_reused: false,
            credit_curves,
            funding_curves,
        })
    }

    /// Runs the full XVA pipeline.
    ///
    /// Builds a [`PreprocessorExecutor`] with preprocessing steps (fixing resolution),
    /// runs it on changed netting-set bindings, then evaluates the owned native
    /// path program for supported layouts. Other layouts capture each path and
    /// execute compiled gradients in parallel.
    ///
    /// Each [`NettingSet`] carries its own [`CSATerms`]
    /// (collateral discounting plus credit/funding parameters), from which the
    /// per-client CVA and FVA aggregators are built.
    ///
    /// # Errors
    /// Returns an error if any netting set lacks CSA terms, or if simulation
    /// or evaluation fails.
    pub fn run(
        &mut self,
        netting_sets: &mut HashMap<String, NettingSet>,
    ) -> Result<ExposureResult> {
        let key = XVAExecution::binding_key(netting_sets);
        if key.is_some() && key == self.execution_key {
            if let Some(execution) = &self.execution {
                return execution.evaluate();
            }
        }
        // Native path preparation also avoids repeated per-path capture in small runs.
        if key.is_some() {
            self.prepare(netting_sets)?;
            if let Some(execution) = &self.execution {
                return execution.evaluate();
            }
        }
        let inputs = self.prepare_run(netting_sets)?;
        let trades = netting_sets
            .iter()
            .map(|(id, set)| (id.clone(), set.claims()))
            .collect::<HashMap<_, _>>();
        evaluate_with_margin(
            &inputs.dates,
            &trades,
            &inputs.factories,
            &inputs.margins,
            &self.setup,
        )
    }

    /// Runs XVA and separately projects survival-level derivatives to CDS CS01.
    ///
    /// The credit calibration matrix must use decimal par spreads. Exposure,
    /// system discount factors, recovery and funding are held fixed. Flat
    /// credit spreads have no CDS quote mapping and contribute no CS01 rows.
    ///
    /// # Errors
    /// Propagates valuation failures and rejects missing or invalid credit
    /// calibration data or survival derivatives for a requested curve.
    pub fn run_with_cs01(
        &mut self,
        netting_sets: &mut HashMap<String, NettingSet>,
    ) -> Result<(ExposureResult, Vec<CDSSpreadSensitivity>)> {
        let result = self.run(netting_sets)?;
        let derivatives = result
            .sensitivities()
            .unwrap_or_default()
            .iter()
            .map(|(name, value)| (name.as_str(), *value))
            .collect::<HashMap<_, _>>();
        let mut projected = Vec::new();
        let mut ordered_sets: Vec<_> = netting_sets.iter().collect();
        ordered_sets.sort_by_key(|(name, _)| *name);
        for (name, set) in ordered_sets {
            let Some(index) = set.csa_terms().and_then(CSATerms::credit_index) else {
                continue;
            };
            let curve = self
                .credit_curves
                .get(index)
                .ok_or_else(|| QSError::NotFoundErr(format!("credit curve {index}")))?;
            projected.extend(
                curve
                    .project_cs01(name, self.setup.domestic_currency, &derivatives)
                    .map_err(|error| error.context(format!("CS01 for {name} on {index}")))?,
            );
        }
        Ok((result, projected))
    }

    /// Prepares the existing engine's path calculation for repeated execution.
    ///
    /// `run` returns the same cubes, adjustment values and sensitivity labels.
    /// Mutated claims or CSA terms invalidate the binding. Supported simulations
    /// prepare on first use; an explicit call moves that cost before `run`.
    ///
    /// # Errors
    /// Rejects unsupported scripted/path-dependent claims and propagates market,
    /// preprocessing and native compilation errors.
    pub fn prepare(&mut self, netting_sets: &mut HashMap<String, NettingSet>) -> Result<()> {
        if XVAExecution::binding_key(netting_sets).is_none() {
            return Err(QSError::NotImplementedErr(
                "prepared XVA claim strategy".into(),
            ));
        }
        let inputs = self.prepare_run(netting_sets)?;
        let trades = netting_sets
            .iter()
            .map(|(id, set)| (id.clone(), set.claims()))
            .collect::<HashMap<_, _>>();
        let execution = XVAExecution::prepare(
            &inputs.dates,
            &trades,
            &inputs.factories,
            &inputs.margins,
            &self.setup,
            self.execution.as_ref(),
        )?;
        self.code_reused = self
            .execution
            .as_ref()
            .is_some_and(|old| execution.shares_code_with(old));
        self.execution = Some(execution);
        self.execution_key = XVAExecution::binding_key(netting_sets);
        Ok(())
    }

    /// Refreshes market snapshots and calibration, retaining compatible native code.
    ///
    /// The next preparation or `run` refreshes coefficients and their quote
    /// Jacobian. No numerical binding from the previous market is evaluated.
    ///
    /// # Errors
    /// Propagates construction and calibration errors from the current context.
    pub fn update_market(&mut self, context: &PricingContext) -> Result<()> {
        let mut refreshed = Self::new(context, self.setup.configuration.clone())?;
        refreshed.execution = self.execution.take();
        *self = refreshed;
        Ok(())
    }

    /// Whether the latest preparation reused an earlier machine-code allocation.
    #[must_use]
    pub const fn preparation_reused_code(&self) -> bool {
        self.code_reused
    }

    /// Resolves claims, simulation dates, collateral and adjustment factories for one binding.
    fn prepare_run(
        &mut self,
        netting_sets: &mut HashMap<String, NettingSet>,
    ) -> Result<XVARunInputs> {
        for netting_set in netting_sets.values() {
            if let Some(csa) = netting_set.csa_terms() {
                csa.validate()?;
            }
        }
        let fixings = FixingPreprocessor::new(
            self.setup.reference_date,
            self.setup.day_counter,
            self.setup.fixing_store.clone(),
        );
        let inspector = PreprocessorExecutor::new().with_preprocessor(Box::new(fixings));

        // Request indices must be independent of the order of the hash map.
        let mut ordered_sets = netting_sets.iter_mut().collect::<Vec<_>>();
        ordered_sets.sort_by_key(|(id, _)| *id);
        self.setup.requests = inspector.prepare_requests(ordered_sets)?;

        // LGM skips unknown curves, so check the resolved discount indices before simulation.
        for request in &self.setup.requests {
            if let Some(discount_request) = request.discount_request() {
                let index = discount_request.market_index();
                if !self.setup.curves.contains_key(&index) {
                    return Err(QSError::NotFoundErr(format!(
                        "Discount curve {index} resolved by a CSA discount policy is not \
                         configured in the XVA engine; add an LGMModelConfig (and bootstrap \
                         the curve) for it"
                    )));
                }
            }
        }

        let max_maturity = netting_sets
            .values()
            .flat_map(|netting_set| netting_set.claims().iter())
            .map(ContingentClaim::payment_date)
            .max()
            .map_or_else(|| self.setup.reference_date.advance(1, TimeUnit::Years), Ok)?;

        let schedule = MakeSchedule::new(self.setup.reference_date, max_maturity)
            .with_frequency(self.setup.configuration.frequency())
            .build()?;
        let sim_dates = schedule.dates().clone();
        let margins = self.build_variation_margin_requests(netting_sets, &sim_dates)?;

        // Discount exposure at each simulation date to the valuation date on the
        // domestic curve. These fixed factors contribute no rate sensitivity.
        let system_curve = self
            .setup
            .curves
            .get(&self.setup.domestic_index)
            .ok_or_else(|| {
                QSError::NotFoundErr(format!(
                    "System (base) discount curve {} not configured in the XVA engine",
                    self.setup.domestic_index
                ))
            })?;
        let system_ts = DiscountTermStructure::<f64>::new(
            system_curve.dates.clone(),
            system_curve.discount_factors.clone(),
            system_curve.day_counter,
            system_curve.interpolator,
            true,
        )?;
        let system_dfs: Vec<f64> = sim_dates
            .iter()
            .map(|d| system_ts.discount_factor(*d))
            .collect::<Result<Vec<f64>>>()?;

        let mut factories = HashMap::new();
        for (id, netting_set) in netting_sets.iter() {
            let csa = netting_set.csa_terms().ok_or_else(|| {
                QSError::InvalidValueErr(format!(
                    "Netting set '{id}' has no CSA terms; build it with NettingSet::with_csa_terms"
                ))
            })?;

            let cva_factory = self.build_cva_factory(id, csa, &system_dfs)?;
            let fva_factory = self.build_fva_factory(id, csa, &system_ts, &system_dfs)?;

            factories.insert(id.clone(), vec![cva_factory, fva_factory]);
        }

        Ok(XVARunInputs {
            dates: sim_dates,
            factories,
            margins,
        })
    }

    /// Builds collateral remuneration requests for netting sets with variation margin enabled.
    fn build_variation_margin_requests(
        &mut self,
        netting_sets: &HashMap<String, NettingSet>,
        dates: &[Date],
    ) -> Result<HashMap<String, VariationMarginSimulation>> {
        let mut margins = HashMap::new();
        for (id, ns) in netting_sets {
            let Some(csa) = ns.csa_terms().filter(|terms| terms.variation_margin()) else {
                continue;
            };
            let collateral_index = csa.collateral_index();
            let collateral_currency = csa.collateral_currency();
            if !self.setup.curves.contains_key(collateral_index) {
                return Err(QSError::NotFoundErr(format!(
                    "Netting set '{id}' requires simulated CSA remuneration curve {collateral_index}"
                )));
            }
            let fx_request_index = if collateral_currency == self.setup.domestic_currency {
                None
            } else {
                if !self.setup.fx_spots.contains_key(&collateral_currency) {
                    return Err(QSError::NotFoundErr(format!(
                        "Netting set '{id}' requires an FX model for collateral currency {collateral_currency}"
                    )));
                }
                let slot = self.setup.requests.len();
                self.setup.requests.push(
                    SimulationRequest::default()
                        .with_fx_request(FXRequest::single(collateral_currency)),
                );
                Some(slot)
            };
            let accrual_request_indices = dates
                .iter()
                .skip(1)
                .map(|&date| {
                    let slot = self.setup.requests.len();
                    let mut request = SimulationRequest::default().with_discount_request(
                        DiscountRequest::new(collateral_index.clone(), date),
                    );
                    request.set_expiration_date(Some(date));
                    self.setup.requests.push(request);
                    slot
                })
                .collect();
            margins.insert(
                id.clone(),
                VariationMarginSimulation::new(
                    csa.clone(),
                    accrual_request_indices,
                    fx_request_index,
                ),
            );
        }
        Ok(margins)
    }

    /// Calibrates the rate factor on the same year fractions used by simulation.
    fn model_parameters(
        store: &ConstructedElementStore,
        selector: &impl QuoteSelector,
        level: Level,
        mc: &LGMModelConfig,
        snapshot: &CurveSnapshot,
    ) -> Result<LGMResolvedParams> {
        let lambda = mc.lambda().ok_or_else(|| {
            QSError::InvalidValueErr(format!(
                "LGMModelConfig for {} must set `lambda` (or use `driver`)",
                mc.market_index()
            ))
        })?;

        let source = mc.parameter_source().ok_or_else(|| {
            QSError::InvalidValueErr(format!(
                "LGMModelConfig for {} must set `parameter_source`",
                mc.market_index()
            ))
        })?;
        let (sigma_schedule, volatility_risk) =
            Self::resolve_sigma_schedule(store, selector, level, source, lambda, snapshot)?;
        Ok(LGMResolvedParams {
            lambda,
            sigma_schedule,
            volatility_risk,
            driver: None,
        })
    }

    /// The derived curve retains its initial basis over the driver's discount
    /// factors and shares the driver's simulated rate shocks.
    fn derived_parameters(
        mc: &LGMModelConfig,
        driver: &MarketIndex,
        resolved: &HashMap<MarketIndex, LGMResolvedParams>,
    ) -> Result<LGMResolvedParams> {
        if mc.lambda().is_some() || mc.parameter_source().is_some() {
            return Err(QSError::InvalidValueErr(format!(
                "LGMModelConfig for {}: `driver` is mutually exclusive with `lambda` and \
                 `parameter_source` because the curve inherits its driver's dynamics",
                mc.market_index()
            )));
        }
        let driver_params = resolved.get(driver).ok_or_else(|| {
            QSError::NotFoundErr(format!(
                "Driver model {driver} for {} must be configured as a non-derived \
                 LGMModelConfig",
                mc.market_index()
            ))
        })?;
        Ok(LGMResolvedParams {
            lambda: driver_params.lambda,
            sigma_schedule: driver_params.sigma_schedule.clone(),
            volatility_risk: None,
            driver: Some(driver.clone()),
        })
    }

    /// Keep the full calibration Jacobian so a quote can affect several intervals.
    fn resolve_sigma_schedule(
        store: &ConstructedElementStore,
        selector: &impl QuoteSelector,
        level: Level,
        source: &GaussianRateParameterSource,
        lambda: f64,
        snapshot: &CurveSnapshot,
    ) -> Result<SigmaResolution> {
        let calibration = match source {
            ParameterSource::Fixed(fixed) => {
                fixed.validate()?;
                return Ok((vec![(0.0, fixed.sigma())], None));
            }
            ParameterSource::Calibrated(calibration) => calibration,
        };
        let curve = DiscountTermStructure::<f64>::new(
            snapshot.dates.clone(),
            snapshot.discount_factors.clone(),
            snapshot.day_counter,
            Interpolator::LogLinear,
            true,
        )?;
        let mut model = HullWhite::new(lambda, &curve);
        model.calibrate_with_configuration(calibration, store, selector, &curve, level)?;
        let volatility = model.vol_func().ok_or_else(|| {
            QSError::UnexpectedErr("Calibration produced no volatility schedule".into())
        })?;
        let quality = model.calibration_quality().ok_or_else(|| {
            QSError::UnexpectedErr("Missing Hull-White calibration records".into())
        })?;
        let jacobian = volatility.ift_sensitivities().ok_or_else(|| {
            QSError::UnexpectedErr("Missing Hull-White volatility sensitivities".into())
        })?;
        let risk = VolatilityRisk::from_calibration(
            store,
            calibration.source(),
            quality.records(),
            volatility.len(),
            jacobian,
        )?;
        Ok((volatility.iter().copied().collect(), Some(risk)))
    }

    /// Keep simulation coordinates separate from the calibration inputs.
    fn snapshot_credit_curves(
        store: &ConstructedElementStore,
    ) -> Result<HashMap<MarketIndex, CreditCurveSnapshot>> {
        let mut snapshots = HashMap::new();
        for (index, element) in store.credit_curves() {
            let curve = element.curve();
            let nodes = curve.nodes().ok_or_else(|| {
                QSError::NotFoundErr(format!("Credit curve {index} has no nodes"))
            })?;
            let (pillar_dates, survivals): (Vec<_>, Vec<_>) = nodes
                .iter()
                .skip(1)
                .map(|(date, survival)| (*date, survival.value()))
                .unzip();
            let labels = pillar_dates
                .iter()
                .map(|date| format!("survival_per_unit.{index}.{date}"))
                .collect();
            snapshots.insert(
                index.clone(),
                CreditCurveSnapshot {
                    pillar_dates,
                    survivals,
                    labels,
                    day_counter: curve.day_counter().ok_or_else(|| {
                        QSError::ValueNotSetErr(format!("Day count for credit curve {index}"))
                    })?,
                    quote_labels: curve.pillar_labels().unwrap_or_default(),
                    survival_jacobian: curve.ift_sensitivities().map(<[Vec<f64>]>::to_vec),
                },
            );
        }
        Ok(snapshots)
    }

    /// Retains each funding curve's day count for the annualization of its
    /// forward spreads over the domestic discount curve.
    fn snapshot_discount_curves(
        store: &ConstructedElementStore,
    ) -> Result<HashMap<MarketIndex, CurveSnapshot>> {
        let mut snapshots = HashMap::new();
        for (index, element) in store.discount_curves() {
            let borrowed = element.curve();
            let Some(nodes) = borrowed.nodes() else {
                continue;
            };
            snapshots.insert(
                index.clone(),
                CurveSnapshot {
                    dates: nodes.iter().map(|(d, _)| *d).collect(),
                    discount_factors: nodes.iter().map(|(_, v)| v.value()).collect(),
                    day_counter: borrowed.day_counter().ok_or_else(|| {
                        QSError::ValueNotSetErr(format!("Day count for discount curve {index}"))
                    })?,
                    interpolator: Interpolator::LogLinear,
                    pillar_labels: borrowed.pillar_labels().unwrap_or_default(),
                    pillar_values: borrowed
                        .pillars()
                        .unwrap_or_default()
                        .iter()
                        .map(|(_, v)| v.value())
                        .collect(),
                    ift_sensitivities: borrowed.ift_sensitivities().map(<[Vec<f64>]>::to_vec),
                },
            );
        }
        Ok(snapshots)
    }

    /// Uses the assigned survival curve and its day count, or the CSA's flat
    /// credit spread on the domestic time scale when no curve is specified.
    fn build_cva_factory(
        &self,
        id: &str,
        csa: &CSATerms,
        system_dfs: &[f64],
    ) -> Result<Box<dyn XVAAggregatorFactory>> {
        let Some(credit_index) = csa.credit_index() else {
            return Ok(Box::new(CVAFactory::new(
                csa.credit_spread(),
                csa.recovery(),
                self.setup.n_paths(),
                self.setup.day_counter,
                Some(system_dfs.to_vec()),
            )));
        };
        let snapshot = self.credit_curves.get(credit_index).ok_or_else(|| {
            QSError::NotFoundErr(format!(
                "Netting set '{id}' references credit curve {credit_index}, but it \
                 was not bootstrapped in the pricing context"
            ))
        })?;
        Ok(Box::new(CreditCurveCVAFactory::new(
            snapshot.pillar_dates.clone(),
            snapshot.survivals.clone(),
            snapshot.labels.clone(),
            csa.recovery(),
            self.setup.n_paths(),
            snapshot.day_counter,
            Some(system_dfs.to_vec()),
        )))
    }

    /// Adds the CSA spread curve to the assigned funding curve. With no
    /// funding curve, the CSA supplies either dated spreads or a flat spread.
    fn build_fva_factory(
        &self,
        id: &str,
        csa: &CSATerms,
        system_ts: &DiscountTermStructure<f64>,
        system_dfs: &[f64],
    ) -> Result<Box<dyn XVAAggregatorFactory>> {
        let spread_curve = csa.funding_spread_curve();
        if let Some(funding_index) = csa.funding_index() {
            let snapshot = self.funding_curves.get(funding_index).ok_or_else(|| {
                QSError::NotFoundErr(format!(
                    "Netting set '{id}' references funding curve {funding_index}, but it was \
                     not bootstrapped in the pricing context"
                ))
            })?;
            let funding_ts = DiscountTermStructure::<f64>::new(
                snapshot.dates.clone(),
                snapshot.discount_factors.clone(),
                snapshot.day_counter,
                snapshot.interpolator,
                true,
            )?;
            // Forward funding spreads over the system curve, one per
            // funding-curve node bucket (assigned to the bucket's right
            // endpoint).
            let dc = snapshot.day_counter;
            let ref_date = self.setup.reference_date;
            let mut pillar_dates = Vec::new();
            let mut pillar_spreads = Vec::new();
            let mut prev = ref_date;
            for date in snapshot.dates.iter().filter(|d| **d > ref_date) {
                let dt = dc.year_fraction(prev, *date);
                if dt <= 0.0 {
                    continue;
                }
                let fwd_df_funding =
                    funding_ts.discount_factor(*date)? / funding_ts.discount_factor(prev)?;
                let fwd_df_system =
                    system_ts.discount_factor(*date)? / system_ts.discount_factor(prev)?;
                pillar_spreads.push((fwd_df_system / fwd_df_funding).ln() / dt);
                pillar_dates.push(*date);
                prev = *date;
            }
            let labels = pillar_dates
                .iter()
                .map(|date| format!("derived_forward_spread_per_unit.{funding_index}.{date}"))
                .collect();
            Ok(Box::new(FundingCurveFVAFactory::new(
                pillar_dates,
                pillar_spreads,
                labels,
                spread_curve.cloned(),
                self.setup.n_paths(),
                dc,
                Some(system_dfs.to_vec()),
            )))
        } else if let Some(curve) = spread_curve {
            Ok(Box::new(FundingCurveFVAFactory::from_spread_curve(
                curve.clone(),
                self.setup.n_paths(),
                Some(system_dfs.to_vec()),
            )))
        } else {
            Ok(Box::new(FVAFactory::new(
                csa.funding_spread(),
                self.setup.n_paths(),
                self.setup.day_counter,
                Some(system_dfs.to_vec()),
            )))
        }
    }
}

/// Snapshot of f64 curve data extracted from the `PricingContext`.
/// Each rayon thread uses this to build a thread-local `Recorded` curve.
#[derive(Clone)]
struct CurveSnapshot {
    dates: Vec<Date>,
    discount_factors: Vec<f64>,
    day_counter: DayCounter,
    interpolator: Interpolator,
    pillar_labels: Vec<String>,
    pillar_values: Vec<f64>,
    /// Bootstrap IFT matrix `d(DF_i)/d(quote_j)`. When present, the rebuilt
    /// per-thread curve connects its discount factors to the quote pillar
    /// leaves so the AAD pass yields dXVA/dquote sensitivities.
    ift_sensitivities: Option<Vec<Vec<f64>>>,
}

/// Snapshot of a bootstrapped credit (survival) curve. The reference-date
/// node (`S = 1`) is excluded.
#[derive(Clone)]
struct CreditCurveSnapshot {
    pillar_dates: Vec<Date>,
    survivals: Vec<f64>,
    labels: Vec<String>,
    day_counter: DayCounter,
    quote_labels: Vec<String>,
    survival_jacobian: Option<Vec<Vec<f64>>>,
}

impl CreditCurveSnapshot {
    /// Apply the chain rule across survival pillars for each CDS quote.
    /// Multiply the derivative with respect to the decimal spread by 0.0001 for a 1 bp move.
    fn project_cs01(
        &self,
        netting_set: &str,
        currency: Currency,
        derivatives: &HashMap<&str, f64>,
    ) -> Result<Vec<CDSSpreadSensitivity>> {
        let matrix = self
            .survival_jacobian
            .as_ref()
            .ok_or_else(|| QSError::ValueNotSetErr("CDS calibration Jacobian".into()))?;
        if self.quote_labels.is_empty()
            || self.labels.is_empty()
            || matrix.len() != self.labels.len()
            || matrix.iter().any(|row| {
                row.len() != self.quote_labels.len() || row.iter().any(|value| !value.is_finite())
            })
        {
            return Err(QSError::InvalidValueErr(
                "invalid survival-to-CDS Jacobian".into(),
            ));
        }
        let mut amounts = vec![0.0; self.quote_labels.len()];
        for (label, row) in self.labels.iter().zip(matrix) {
            let key = format!("{netting_set}.CVA.{label}");
            let risk = derivatives
                .get(key.as_str())
                .ok_or(QSError::NotFoundErr(key))?;
            for (amount, &slope) in amounts.iter_mut().zip(row) {
                *amount = slope.mul_add(*risk, *amount);
            }
        }
        if amounts.iter().any(|amount| !amount.is_finite()) {
            return Err(QSError::InvalidValueErr(
                "non-finite CDS sensitivity".into(),
            ));
        }
        Ok(self
            .quote_labels
            .iter()
            .zip(amounts)
            .map(|(quote, amount)| CDSSpreadSensitivity {
                netting_set: netting_set.to_owned(),
                quote: quote.clone(),
                currency,
                amount_per_bp: amount * 0.0001,
            })
            .collect())
    }
}

/// Interval start times in years and annualized rate volatilities, with quote
/// sensitivities when the schedule comes from calibration.
type SigmaResolution = (Vec<(f64, f64)>, Option<VolatilityRisk>);

/// Resolved LGM mean reversion and piecewise-constant short-rate volatilities.
#[derive(Clone)]
struct LGMResolvedParams {
    lambda: f64,
    sigma_schedule: Vec<(f64, f64)>,
    volatility_risk: Option<VolatilityRisk>,
    /// A derived curve shares its driver's rate factor and recorded schedule.
    driver: Option<MarketIndex>,
}

impl LGMResolvedParams {
    /// Fixed volatilities remain constants. Calibrated models share one input per quote.
    fn recorded_schedule(&self, all_leaves: &mut Vec<(String, Recorded)>) -> Vec<(f64, Recorded)> {
        let mut schedule: Vec<_> = self
            .sigma_schedule
            .iter()
            .map(|&(start, sigma)| (start, Recorded::scalar(sigma)))
            .collect();
        if let Some(risk) = &self.volatility_risk {
            risk.record(&mut schedule, all_leaves);
        }
        schedule
    }
}

impl CurveSnapshot {
    /// Rebuilds the worker curve, sharing each direct discount with its AD input.
    fn build_recorded_curve(&self) -> Result<DiscountTermStructure<Recorded>> {
        let mut discounts: Vec<_> = self
            .discount_factors
            .iter()
            .copied()
            .map(Recorded::scalar)
            .collect();
        if discounts.is_empty() || self.pillar_labels.len() != self.pillar_values.len() {
            return Err(QSError::InvalidValueErr(
                "invalid XVA curve or pillar layout".into(),
            ));
        }
        let mut pillars: Vec<_> = self
            .pillar_values
            .iter()
            .copied()
            .map(Recorded::scalar)
            .collect();

        if let Some(matrix) = &self.ift_sensitivities {
            if matrix.len() != discounts.len() - 1
                || matrix.iter().any(|row| row.len() != pillars.len())
            {
                return Err(QSError::InvalidValueErr(
                    "XVA curve needs one sensitivity row per future discount and one column per pillar".into(),
                ));
            }
        } else if !pillars.is_empty() {
            self.connect_direct_discounts(&mut discounts, &mut pillars)?;
        }

        let mut curve = DiscountTermStructure::<Recorded>::new(
            self.dates.clone(),
            discounts,
            self.day_counter,
            self.interpolator,
            true,
        )?;
        if !pillars.is_empty() {
            curve = curve
                .with_pillar_values(pillars)?
                .with_pillar_labels(self.pillar_labels.clone())?;
        }
        if let Some(matrix) = &self.ift_sensitivities {
            curve = curve.with_ift_sensitivities(matrix.clone())?;
            curve.register_pillars();
        }
        Ok(curve)
    }

    /// Direct grids can label all nodes or just future ones. Keep a quoted
    /// origin as a reportable input with zero sensitivity. Re-registering the
    /// pillars after sharing would disconnect the discounts from those inputs.
    fn connect_direct_discounts(
        &self,
        discounts: &mut [Recorded],
        pillars: &mut [Recorded],
    ) -> Result<()> {
        let includes_origin = pillars.len() == discounts.len();
        let future_start = usize::from(includes_origin);
        let first_labelled_node = usize::from(!includes_origin);
        if self.pillar_values != self.discount_factors[first_labelled_node..] {
            return Err(QSError::InvalidValueErr(
                "XVA pillars differing from direct discount nodes require a sensitivity matrix"
                    .into(),
            ));
        }
        pillars.iter_mut().for_each(Recorded::register_input);
        discounts[1..].copy_from_slice(&pillars[future_start..]);
        Ok(())
    }
}

/// Internal model setup implementing `XVAModelSetup`.
struct InternalModelSetup {
    curves: HashMap<MarketIndex, CurveSnapshot>,
    model_params: HashMap<MarketIndex, LGMResolvedParams>,
    configuration: XVAEngineConfig,
    fx_spots: HashMap<Currency, f64>,
    domestic_currency: Currency,
    domestic_index: MarketIndex,
    reference_date: Date,
    day_counter: DayCounter,
    requests: Vec<SimulationRequest>,
    fixing_store: FixingStore,
}

impl InternalModelSetup {
    /// Builds the LGM rate models on top of the rebuilt `Recorded` curves and
    /// registers them (plus any derived-curve driver links) on `model`.
    /// Returns separate rate-model instances for FX models to borrow.
    ///
    /// Sigma schedules are built once per base model; derived curves share
    /// their driver's schedule (same capture leaves) so both curves respond to
    /// the same vol quotes.
    fn add_rate_models<'c>(
        &self,
        built_curves: &'c [(MarketIndex, DiscountTermStructure<Recorded>)],
        all_leaves: &mut Vec<(String, Recorded)>,
        model: &mut LGMMarketModel<'c, Recorded>,
    ) -> Result<Vec<(MarketIndex, LGMRateModel<'c, Recorded>)>> {
        let mut schedules: HashMap<MarketIndex, Vec<(f64, Recorded)>> = HashMap::new();
        for (idx, _) in built_curves {
            let params = self.model_params.get(idx).ok_or_else(|| {
                QSError::NotFoundErr(format!("Model config missing for curve {idx:?}"))
            })?;
            if params.driver.is_none() {
                schedules.insert(idx.clone(), params.recorded_schedule(all_leaves));
            }
        }

        let mut fx_rate_models: Vec<(MarketIndex, LGMRateModel<'c, Recorded>)> = Vec::new();
        for (idx, curve) in built_curves {
            let params = self.model_params.get(idx).ok_or_else(|| {
                QSError::NotFoundErr(format!("Model config missing for curve {idx:?}"))
            })?;
            let schedule_key = params.driver.as_ref().unwrap_or(idx);
            let schedule = schedules
                .get(schedule_key)
                .ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "Sigma schedule missing for model {schedule_key} (curve {idx})"
                    ))
                })?
                .clone();
            let rate_model = LGMRateModel::new_piecewise(
                Recorded::scalar(params.lambda),
                schedule.clone(),
                curve,
            )?;
            model.add_curve_model(idx.clone(), rate_model);
            if let Some(d) = &params.driver {
                model.set_curve_driver(idx.clone(), d.clone());
            }

            // If any FX config references this curve's currency, build an extra
            // rate model for the FX model to borrow.
            if !self.configuration.fx_configs().is_empty() {
                let fx_rate =
                    LGMRateModel::new_piecewise(Recorded::scalar(params.lambda), schedule, curve)?;
                fx_rate_models.push((idx.clone(), fx_rate));
            }
        }
        Ok(fx_rate_models)
    }
}

impl XVAModelSetup for InternalModelSetup {
    fn n_paths(&self) -> usize {
        self.configuration.n_paths()
    }

    fn with_model<R>(&self, dates: &[Date], callback: &mut ModelCallback<'_, R>) -> Result<R> {
        // 1. Build Recorded curves and collect leaves.
        let mut built_curves: Vec<(MarketIndex, DiscountTermStructure<Recorded>)> = Vec::new();
        let mut all_leaves: Vec<(String, Recorded)> = Vec::new();

        let mut ordered_curves: Vec<_> = self.curves.iter().collect();
        ordered_curves.sort_by_cached_key(|(index, _)| index.to_string());
        for (idx, snap) in ordered_curves {
            let curve = snap.build_recorded_curve()?;
            let leaves: Vec<(String, Recorded)> = curve
                .pillars()
                .unwrap_or_default()
                .into_iter()
                .map(|(label, &val)| (label, val))
                .collect();
            all_leaves.extend(leaves);
            built_curves.push((idx.clone(), curve));
        }

        // 2. Build rate models for curve_models (moved into the market model)
        //    plus separate instances for FX models to borrow.
        let mut model = LGMMarketModel::new(
            self.domestic_currency,
            self.domestic_index.clone(),
            self.reference_date,
            self.day_counter,
        )
        .with_n_paths(self.n_paths())
        .with_seed(self.configuration.seed());

        let fx_rate_models = self.add_rate_models(&built_curves, &mut all_leaves, &mut model)?;

        // 3. Build FX models from the separate rate model instances.
        //    Find domestic and foreign rate models by index.
        let find_fx_rate = |idx: &MarketIndex| -> Option<usize> {
            fx_rate_models.iter().position(|(i, _)| i == idx)
        };

        for fx_cfg in self.configuration.fx_configs() {
            let dom_pos = find_fx_rate(&self.domestic_index).ok_or_else(|| {
                QSError::NotFoundErr("Domestic rate model not found for FX".into())
            })?;
            // Find the foreign index by currency
            let foreign_index = self
                .model_params
                .keys()
                .find(|idx| {
                    idx.rate_index_details()
                        .is_ok_and(|d| d.currency() == fx_cfg.foreign_currency())
                })
                .ok_or_else(|| {
                    QSError::NotFoundErr("Foreign rate model not found for FX".into())
                })?;
            let for_pos = find_fx_rate(foreign_index).ok_or_else(|| {
                QSError::NotFoundErr("Foreign rate model not found for FX".into())
            })?;

            // SAFETY: dom_pos != for_pos (domestic != foreign currency).
            // We need two simultaneous immutable borrows from the Vec.
            let (dom_rate, for_rate) = if dom_pos < for_pos {
                let (left, right) = fx_rate_models.split_at(for_pos);
                (&left[dom_pos].1, &right[0].1)
            } else {
                let (left, right) = fx_rate_models.split_at(dom_pos);
                (&right[0].1, &left[for_pos].1)
            };

            let spot = *self
                .fx_spots
                .get(&fx_cfg.foreign_currency())
                .ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "FX spot missing for currency {}",
                        fx_cfg.foreign_currency()
                    ))
                })?;

            // Report separate sensitivities to FX spot and volatility.
            let pair = format!("{}{}", fx_cfg.foreign_currency(), self.domestic_currency);
            let spot_leaf = Recorded::new(spot);
            let fx_vol_leaf = Recorded::new(fx_cfg.fx_vol());
            all_leaves.push((format!("FX.{pair}.spot"), spot_leaf));
            all_leaves.push((format!("FX.{pair}.vol"), fx_vol_leaf));

            let fx_model = LGMFXModel::new(
                dom_rate,
                for_rate,
                fx_vol_leaf,
                spot_leaf,
                Recorded::scalar(fx_cfg.rho()),
            );
            model.add_fx_model(fx_cfg.foreign_currency(), fx_model);
        }

        model.set_evaluation_dates(dates.to_vec());
        model.set_requests(self.requests.clone());

        callback(&model, &all_leaves)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::{BTreeMap, HashMap},
        rc::Rc,
    };

    use super::{CreditCurveSnapshot, CurveSnapshot, LGMResolvedParams, XVAEngine};
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
            scalar::Scalar,
        },
        core::{
            elements::curveelement::DiscountCurveElement,
            marketdatahandling::constructedelementstore::ConstructedElementStore, pillars::Pillars,
            pricingcontext::PricingContext, trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        math::interpolation::interpolator::Interpolator,
        models::modelconfiguration::{GaussianRateModelParameters, ParameterSource},
        quotes::{
            fixingstore::FixingStore,
            fxstore::FXStore,
            quote::{Level, Quote, QuoteLevels},
            quotestore::QuoteStore,
        },
        rates::yieldtermstructure::discounttermstructure::DiscountTermStructure,
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
        volatility::{
            calibration::modelcalibration::{CalibrationSource, ModelCalibrationConfiguration},
            cubes::{
                volatilitycubebuilder::VolatilityCubeBuilder,
                volatilitycubeconfiguration::VolatilityCubeConfiguration,
            },
            surfaces::{
                volatilitysurfacebuilder::VolatilitySurfaceBuilder,
                volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
            },
            volatilityindexing::{SmileType, Strike, VolatilityType},
        },
        xva::{
            claims::{
                claimevaluationstrategy::ClaimEvaluationStrategy, contingentclaim::ContingentClaim,
            },
            engine::{
                configuration::{FXModelConfig, LGMModelConfig, XVAEngineConfig},
                execution::XVAExecution,
            },
            netting::{csa::CSATerms, nettingset::NettingSet},
            processors::exposureevaluator::{evaluate_with_margin, ExposureResult, XVAModelSetup},
        },
    };

    #[test]
    fn mixed_curves_use_domestic_model_time_and_retain_funding_day_counts() -> Result<()> {
        let (engine, _, context) = fixture(false, 0.94)?;
        let mut elements = context.constructed_elements().clone();
        let domestic = DiscountTermStructure::<Recorded>::new(
            vec![context.evaluation_date(), Date::new(2027, 1, 1)],
            vec![Recorded::one(), Recorded::scalar(0.92)],
            DayCounter::Actual360,
            Interpolator::LogLinear,
            true,
        )?;
        elements.discount_curves_mut().insert(
            MarketIndex::ESTR,
            DiscountCurveElement::new(MarketIndex::ESTR, Rc::new(RefCell::new(domestic))),
        );
        let context = context
            .with_constructed_elements(elements)
            .with_base_currency(Currency::EUR)
            .with_base_index(MarketIndex::ESTR);
        assert!(matches!(
            XVAEngine::new(&context, engine.setup.configuration),
            Err(QSError::NotFoundErr(_))
        ));
        let config = simulation_config([MarketIndex::SOFR, MarketIndex::ESTR], vec![]);
        let engine = XVAEngine::new(&context, config)?;
        assert_eq!(engine.setup.day_counter, DayCounter::Actual360);
        let simulated = &engine.setup.curves[&MarketIndex::SOFR];
        let funding = &engine.funding_curves[&MarketIndex::SOFR];
        assert_eq!(simulated.day_counter, DayCounter::Actual360);
        assert_eq!(funding.day_counter, DayCounter::Actual365);
        assert_eq!(simulated.dates, funding.dates);
        assert_eq!(simulated.discount_factors, funding.discount_factors);
        Ok(())
    }

    /// The fixtures use one independent Gaussian factor per index on the same quarterly grid.
    fn simulation_config(
        indices: impl IntoIterator<Item = MarketIndex>,
        fx_models: Vec<FXModelConfig>,
    ) -> XVAEngineConfig {
        let rates = indices
            .into_iter()
            .map(|index| {
                LGMModelConfig::new(
                    index,
                    0.05,
                    ParameterSource::Fixed(GaussianRateModelParameters::new(0.015)),
                )
            })
            .collect();
        XVAEngineConfig::new(rates, fx_models, 64, 42, Frequency::Quarterly)
    }

    /// Builds the XVA engine, claims and market used by preparation regressions.
    fn fixture(
        margin: bool,
        discount: f64,
    ) -> Result<(XVAEngine, HashMap<String, NettingSet>, PricingContext)> {
        let reference = Date::new(2025, 1, 1);
        let maturity = Date::new(2027, 1, 1);
        let curve = DiscountTermStructure::<Recorded>::new(
            vec![reference, Date::new(2026, 1, 1), maturity],
            vec![
                Recorded::one(),
                Recorded::scalar(0.97),
                Recorded::scalar(discount),
            ],
            DayCounter::Actual365,
            Interpolator::LogLinear,
            true,
        )?
        .with_pillar_values(vec![Recorded::scalar(0.97), Recorded::scalar(discount)])?
        .with_pillar_labels(vec!["SOFR.1Y".into(), "SOFR.2Y".into()])?
        .with_ift_sensitivities(vec![vec![1.0, 0.0], vec![0.0, 1.0]])?;
        let mut elements = ConstructedElementStore::default();
        elements.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(curve))),
        );
        let context = PricingContext::new()
            .with_quote_store(QuoteStore::new(reference))
            .with_constructed_elements(elements)
            .with_base_currency(Currency::USD)
            .with_base_index(MarketIndex::SOFR);
        let engine = XVAEngine::new(&context, simulation_config([MarketIndex::SOFR], vec![]))?;
        Ok((engine, portfolio(margin, 15.0, 0.001, None), context))
    }

    /// Builds independently editable contractual terms for binding tests.
    fn portfolio(
        margin: bool,
        counterparty_threshold: f64,
        spread: f64,
        observed_rate: Option<f64>,
    ) -> HashMap<String, NettingSet> {
        let reference = Date::new(2025, 1, 1);
        let maturity = Date::new(2027, 1, 1);
        let terms = CSATerms::new(MarketIndex::SOFR, Currency::USD, 0.01, 0.4)
            .with_funding_spread(0.005)
            .with_variation_margin(margin)
            .with_margin_amounts(counterparty_threshold, 20.0, 5.0);
        let fixed = ContingentClaim::new(
            "fixed".into(),
            0,
            maturity,
            None,
            None,
            None,
            Currency::USD,
            None,
            1.0,
            Side::LongReceive,
            ClaimEvaluationStrategy::Deterministic { amount: 400.0 },
            Some(MarketIndex::SOFR),
        );
        let mut floating = ContingentClaim::new(
            "floating".into(),
            1,
            maturity,
            Some(reference),
            Some(reference),
            Some(maturity),
            Currency::USD,
            None,
            5_000.0,
            Side::ShortPay,
            ClaimEvaluationStrategy::LinearRate {
                spread,
                day_counter: DayCounter::Actual365,
            },
            Some(MarketIndex::SOFR),
        );
        if let Some(rate) = observed_rate {
            floating.set_realized_fixing(rate);
        }
        HashMap::from([(
            "client".into(),
            NettingSet::with_csa_terms(vec![fixed, floating], terms),
        )])
    }

    /// Indexes adjustment results by netting set and measure.
    fn values(result: &ExposureResult) -> BTreeMap<String, f64> {
        result
            .xva_values()
            .into_iter()
            .flatten()
            .map(|value| {
                (
                    format!("{}.{}", value.netting_set(), value.measure()),
                    value.value(),
                )
            })
            .collect()
    }

    /// Indexes sensitivities by label for comparison across execution methods.
    fn risks(result: &ExposureResult) -> BTreeMap<String, f64> {
        result
            .sensitivities()
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }

    /// Compares every path value, adjustment and labelled derivative.
    fn check(actual: &ExposureResult, expected: &ExposureResult) {
        assert_eq!(actual.cubes().len(), expected.cubes().len());
        for (actual, expected) in actual.cubes().iter().zip(expected.cubes()) {
            assert_eq!(actual.trade_id(), expected.trade_id());
            assert_eq!(actual.dates(), expected.dates());
            assert_eq!(actual.npvs().len(), expected.npvs().len());
            for cube in [actual, expected] {
                assert!(cube
                    .npvs()
                    .iter()
                    .all(|path| path.len() == cube.dates().len()));
            }
            for (actual, expected) in actual
                .npvs()
                .iter()
                .flatten()
                .zip(expected.npvs().iter().flatten())
            {
                assert!(
                    (actual - expected).abs() <= 1e-9 * expected.abs().max(1.0),
                    "cube {actual} vs {expected}"
                );
            }
        }
        let actual_values = values(actual);
        let expected_values = values(expected);
        assert_eq!(actual_values.len(), expected_values.len());
        for (label, actual) in actual_values {
            let expected = expected_values[&label];
            assert!(
                (actual - expected).abs() <= 1e-9 * expected.abs().max(1.0),
                "{label}: {actual} vs {expected}"
            );
        }
        let actual_risks = risks(actual);
        let expected_risks = risks(expected);
        assert_eq!(
            actual_risks.keys().collect::<Vec<_>>(),
            expected_risks.keys().collect::<Vec<_>>()
        );
        for (label, actual) in actual_risks {
            let expected = expected_risks[&label];
            assert!(
                (actual - expected).abs() <= 1e-8 * expected.abs().max(1.0),
                "risk {label}: {actual} vs {expected}"
            );
        }
    }

    /// Reprices each path independently of the prepared program.
    fn reference(
        engine: &mut XVAEngine,
        sets: &mut HashMap<String, NettingSet>,
    ) -> Result<ExposureResult> {
        let inputs = engine.prepare_run(sets)?;
        let trades = sets
            .iter()
            .map(|(id, set)| (id.clone(), set.claims()))
            .collect::<HashMap<_, _>>();
        evaluate_with_margin(
            &inputs.dates,
            &trades,
            &inputs.factories,
            &inputs.margins,
            &engine.setup,
        )
    }

    #[test]
    fn xva_configuration_correlates_domestic_rate_and_fx_draws() -> Result<()> {
        let (_, _, context) = fixture(false, 0.94)?;
        let mut elements = context.constructed_elements().clone();
        let domestic = elements.discount_curves()[&MarketIndex::SOFR].clone();
        elements
            .discount_curves_mut()
            .insert(MarketIndex::ESTR, domestic);
        let mut fx = FXStore::new();
        fx.add_fx_rate(Currency::EUR, Currency::USD, Recorded::scalar(1.15));
        let context = context
            .with_fx_store(fx)
            .with_constructed_elements(elements);
        let config = |rho| {
            simulation_config(
                [MarketIndex::SOFR, MarketIndex::ESTR],
                vec![FXModelConfig::new(Currency::EUR, 0.1, rho)],
            )
            .with_n_paths(8192)
        };
        assert!(matches!(
            XVAEngine::new(&context, config(f64::NAN)),
            Err(QSError::InvalidValueErr(_))
        ));
        let engine = XVAEngine::new(&context, config(0.6))?;
        engine
            .setup
            .with_model(&[Date::new(2025, 7, 1)], &mut |model, _| {
                let plan = model
                    .compiled_path_plan()?
                    .ok_or_else(|| QSError::EvaluationErr("expected a compiled path".into()))?;
                assert_eq!(plan.factor_count(), 3);
                // Antithetic pairs have zero sample means.
                let (mut covariance, mut rate_variance, mut fx_variance) = (0.0, 0.0, 0.0);
                let mut draws = [0.0; 3];
                for path in 0..model.n_paths() {
                    plan.fill_draws(path, &mut draws, &mut [0.0; 3])?;
                    covariance = f64::mul_add(draws[0], draws[2], covariance);
                    rate_variance += draws[0].powi(2);
                    fx_variance += draws[2].powi(2);
                }
                let correlation = covariance / (rate_variance * fx_variance).sqrt();
                assert!((correlation - 0.6).abs() < 0.03, "{correlation}");
                Ok(())
            })
    }

    #[test]
    fn cs01_projection_uses_all_survival_nodes_and_requires_every_bucket() -> Result<()> {
        let mut snapshot = CreditCurveSnapshot {
            pillar_dates: vec![Date::new(2026, 1, 1), Date::new(2027, 1, 1)],
            survivals: vec![0.98, 0.96],
            labels: vec!["first".into(), "second".into()],
            day_counter: DayCounter::Actual365,
            quote_labels: vec!["CDS.1Y".into(), "CDS.2Y".into()],
            survival_jacobian: Some(vec![vec![-1.0, 0.0], vec![0.5, -2.0]]),
        };
        let mut derivatives = HashMap::from([("set.CVA.first", -20_000.0)]);
        assert!(snapshot
            .project_cs01("set", Currency::USD, &derivatives)
            .is_err());
        derivatives.insert("set.CVA.second", -10_000.0);
        let rows = snapshot.project_cs01("set", Currency::USD, &derivatives)?;
        assert!((rows[0].amount_per_bp - 1.5).abs() < 1e-12);
        assert!((rows[1].amount_per_bp - 2.0).abs() < 1e-12);
        snapshot.survival_jacobian = None;
        assert!(snapshot
            .project_cs01("set", Currency::USD, &derivatives)
            .is_err());
        Ok(())
    }

    /// One Black quote per expiry. A higher first target leaves less variance
    /// for the second interval, even when the second quote stays fixed.
    #[test]
    fn interval_risk_matches_recalibrating_each_caplet_quote() -> crate::TestResult {
        let labels = ["6M", "1Y", "18M"].map(|expiry| {
            format!("CapletFloorlet_USD_SOFR_3M_{expiry}_Absolute_0.035_Straddle_Black")
        });
        check_interval_risk(
            &CalibrationSource::Surface {
                market_index: MarketIndex::SOFR,
            },
            &labels,
            [0.21, 0.26, 0.25],
        )
    }

    /// The 3.5% calibration strike lies a quarter of the way from 3% to 5%.
    /// Both quotes must receive risk, including the previous expiry's effect.
    #[test]
    fn interpolated_swaption_risk_matches_recalibrating_each_cube_node() -> crate::TestResult {
        let labels = [
            ("6M", "0.03"),
            ("6M", "0.05"),
            ("1Y", "0.03"),
            ("1Y", "0.05"),
        ]
        .map(|(expiry, strike)| format!("Swaption_USD_SOFR_{expiry}_1Y_Absolute_{strike}_Black"));
        check_interval_risk(
            &CalibrationSource::Cube {
                market_index: MarketIndex::SOFR,
            },
            &labels,
            [0.20, 0.24, 0.25, 0.29],
        )
    }

    fn calibrate_rate_model(
        source: &CalibrationSource,
        labels: &[String],
        volatilities: &[f64],
    ) -> crate::TestResult<LGMResolvedParams> {
        let (_, _, context) = fixture(false, 0.94)?;
        let mut quotes = QuoteStore::new(context.quote_store().reference_date());
        for (label, &volatility) in labels.iter().zip(volatilities) {
            quotes.add_quote(Quote::new(
                label.parse()?,
                QuoteLevels::with_mid(volatility),
            ));
        }
        let mut store = context.constructed_elements().clone();
        match source {
            CalibrationSource::Surface { market_index } => {
                let surface = VolatilitySurfaceConfiguration::new(
                    market_index.clone(),
                    VolatilityType::Black,
                    SmileType::Strike,
                    labels.to_vec(),
                );
                *store.volatility_surfaces_mut() =
                    VolatilitySurfaceBuilder::new(vec![surface]).build(&quotes, Level::Mid)?;
            }
            CalibrationSource::Cube { market_index } => {
                let cube = VolatilityCubeConfiguration::new(
                    market_index.clone(),
                    VolatilityType::Black,
                    SmileType::Strike,
                    labels.to_vec(),
                );
                *store.volatility_cubes_mut() =
                    VolatilityCubeBuilder::new(vec![cube]).build(&quotes, Level::Mid)?;
            }
        }
        let calibration =
            ModelCalibrationConfiguration::new(source.clone()).with_strike(Strike::Absolute(0.035));
        let config = LGMModelConfig::new(
            MarketIndex::SOFR,
            0.1,
            ParameterSource::Calibrated(calibration),
        );
        let curves = XVAEngine::snapshot_discount_curves(&store)?;
        Ok(XVAEngine::model_parameters(
            &store,
            &quotes,
            Level::Mid,
            &config,
            &curves[&MarketIndex::SOFR],
        )?)
    }

    fn check_interval_risk<const N: usize>(
        source: &CalibrationSource,
        labels: &[String; N],
        market: [f64; N],
    ) -> crate::TestResult {
        let calibrate = |volatilities: &[f64]| calibrate_rate_model(source, labels, volatilities);
        let base = calibrate(&market)?;
        let _scope = RecordingScope::new();
        Recording::start();
        let mut quotes = Vec::new();
        let schedule = base.recorded_schedule(&mut quotes);
        assert!(schedule.len() >= 2);
        assert_eq!(quotes.len(), labels.len());
        for ((time, sigma), expected) in schedule.iter().zip(&base.sigma_schedule) {
            assert_eq!((*time, sigma.value()), *expected);
        }
        let inputs: Vec<_> = quotes.iter().map(|(_, quote)| *quote).collect();
        let outputs: Vec<_> = schedule.iter().map(|(_, sigma)| *sigma).collect();
        let risk = Recorded::jacobian(&inputs, &outputs)?;
        Recording::stop();

        // Quote vols are decimals. A 0.1 bp move is large enough to resolve
        // changes in the solver output without changing the selected basket.
        let bump = 1e-5;
        for (pillar, label) in labels.iter().enumerate() {
            let column = quotes
                .iter()
                .position(|(id, _)| id == label)
                .ok_or("missing quote")?;
            let mut up = market;
            let mut down = market;
            up[pillar] += bump;
            down[pillar] -= bump;
            let higher = calibrate(&up)?;
            let lower = calibrate(&down)?;
            for (interval, derivatives) in risk.iter().enumerate() {
                let difference = (higher.sigma_schedule[interval].1
                    - lower.sigma_schedule[interval].1)
                    / (2.0 * bump);
                let actual = derivatives[column];
                assert!(
                    (actual - difference).abs() < 5e-5,
                    "{label}, interval {interval}: recorded {actual}, recalibrated {difference}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn direct_and_rectangular_curve_inputs_preserve_discount_derivatives() -> Result<()> {
        let _scope = RecordingScope::new();
        let mut snapshot = CurveSnapshot {
            dates: vec![Date::new(2025, 1, 1), Date::new(2026, 1, 1)],
            discount_factors: vec![1.0, 0.95],
            day_counter: DayCounter::Actual365,
            interpolator: Interpolator::LogLinear,
            pillar_labels: vec!["SOFR.1Y".into()],
            pillar_values: vec![0.95],
            ift_sensitivities: None,
        };

        for expected in [vec![1.0], vec![0.0, 1.0], vec![0.4, -0.3]] {
            Recording::start();
            let curve = snapshot.build_recorded_curve()?;
            let discounts = curve.discount_factors();
            (discounts[0] + discounts[1]).differentiate()?;
            let inputs = curve.pillars().unwrap_or_default();
            assert_eq!(expected.len(), inputs.len());
            for ((_, value), target) in inputs.iter().zip(&expected) {
                assert!((value.derivative()?.value() - target).abs() < 1e-12);
            }
            Recording::stop();

            if expected.len() == 1 {
                snapshot.pillar_labels.insert(0, "SOFR.0M".into());
                snapshot.pillar_values.insert(0, 1.0);
            } else {
                snapshot.ift_sensitivities = Some(vec![vec![0.4, -0.3]]);
            }
        }

        snapshot.ift_sensitivities = Some(vec![vec![1.0]]);
        assert!(snapshot.build_recorded_curve().is_err());
        snapshot.ift_sensitivities = None;
        snapshot.pillar_values[1] = 0.04;
        assert!(snapshot.build_recorded_curve().is_err());
        Ok(())
    }

    #[test]
    fn rolling_a_partially_fixed_coupon_matches_fresh_exposure_and_risk() -> Result<()> {
        let start = Date::new(2025, 1, 1);
        let mut history = FixingStore::default();
        for (date, rate) in [(start, 0.02), (start + 90, 0.03)] {
            history.add_fixing(&MarketIndex::SOFR, date, rate);
        }
        let (mut engine, mut reused, _) = fixture(false, 0.94)?;
        for date in [start + 90, start + 180, start] {
            let (_, mut fresh, context) = fixture(false, 0.94)?;
            let curve = DiscountTermStructure::<Recorded>::new(
                vec![date, Date::new(2026, 1, 1), Date::new(2027, 1, 1)],
                vec![
                    Recorded::one(),
                    Recorded::scalar(0.97),
                    Recorded::scalar(0.94),
                ],
                DayCounter::Actual365,
                Interpolator::LogLinear,
                true,
            )?
            .with_pillar_labels(vec![
                "origin".into(),
                "SOFR.1Y".into(),
                "SOFR.2Y".into(),
            ])?;
            let mut elements = ConstructedElementStore::default();
            elements.discount_curves_mut().insert(
                MarketIndex::SOFR,
                DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(curve))),
            );
            let context = context
                .with_quote_store(QuoteStore::new(date))
                .with_fixing_store(history.clone())
                .with_constructed_elements(elements);
            let mut baseline = XVAEngine::new(&context, engine.setup.configuration.clone())?;
            engine.update_market(&context)?;
            let result = engine.run(&mut reused)?;
            let expected = baseline.run(&mut fresh)?;
            check(&result, &expected);
            let coupon = &reused["client"].claims()[1];
            assert_eq!(coupon.accrual_start(), Some(start));
            assert_eq!(coupon.partial_fixing().is_some(), date > start);
            assert_eq!(
                coupon
                    .simulation_request()
                    .forward_rate_request()
                    .and_then(|request| request.start_date()),
                Some(date)
            );
        }
        Ok(())
    }

    #[test]
    fn changing_just_the_projection_start_invalidates_the_prepared_binding() -> crate::TestResult {
        let start = Date::new(2025, 1, 1);
        let (mut engine, mut sets, _) = fixture(false, 0.94)?;
        let (mut fresh_engine, mut fresh, _) = fixture(false, 0.94)?;
        let set_start =
            |sets: &mut HashMap<String, NettingSet>, forecast_start| -> crate::TestResult {
                let coupon = &mut sets
                    .get_mut("client")
                    .ok_or("missing netting set")?
                    .claims_mut()[1];
                coupon.set_partial_fixing(1.002, start, forecast_start);
                coupon.set_idx(1);
                Ok(())
            };
        set_start(&mut sets, start + 30)?;
        let previous = engine.run(&mut sets)?;
        let key = XVAExecution::binding_key(&sets);
        set_start(&mut sets, start + 60)?;
        assert_ne!(key, XVAExecution::binding_key(&sets));
        set_start(&mut fresh, start + 60)?;
        let result = engine.run(&mut sets)?;
        check(&result, &fresh_engine.run(&mut fresh)?);
        assert_ne!(values(&previous), values(&result));
        Ok(())
    }

    #[test]
    fn automatic_preparation_matches_reference_for_small_runs() -> Result<()> {
        for margin in [false, true] {
            let (mut engine, mut sets, _) = fixture(margin, 0.94)?;
            let expected = reference(&mut engine, &mut sets)?;
            assert!(engine.setup.n_paths() < 1_000);
            check(&engine.run(&mut sets)?, &expected);
            assert!(engine.execution.is_some());
            assert!(!engine.preparation_reused_code());
            check(&engine.run(&mut sets)?, &expected);
            check(&engine.run(&mut sets)?, &expected);
            engine.prepare(&mut sets)?;
            assert!(engine.preparation_reused_code());
            check(&engine.run(&mut sets)?, &expected);
        }
        Ok(())
    }

    #[test]
    fn quote_refresh_reuses_code_and_refreshes_values_and_risk() -> Result<()> {
        let (mut engine, mut sets, _) = fixture(true, 0.94)?;
        engine.prepare(&mut sets)?;
        let old = engine.run(&mut sets)?;
        let (mut fresh, mut fresh_sets, context) = fixture(true, 0.91)?;
        let expected = reference(&mut fresh, &mut fresh_sets)?;
        engine.update_market(&context)?;
        let current = engine.run(&mut sets)?;
        check(&current, &expected);
        assert!(engine.preparation_reused_code());
        assert_ne!(values(&old), values(&current));
        assert_ne!(risks(&old), risks(&current));
        Ok(())
    }

    /// Rebinding after a constant or request change should retrace different code.
    fn check_rebinding(
        mut original: HashMap<String, NettingSet>,
        mut updated: HashMap<String, NettingSet>,
    ) -> Result<()> {
        let (mut engine, _, _) = fixture(false, 0.94)?;
        let previous = engine.run(&mut original)?;
        let (mut fresh_engine, _, _) = fixture(false, 0.94)?;
        // Index the updated claims first. This avoids relying on absent offsets
        // to invalidate the cache for a changed rate or collateral threshold.
        let expected = reference(&mut fresh_engine, &mut updated)?;
        let current = engine.run(&mut updated)?;
        check(&current, &expected);
        assert_ne!(values(&previous), values(&current));
        assert!(!engine.preparation_reused_code());
        Ok(())
    }

    #[test]
    fn contractual_spread_change_replaces_the_compiled_coupon() -> Result<()> {
        check_rebinding(
            portfolio(false, 15.0, 0.001, None),
            portfolio(false, 15.0, 0.002, None),
        )
    }

    #[test]
    fn corrected_fixing_replaces_the_observation_without_changing_requests() -> Result<()> {
        check_rebinding(
            portfolio(false, 15.0, 0.001, Some(0.02)),
            portfolio(false, 15.0, 0.001, Some(0.03)),
        )
    }

    #[test]
    fn margin_threshold_change_replaces_the_compiled_call_rule() -> Result<()> {
        check_rebinding(
            portfolio(true, 15.0, 0.001, None),
            portfolio(true, 35.0, 0.001, None),
        )
    }

    #[test]
    fn claim_mutation_invalidates_prepared_values() -> crate::TestResult {
        let original = portfolio(false, 15.0, 0.001, None);
        let mut updated = portfolio(false, 15.0, 0.001, None);
        updated
            .get_mut("client")
            .ok_or("missing netting set")?
            .claims_vec_mut()
            .remove(0);
        check_rebinding(original, updated)?;
        Ok(())
    }

    #[test]
    fn fixing_a_projected_coupon_removes_the_forward_request() -> crate::TestResult {
        let (mut engine, mut sets, _) = fixture(false, 0.94)?;
        let old = engine.run(&mut sets)?;
        assert!(engine
            .setup
            .requests
            .iter()
            .any(|request| request.forward_rate_request().is_some()));
        sets.get_mut("client")
            .ok_or("missing netting set")?
            .claims_mut()[1]
            .set_realized_fixing(0.02);
        let (mut fresh_engine, _, _) = fixture(false, 0.94)?;
        let mut fresh_sets = portfolio(false, 15.0, 0.001, Some(0.02));
        let expected = reference(&mut fresh_engine, &mut fresh_sets)?;
        let current = engine.run(&mut sets)?;
        check(&current, &expected);
        assert_ne!(values(&old), values(&current));
        assert!(engine
            .setup
            .requests
            .iter()
            .all(|request| request.forward_rate_request().is_none()));
        assert!(!engine.preparation_reused_code());
        Ok(())
    }
}
