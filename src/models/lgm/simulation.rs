//! Provider-resolved LGM rate and FX dynamics shared by valuation and exposure calculations.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{
    ad::{scalar::Scalar, Recorded},
    core::{
        elements::curveelement::ADCurveElement,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            discountrequest::DiscountRequest,
            forwardraterequest::ForwardRateRequest,
            fxrequest::FxRequest,
            marketdata::{MarketData, MarketDataRequest},
        },
        pillars::Pillars,
    },
    currencies::currency::Currency,
    indices::{fxpair::FxPair, marketindex::MarketIndex},
    models::{
        hullwhite::hullwhitemodel::HullWhite,
        lgm::{
            lgmcomponents::{LgmFxModel, LgmRateModel},
            lgmmarketmodel::LgmMarketModel,
        },
        modelconfiguration::{GaussianRateParameterSource, ParameterSource},
    },
    quotes::fxstore::FxStore,
    rates::yieldtermstructure::primalcurve::PrimalCurve,
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
    volatility::modelcalibration::CalibrationSource,
    xva::visitors::{marketmodel::MarketModel, preprocessorexecutor::SimulationRequest},
};

/// LGM parameters for one simulated rate curve.
///
/// `lambda` is measured in inverse years and controls the decay of
/// long-maturity factor loadings. `sigma` is an annualized absolute rate
/// volatility. A value of `0.01` means 100 bp per square-root year.
///
/// Parameters are either `Fixed { sigma }` or `Calibrated` against a
/// volatility surface (caplets) or cube (swaptions) constructed in the
/// pricing context.
///
/// FX-implied collateral curves such as `Collateral(CLP, USD)` set
/// [`Self::driver`] to reuse another curve's stochastic factor.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LgmModelConfig {
    /// Curve or rate index represented by this model configuration.
    pub market_index: MarketIndex,
    /// Mean-reversion speed in inverse years. Larger positive values reduce
    /// distant-maturity exposure to the current factor. Zero selects the
    /// continuous non-mean-reverting limit. Required unless [`Self::driver`]
    /// is set.
    #[serde(default)]
    pub lambda: Option<f64>,
    /// Source of the Gaussian parameters. Required unless [`Self::driver`] is
    /// set.
    #[serde(default)]
    pub parameter_source: Option<GaussianRateParameterSource>,
    /// Rate model that drives this curve's dynamics.
    ///
    /// An FX-implied collateral curve can reuse a risk-free curve's Gaussian
    /// factor. For example, `Collateral(CLP, USD)` can use `ICP` as its driver.
    /// The driver supplies `lambda`, sigma, and the simulated state.
    ///
    /// The derived curve supplies its own initial term structure. Its discount
    /// factors combine that term structure with the driver's state, preserving
    /// the time-zero cross-currency basis. A driver configuration leaves
    /// `lambda` and `parameter_source` empty.
    ///
    /// ```json
    /// { "market_index": { "Collateral": ["CLP", "USD"] }, "driver": "ICP" }
    /// ```
    #[serde(default)]
    pub driver: Option<MarketIndex>,
}

/// FX model parameters for a foreign currency against the engine base currency.
///
/// The simulated spot is quoted as base-currency units per one unit of
/// `foreign_currency` and follows a flat-volatility lognormal process coupled
/// to the domestic and foreign LGM rate factors.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FxModelConfig {
    /// Foreign currency (domestic is always the engine's base currency).
    pub foreign_currency: Currency,
    /// Annualized lognormal FX volatility as a decimal. A value of `0.12`
    /// means 12% per square-root year.
    pub fx_vol: f64,
    /// Domestic-rate and FX-spot correlation used in the FX drift, in `[-1, 1]`.
    /// The shared simulation samples independent Brownian shocks.
    #[serde(default)]
    pub rho: f64,
}

/// Joint market factors and sampling controls for a Monte Carlo valuation.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LgmSimulationConfig {
    /// Initial curves and Gaussian factor dynamics.
    pub model_configs: Vec<LgmModelConfig>,
    /// Foreign-currency spot dynamics against the reporting currency.
    pub fx_configs: Vec<FxModelConfig>,
    /// Total number of paths, including antithetic partners.
    pub n_paths: usize,
    /// Sobol scrambling seed.
    pub seed: u64,
}

impl LgmSimulationConfig {
    /// Requests the configured curves, FX observations and calibration baskets
    /// together with any additional credit or funding curves.
    #[must_use]
    pub fn market_data_request(
        &self,
        mut elements: Vec<ConstructedElementRequest>,
    ) -> MarketDataRequest {
        let mut baskets = Vec::new();
        for model in &self.model_configs {
            elements.push(ConstructedElementRequest::DiscountCurve {
                market_index: model.market_index.clone(),
            });
            if let Some(ParameterSource::Calibrated(calibration)) = &model.parameter_source {
                elements.push(match calibration.source() {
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
                baskets.push(calibration.clone());
            }
        }
        let fx = self
            .fx_configs
            .iter()
            .map(|model| FxRequest::single(model.foreign_currency))
            .collect();
        MarketDataRequest::new(Some(elements), None, Some(fx)).with_calibration_requests(baskets)
    }
}

/// Detached market inputs for building models on each worker's AD recording.
pub struct LgmSimulation {
    curves: HashMap<MarketIndex, Box<dyn ADCurveElement>>,
    model_params: HashMap<MarketIndex, LgmResolvedParams>,
    fx_configs: Vec<FxModelConfig>,
    fx_store: FxStore,
    domestic_currency: Currency,
    domestic_index: MarketIndex,
    reference_date: Date,
    day_counter: DayCounter,
    n_paths: usize,
    seed: u64,
}

impl LgmSimulation {
    /// Resolves all configured factors against one provider response.
    ///
    /// # Errors
    /// Propagates missing market inputs, invalid model settings and calibration errors.
    pub fn new(
        reference_date: Date,
        market: &MarketData,
        config: &LgmSimulationConfig,
    ) -> Result<Self> {
        let domestic_currency = market
            .base_currency()
            .ok_or_else(|| QSError::NotFoundErr("Missing model reporting currency".into()))?;
        let domestic_index = market
            .base_index()
            .ok_or_else(|| QSError::NotFoundErr("Missing domestic discount index".into()))?
            .clone();
        if config.n_paths == 0 {
            return Err(QSError::InvalidValueErr(
                "An LGM simulation requires at least one path".into(),
            ));
        }
        let mut curves = HashMap::new();
        let mut model_params: HashMap<MarketIndex, LgmResolvedParams> = HashMap::new();
        for model in config
            .model_configs
            .iter()
            .filter(|m| m.driver.is_none())
            .chain(config.model_configs.iter().filter(|m| m.driver.is_some()))
        {
            let index = &model.market_index;
            let curve = market
                .constructed_elements()
                .discount_curve(index)
                .ok_or_else(|| QSError::NotFoundErr(format!("Missing model curve {index}")))?
                .curve()
                .clone_curve()?;
            if curve.reference_date() != reference_date {
                return Err(QSError::InvalidValueErr(format!(
                    "Curve {index} is dated {}, market date is {reference_date}",
                    curve.reference_date()
                )));
            }
            if curves.contains_key(index) {
                return Err(QSError::InvalidValueErr(format!(
                    "Duplicate model curve {index}"
                )));
            }
            let params = if let Some(driver) = &model.driver {
                if model.lambda.is_some() || model.parameter_source.is_some() {
                    return Err(QSError::InvalidValueErr(format!(
                        "Derived curve {index} must inherit its driver parameters"
                    )));
                }
                let base = model_params
                    .get(driver)
                    .filter(|p| p.driver.is_none())
                    .ok_or_else(|| {
                        QSError::NotFoundErr(format!("Missing base driver {driver} for {index}"))
                    })?;
                LgmResolvedParams {
                    lambda: base.lambda,
                    sigma_schedule: base.sigma_schedule.clone(),
                    vol_pillars: None,
                    driver: Some(driver.clone()),
                }
            } else {
                let lambda = model.lambda.ok_or_else(|| {
                    QSError::InvalidValueErr(format!("Missing lambda for {index}"))
                })?;
                if !lambda.is_finite() || lambda < 0.0 {
                    return Err(QSError::InvalidValueErr(format!(
                        "Invalid LGM mean reversion for {index}: {lambda}"
                    )));
                }
                let (sigma_schedule, vol_pillars) =
                    Self::resolve_sigma_schedule(market, model, &*curve)?;
                LgmResolvedParams {
                    lambda,
                    sigma_schedule,
                    vol_pillars,
                    driver: None,
                }
            };
            curves.insert(index.clone(), curve);
            model_params.insert(index.clone(), params);
        }
        let day_counter = curves
            .get(&domestic_index)
            .ok_or_else(|| {
                QSError::NotFoundErr(format!("Missing domestic model curve {domestic_index}"))
            })?
            .day_counter()
            .ok_or_else(|| QSError::ValueNotSetErr("Domestic curve day count".into()))?;
        let fx_store = Self::resolve_fx(market, &config.fx_configs, domestic_currency)?;
        Ok(Self {
            curves,
            model_params,
            fx_configs: config.fx_configs.clone(),
            fx_store,
            domestic_currency,
            domestic_index,
            reference_date,
            day_counter,
            n_paths: config.n_paths,
            seed: config.seed,
        })
    }

    /// Copies the quoted FX observations needed to rebuild any inverse or triangulated spot on the worker recording.
    fn resolve_fx(
        market: &MarketData,
        configs: &[FxModelConfig],
        domestic_currency: Currency,
    ) -> Result<FxStore> {
        if configs.is_empty() {
            return Ok(FxStore::new());
        }
        let store = market
            .fx_store()
            .ok_or_else(|| QSError::NotFoundErr("Missing FX market".into()))?;
        let mut currencies = HashSet::new();
        for fx in configs {
            let currency = fx.foreign_currency;
            if currency == domestic_currency
                || !currencies.insert(currency)
                || !fx.fx_vol.is_finite()
                || fx.fx_vol < 0.0
                || !(-1.0..=1.0).contains(&fx.rho)
            {
                return Err(QSError::InvalidValueErr(format!(
                    "Invalid or repeated FX model for {currency}"
                )));
            }
            let spot = store.get_fx_rate(currency, domestic_currency)?.value();
            if !spot.is_finite() || spot <= 0.0 {
                return Err(QSError::InvalidValueErr(format!(
                    "Invalid FX spot for {currency}/{domestic_currency}"
                )));
            }
        }
        Ok(FxStore::from_records(store.records()))
    }

    /// Checks that the model can produce the observations declared by a position.
    ///
    /// # Errors
    /// Reports the missing rate, FX or spot dynamics before generating paths.
    pub fn validate_requests(&self, requests: &[SimulationRequest]) -> Result<()> {
        for request in requests {
            let discount = request
                .discount_request
                .as_ref()
                .map(DiscountRequest::market_index);
            let forward = request
                .forward_rate_request
                .as_ref()
                .map(ForwardRateRequest::market_index);
            for index in discount.into_iter().chain(forward) {
                if !self.curves.contains_key(&index) {
                    return Err(QSError::NotFoundErr(format!(
                        "Missing simulated curve {index}"
                    )));
                }
            }
            if let Some(fx) = &request.fx_request {
                for currency in [fx.base(), fx.quote().unwrap_or(self.domestic_currency)] {
                    if currency != self.domestic_currency && !self.has_fx_model(currency) {
                        return Err(QSError::NotFoundErr(format!(
                            "Missing simulated FX rate for {currency}/{}",
                            self.domestic_currency
                        )));
                    }
                }
            }
            if let Some(spot) = &request.spot_request {
                let index = spot.market_index();
                if !matches!(index, MarketIndex::FxPair(pair) if pair.quote() == self.domestic_currency && self.has_fx_model(pair.base()))
                {
                    return Err(QSError::NotImplementedErr(format!(
                        "No spot dynamics configured for {index}"
                    )));
                }
            }
            if request.path_dependent_request.is_some() {
                return Err(QSError::NotImplementedErr(
                    "LGM path observation requested without a supported reduction".into(),
                ));
            }
        }
        Ok(())
    }

    /// Returns the market date anchoring the simulation.
    #[must_use]
    pub const fn reference_date(&self) -> Date {
        self.reference_date
    }
    /// Returns the day count used for simulation time.
    #[must_use]
    pub const fn day_counter(&self) -> DayCounter {
        self.day_counter
    }
    /// Returns the total number of paths.
    #[must_use]
    pub const fn n_paths(&self) -> usize {
        self.n_paths
    }
    /// Returns the model's domestic currency.
    #[must_use]
    pub const fn domestic_currency(&self) -> Currency {
        self.domestic_currency
    }
    /// Returns the model's domestic discount index.
    #[must_use]
    pub const fn domestic_index(&self) -> &MarketIndex {
        &self.domestic_index
    }
    /// Returns the detached initial curve for a configured factor.
    #[must_use]
    pub fn curve(&self, index: &MarketIndex) -> Option<&dyn ADCurveElement> {
        self.curves.get(index).map(AsRef::as_ref)
    }
    /// Whether FX dynamics are configured for this foreign currency.
    #[must_use]
    pub fn has_fx_model(&self, currency: Currency) -> bool {
        self.fx_configs
            .iter()
            .any(|fx| fx.foreign_currency == currency)
    }

    /// Resolves an LGM model config into a piecewise-constant sigma schedule
    /// plus, for calibrated models, the vol-quote pillars carrying the
    /// calibration IFT sensitivities `d(sigma_i)/d(vol_i)`.
    ///
    /// # Errors
    /// Returns an error if `parameter_source` is missing or calibration
    /// fails.
    fn resolve_sigma_schedule(
        market: &MarketData,
        mc: &LgmModelConfig,
        curve: &dyn ADCurveElement,
    ) -> Result<SigmaResolution> {
        let parameter_source = mc.parameter_source.as_ref().ok_or_else(|| {
            QSError::InvalidValueErr(format!("Missing parameter source for {}", mc.market_index))
        })?;
        let curve_f64 = PrimalCurve::new(curve);
        match parameter_source {
            ParameterSource::Fixed(fixed) => {
                fixed.validate()?;
                Ok((vec![(0.0, fixed.sigma)], None))
            }
            ParameterSource::Calibrated(calibration) => {
                let lambda = mc.lambda.ok_or_else(|| {
                    QSError::InvalidValueErr(format!(
                        "LgmModelConfig for {} must set `lambda` to calibrate",
                        mc.market_index
                    ))
                })?;
                let mut hw = HullWhite::new(lambda, &curve_f64);
                let quotes = market.calibration_quotes().ok_or_else(|| {
                    QSError::NotFoundErr("Missing calibration quote basket".into())
                })?;
                hw.calibrate_with_configuration(
                    calibration,
                    market.constructed_elements(),
                    quotes,
                    &curve_f64,
                    market.quote_level(),
                )?;
                let vol_func = hw.vol_func().ok_or_else(|| {
                    QSError::UnexpectedErr("Calibration produced no vol function".into())
                })?;
                let schedule: Vec<(f64, f64)> = vol_func.iter().copied().collect();
                let vol_pillars = match (vol_func.ift_sensitivities(), hw.calibration_quality()) {
                    (Some(ift), Some(quality)) => Some(
                        quality
                            .records
                            .iter()
                            .enumerate()
                            .map(|(i, r)| VolPillar {
                                label: r.identifier.clone(),
                                market_vol: r.market_vol,
                                dsigma_dvol: ift[i][i],
                            })
                            .collect(),
                    ),
                    _ => None,
                };
                Ok((schedule, vol_pillars))
            }
        }
    }

    /// Builds the LGM rate models on top of the rebuilt `Recorded` curves and
    /// registers them (plus any derived-curve driver links) on `model`.
    /// Returns separate rate-model instances for FX models to borrow.
    ///
    /// Sigma schedules are built once per base model; derived curves share
    /// their driver's schedule (same capture leaves) so both curves respond to
    /// the same vol quotes.
    fn add_rate_models<'c>(
        &self,
        built_curves: &'c [(MarketIndex, Box<dyn ADCurveElement>)],
        all_leaves: &mut Vec<(String, Recorded)>,
        model: &mut LgmMarketModel<'c, Recorded>,
    ) -> Result<Vec<(MarketIndex, LgmRateModel<'c, Recorded>)>> {
        let mut schedules: HashMap<MarketIndex, Vec<(f64, Recorded)>> = HashMap::new();
        for (idx, _) in built_curves {
            let params = self.model_params.get(idx).ok_or_else(|| {
                QSError::NotFoundErr(format!("Model config missing for curve {idx:?}"))
            })?;
            if params.driver.is_none() {
                schedules.insert(idx.clone(), params.recorded_schedule(all_leaves));
            }
        }

        let mut fx_rate_models: Vec<(MarketIndex, LgmRateModel<'c, Recorded>)> = Vec::new();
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
            let rate_model = LgmRateModel::new_piecewise(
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
            if !self.fx_configs.is_empty() {
                let fx_rate =
                    LgmRateModel::new_piecewise(Recorded::scalar(params.lambda), schedule, curve)?;
                fx_rate_models.push((idx.clone(), fx_rate));
            }
        }
        Ok(fx_rate_models)
    }
}

impl LgmSimulation {
    /// Builds a model and labelled AD leaves on the calling worker's recording.
    ///
    /// # Errors
    /// Propagates curve, model construction and valuation errors.
    pub fn with_model<R>(
        &self,
        callback: &mut impl FnMut(&mut dyn MarketModel<Recorded>, &[(String, Recorded)]) -> Result<R>,
    ) -> Result<R> {
        // 1. Build Recorded curves and collect leaves.
        let mut built_curves: Vec<(MarketIndex, Box<dyn ADCurveElement>)> = Vec::new();
        let mut all_leaves: Vec<(String, Recorded)> = Vec::new();

        let mut ordered_curves: Vec<_> = self.curves.iter().collect();
        ordered_curves.sort_by_cached_key(|(index, _)| index.to_string());
        for (idx, snap) in ordered_curves {
            let mut curve = snap.clone_curve()?;
            curve.register_pillars();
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
        let mut model = LgmMarketModel::new(
            self.domestic_currency,
            self.domestic_index.clone(),
            self.reference_date,
            self.day_counter,
        )
        .with_n_paths(self.n_paths)
        .with_seed(self.seed);

        let fx_rate_models = self.add_rate_models(&built_curves, &mut all_leaves, &mut model)?;

        // 3. Build FX models from the separate rate model instances.
        //    Find domestic and foreign rate models by index.
        let find_fx_rate = |idx: &MarketIndex| -> Option<usize> {
            fx_rate_models.iter().position(|(i, _)| i == idx)
        };

        let mut fx_store = self.fx_store.clone();
        fx_store.register_pillars();
        let mut fx_inputs = fx_store.pillars().unwrap_or_default();
        fx_inputs.sort_by(|a, b| a.0.cmp(&b.0));
        all_leaves.extend(fx_inputs.into_iter().map(|(label, rate)| (label, *rate)));
        for fx_cfg in &self.fx_configs {
            let dom_pos = find_fx_rate(&self.domestic_index).ok_or_else(|| {
                QSError::NotFoundErr("Domestic rate model not found for FX".into())
            })?;
            // Find the foreign index by currency
            let foreign_index = model
                .rate_index_for_currency(fx_cfg.foreign_currency)
                .ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "Missing rate model for {}",
                        fx_cfg.foreign_currency
                    ))
                })?;
            let for_pos = find_fx_rate(&foreign_index).ok_or_else(|| {
                QSError::NotFoundErr("Foreign rate model not found for FX".into())
            })?;

            let dom_rate = &fx_rate_models[dom_pos].1;
            let for_rate = &fx_rate_models[for_pos].1;

            let spot = fx_store.get_fx_rate(fx_cfg.foreign_currency, self.domestic_currency)?;
            let pair = format!("{}{}", fx_cfg.foreign_currency, self.domestic_currency);
            let fx_vol_leaf = Recorded::new(fx_cfg.fx_vol);
            all_leaves.push((format!("FX.{pair}.vol"), fx_vol_leaf));

            let fx_model = LgmFxModel::new(
                dom_rate,
                for_rate,
                fx_vol_leaf,
                spot,
                Recorded::scalar(fx_cfg.rho),
            );
            model.add_fx_model(fx_cfg.foreign_currency, fx_model);
            let pair = FxPair::new(fx_cfg.foreign_currency, self.domestic_currency)?;
            model.register_fx_spot_index(MarketIndex::FxPair(pair), fx_cfg.foreign_currency);
        }

        callback(&mut model, &all_leaves)
    }
}
/// Resolved sigma schedule plus optional calibrated vol-quote pillars.
type SigmaResolution = (Vec<(f64, f64)>, Option<Vec<VolPillar>>);

/// Resolved LGM parameters: mean reversion plus a (possibly calibrated)
/// piecewise-constant sigma schedule.
#[derive(Clone)]
struct LgmResolvedParams {
    lambda: f64,
    sigma_schedule: Vec<(f64, f64)>,
    /// Vol-quote pillars aligned with `sigma_schedule` (calibrated models
    /// only): quote label, market vol, and IFT sensitivity `d(sigma)/d(vol)`.
    vol_pillars: Option<Vec<VolPillar>>,
    /// Set for derived curves: the rate model whose simulated factor and
    /// parameters drive this curve (deterministic-basis reconstruction).
    driver: Option<MarketIndex>,
}

impl LgmResolvedParams {
    /// Builds the per-thread `Recorded` sigma schedule. Calibrated sigmas are
    /// rebuilt as capture expressions connected to vol-quote leaves via the
    /// calibration IFT sensitivities:
    ///   `sigma_i = sigma_i0 + (dsigma/dvol)_i * (v_i - v_i0)`
    /// so the differentiate pass yields dXVA/dvol. The vol leaves are appended to
    /// `all_leaves` under their quote labels.
    fn recorded_schedule(&self, all_leaves: &mut Vec<(String, Recorded)>) -> Vec<(f64, Recorded)> {
        self.vol_pillars.as_ref().map_or_else(
            || {
                self.sigma_schedule
                    .iter()
                    .map(|&(t, s)| (t, Recorded::scalar(s)))
                    .collect()
            },
            |pillars| {
                self.sigma_schedule
                    .iter()
                    .zip(pillars)
                    .map(|(&(t, s), vp)| {
                        let leaf = Recorded::new(vp.market_vol);
                        all_leaves.push((vp.label.clone(), leaf));
                        let delta: Recorded = leaf - Recorded::scalar(vp.market_vol);
                        let sigma: Recorded =
                            Recorded::scalar(s) + Recorded::scalar(vp.dsigma_dvol) * delta;
                        (t, sigma)
                    })
                    .collect()
            },
        )
    }
}

/// One calibrated sigma pillar traced back to its market vol quote.
#[derive(Clone)]
struct VolPillar {
    label: String,
    market_vol: f64,
    dsigma_dvol: f64,
}
