//! Resolves netting agreements, runs joint exposure paths, and computes valuation adjustments.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{
    core::{
        elements::curveelement::ADCurveElement,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            discountrequest::DiscountRequest,
            fxrequest::FxRequest,
            marketdata::{MarketData, MarketDataProvider},
        },
        pricingcontext::PricingContext,
    },
    indices::marketindex::MarketIndex,
    models::lgm::simulation::{LgmSimulation, LgmSimulationConfig},
    quotes::fixingstore::FixingStore,
    rates::bootstrapping::{
        creditcurveconfiguration::CreditCurveConfiguration, curveconfiguration::CurveConfiguration,
    },
    rates::yieldtermstructure::{
        interestratestermstructure::InterestRatesTermStructure, primalcurve::PrimalCurve,
    },
    time::{
        date::Date,
        daycounter::DayCounter,
        enums::{Frequency, TimeUnit},
        schedule::MakeSchedule,
    },
    utils::errors::{QSError, Result},
    xva::{
        aggregator::{
            CreditCurveCvaFactory, CvaFactory, FundingCurveFvaFactory, FvaFactory,
            XvaAggregatorFactory,
        },
        claimevaluationstrategy::ClaimEvaluationStrategy,
        contigentclaim::ContingentClaim,
        csa::CsaTerms,
        execution::{binding_key, XvaExecution},
        nettingset::NettingSet,
        visitors::{
            exposureevaluator::{
                evaluate_grouped_exposure, CubeGrouping, ExposureOutputs, ExposureResult,
                ModelCallback, VariationMarginSimulation, XvaModelSetup,
            },
            fixingpreprocessor::FixingPreprocessor,
            preprocessorexecutor::{PreprocessorExecutor, SimulationRequest},
        },
    },
};

pub use crate::models::lgm::simulation::{FxModelConfig, LgmModelConfig};

/// Configuration for the XVA engine.
///
/// Contains only the simulation/model setup. Credit, funding and
/// collateral (CSA) parameters are per client and belong to each
/// [`NettingSet`]'s [`CsaTerms`].
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XvaEngineConfig {
    /// LGM model parameters, one per rate curve.
    pub model_configs: Vec<LgmModelConfig>,
    /// FX model parameters, one per foreign currency.
    #[serde(default)]
    pub fx_configs: Vec<FxModelConfig>,
    /// Number of Monte Carlo paths. Use an even value so every Sobol point has
    /// an antithetic partner. At least 2,048 paths are recommended for
    /// optional exposure profiles.
    pub n_paths: usize,
    /// Deterministic Owen-scrambling seed for the Sobol sequence.
    pub seed: u64,
    /// Simulation-grid frequency (for example monthly or quarterly). Finer
    /// grids reduce time-discretization error at increased runtime and memory.
    pub frequency: Frequency,
}

impl XvaEngineConfig {
    /// Combines shared Monte Carlo settings with a netting portfolio's exposure frequency.
    #[must_use]
    pub fn new(simulation: LgmSimulationConfig, frequency: Frequency) -> Self {
        Self {
            model_configs: simulation.model_configs,
            fx_configs: simulation.fx_configs,
            n_paths: simulation.n_paths,
            seed: simulation.seed,
            frequency,
        }
    }

    /// Returns the joint model and sampling settings shared with clean pricing.
    #[must_use]
    pub fn simulation(&self) -> LgmSimulationConfig {
        LgmSimulationConfig {
            model_configs: self.model_configs.clone(),
            fx_configs: self.fx_configs.clone(),
            n_paths: self.n_paths,
            seed: self.seed,
        }
    }
}

/// High-level XVA engine.
///
/// Takes a fully initialised [`PricingContext`] (with bootstrapped curves)
/// and an [`XvaEngineConfig`] to produce exposure cubes, XVA values and first
/// sensitivities. Supported simulations prepare and reuse a native path program
/// inside this engine. Other layouts capture each path and execute native gradients.
///
/// [`Self::run`] accepts a mutable map of netting-set identifiers to
/// [`NettingSet`] values, each constructed with CSA terms; it does not accept
/// raw trades. Each worker uses independent copies of the provider’s curves.
/// Deterministic system-curve discount factors applied to XVA
/// aggregators are frozen `f64` inputs and contribute no AD discounting risk.
pub struct XvaEngine {
    setup: ExposureSetup,
    fixing_store: FixingStore,
    frequency: Frequency,
    portfolio_maturity: Option<Date>,
    /// Snapshots of the bootstrapped credit (survival) curves, keyed by
    /// [`MarketIndex::Credit`]. Used to build per-counterparty CVA
    /// aggregators when a netting set's CSA references a credit curve.
    credit_curves: HashMap<MarketIndex, CreditCurveSnapshot>,
    /// Discount curves available for funding adjustments, keyed
    /// by index. Used to derive per-counterparty funding spreads when a
    /// netting set's CSA references a funding curve.
    funding_curves: HashMap<MarketIndex, Box<dyn ADCurveElement>>,
    configuration: XvaEngineConfig,
    execution: Option<XvaExecution>,
    execution_key: Option<String>,
    code_reused: bool,
    outputs: ExposureOutputs,
}

fn maximum_payment_date(sets: &HashMap<String, NettingSet>) -> Option<Date> {
    sets.values()
        .flat_map(NettingSet::claims)
        .map(ContingentClaim::payment_date)
        .max()
}

struct XvaRunInputs {
    dates: Vec<Date>,
    factories: HashMap<String, Vec<Box<dyn XvaAggregatorFactory>>>,
    margins: HashMap<String, VariationMarginSimulation>,
}

impl XvaEngine {
    /// Creates a new engine from an initialised [`PricingContext`].
    ///
    /// Obtains the curves for the market factors referenced in
    /// `config.model_configs`. The initialized context supplies the
    /// bootstrapped curves and constructed volatility surfaces or cubes.
    /// `Calibrated` model configurations are calibrated during construction.
    ///
    /// # Errors
    /// Returns an error if a required discount curve, volatility surface or
    /// cube is missing, if the curve has no nodes, or if calibration fails.
    pub fn new(context: &PricingContext, config: XvaEngineConfig) -> Result<Self> {
        Self::with_market_provider(context, context, config)
    }

    /// Resolves the market from a provider. The context enumerates the possible
    /// credit and funding curves for subsequent calls to `run`.
    ///
    /// # Errors
    /// Propagates missing market data, invalid settings and calibration errors.
    pub fn with_market_provider(
        context: &PricingContext,
        provider: &impl MarketDataProvider,
        config: XvaEngineConfig,
    ) -> Result<Self> {
        let store = context.constructed_elements();
        let funding: HashSet<_> = store
            .discount_curves()
            .keys()
            .chain(
                context
                    .curve_configurations()
                    .iter()
                    .map(CurveConfiguration::market_index),
            )
            .cloned()
            .collect();
        let credit: HashSet<_> = store
            .credit_curves()
            .keys()
            .chain(
                context
                    .credit_curve_configurations()
                    .iter()
                    .map(CreditCurveConfiguration::market_index),
            )
            .cloned()
            .collect();
        let elements = funding
            .into_iter()
            .map(|market_index| ConstructedElementRequest::DiscountCurve { market_index })
            .chain(
                credit
                    .into_iter()
                    .map(|market_index| ConstructedElementRequest::CreditCurve { market_index }),
            )
            .collect();
        let request = config
            .simulation()
            .market_data_request(elements)
            .with_fixing_history();
        Self::from_market(
            provider.evaluation_date(),
            &provider.handle_request(&request)?,
            config,
        )
    }

    /// Builds an exposure engine from the requested model, credit and funding markets.
    ///
    /// # Errors
    /// Propagates missing data and calibration errors.
    pub fn from_market(date: Date, market: &MarketData, config: XvaEngineConfig) -> Result<Self> {
        let model = LgmSimulation::new(date, market, &config.simulation())?;
        let store = market.constructed_elements();
        // Snapshot bootstrapped credit (survival) curves for per-counterparty CVA.
        let mut credit_curves = HashMap::new();
        for (index, element) in store.credit_curves() {
            let borrowed = element.curve();
            let nodes = borrowed.nodes().ok_or_else(|| {
                QSError::NotFoundErr(format!("Credit curve {index} has no nodes"))
            })?;
            // Node 0 is the reference date with S = 1; pillars follow.
            let pillar_dates: Vec<Date> = nodes.iter().skip(1).map(|(d, _)| *d).collect();
            let survivals: Vec<f64> = nodes.iter().skip(1).map(|(_, v)| v.value()).collect();
            let mut labels = borrowed.pillar_labels().unwrap_or_default();
            if labels.len() != pillar_dates.len() {
                labels = (0..pillar_dates.len())
                    .map(|i| format!("{index}.pillar_{i}"))
                    .collect();
            }
            let dc = borrowed.day_counter().unwrap_or(DayCounter::Actual365);
            credit_curves.insert(
                index.clone(),
                CreditCurveSnapshot {
                    pillar_dates,
                    survivals,
                    labels,
                    day_counter: dc,
                },
            );
        }

        // Funding spreads use the provider’s original interpolation conventions.
        let funding_curves = store
            .discount_curves()
            .iter()
            .map(|(index, element)| Ok((index.clone(), element.curve().clone_curve()?)))
            .collect::<Result<_>>()?;
        let fixing_store = if market.anchor_fixings() {
            market
                .fixing_history()
                .ok_or_else(|| QSError::NotFoundErr("Missing XVA fixing history".into()))?
                .clone()
        } else {
            FixingStore::default()
        };
        Ok(Self {
            setup: ExposureSetup {
                model,
                requests: Vec::new(),
            },
            fixing_store,
            frequency: config.frequency,
            portfolio_maturity: None,
            configuration: config,
            execution: None,
            execution_key: None,
            code_reused: false,
            outputs: CubeGrouping::NettingSet.into(),
            credit_curves,
            funding_curves,
        })
    }

    /// Selects the outputs of subsequent runs and invalidates any prepared execution.
    /// Portfolio valuation groups requested cubes by trade.
    #[must_use]
    pub fn with_outputs(mut self, outputs: ExposureOutputs) -> Self {
        self.outputs = outputs;
        self.execution_key = None;
        self
    }

    /// Values a portfolio on a common grid and reports first-order risk by agreement.
    ///
    /// Each agreement uses the same resolved model, path indices, seed and dates.
    /// Separating the adjustment roots preserves the attribution of shared market
    /// quotes while keeping trades under a single CSA on the same path.
    ///
    /// # Errors
    /// Propagates claim, simulation and adjustment errors from any agreement.
    pub fn evaluate_portfolio(
        mut self,
        netting_sets: HashMap<String, NettingSet>,
    ) -> Result<ExposureResult> {
        self.outputs.cubes = self.outputs.cubes.map(|_| CubeGrouping::Trade);
        self.execution_key = None;
        let maturity = maximum_payment_date(&netting_sets)
            .ok_or_else(|| QSError::InvalidValueErr("XVA requires at least one trade".into()))?;
        self.portfolio_maturity = Some(maturity);
        let mut cubes = Vec::new();
        let mut adjustments = Vec::new();
        let mut total_risk = BTreeMap::new();
        let mut agreement_risk = BTreeMap::new();
        for (id, agreement) in BTreeMap::from_iter(netting_sets) {
            let mut set = HashMap::from([(id.clone(), agreement)]);
            let result = self.run(&mut set)?;
            let values = result
                .xva_values
                .ok_or_else(|| QSError::EvaluationErr(format!("Missing adjustments for {id}")))?;
            if self.outputs.sensitivities {
                let risk = result.sensitivities.ok_or_else(|| {
                    QSError::EvaluationErr(format!("Missing adjustment sensitivities for {id}"))
                })?;
                for (label, derivative) in &risk {
                    *total_risk.entry(label.clone()).or_insert(0.0) += derivative;
                }
                agreement_risk.insert(id, risk.into_iter().collect());
            }
            adjustments.extend(values);
            cubes.extend(result.cubes);
        }
        cubes.sort_by(|left, right| left.trade_id.cmp(&right.trade_id));
        Ok(ExposureResult {
            cubes,
            xva_values: Some(adjustments),
            sensitivities: self
                .outputs
                .sensitivities
                .then(|| total_risk.into_iter().collect()),
            agreement_sensitivities: self.outputs.sensitivities.then_some(agreement_risk),
        })
    }

    /// Runs the full XVA pipeline.
    ///
    /// Builds a [`PreprocessorExecutor`] with preprocessing steps (fixing resolution),
    /// runs it on changed netting-set bindings, then evaluates the owned native
    /// path program for supported layouts. Other layouts capture each path and
    /// execute compiled gradients in parallel.
    ///
    /// Each [`NettingSet`] carries its own [`CsaTerms`]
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
        let key = binding_key(netting_sets);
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
        evaluate_grouped_exposure(
            &inputs.dates,
            &trades,
            &inputs.factories,
            &inputs.margins,
            &self.setup,
            self.outputs,
        )
    }

    /// Prepares the existing engine's path calculation for repeated execution.
    ///
    /// `run` returns the same cubes, adjustment values and first-risk labels.
    /// Mutated claims or CSA terms invalidate the binding. Supported simulations
    /// prepare on first use; an explicit call moves that cost before `run`.
    ///
    /// # Errors
    /// Rejects unsupported scripted/path-dependent claims and propagates market,
    /// preprocessing and native compilation errors.
    pub fn prepare(&mut self, netting_sets: &mut HashMap<String, NettingSet>) -> Result<()> {
        if binding_key(netting_sets).is_none() {
            return Err(QSError::NotImplementedErr(
                "prepared XVA claim strategy".into(),
            ));
        }
        let inputs = self.prepare_run(netting_sets)?;
        let trades = netting_sets
            .iter()
            .map(|(id, set)| (id.clone(), set.claims()))
            .collect::<HashMap<_, _>>();
        let execution = XvaExecution::prepare(
            &inputs.dates,
            &trades,
            &inputs.factories,
            &inputs.margins,
            &self.setup,
            self.execution.as_ref(),
            self.outputs,
        )?;
        self.code_reused = self
            .execution
            .as_ref()
            .is_some_and(|old| execution.shares_code_with(old));
        self.execution = Some(execution);
        self.execution_key = binding_key(netting_sets);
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
        let mut refreshed = Self::new(context, self.configuration.clone())?;
        refreshed.outputs = self.outputs;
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
    #[allow(clippy::too_many_lines)]
    fn prepare_run(
        &mut self,
        netting_sets: &mut HashMap<String, NettingSet>,
    ) -> Result<XvaRunInputs> {
        let reference_date = self.setup.model.reference_date();
        for ns in netting_sets.values() {
            if let Some(csa) = ns.csa_terms() {
                csa.validate()?;
            }
            for claim in ns
                .claims()
                .iter()
                .filter(|claim| claim.payment_date() > reference_date)
            {
                if let ClaimEvaluationStrategy::Scripted { payoff } = claim.evaluation_strategy() {
                    payoff.engine().validate_market_date(reference_date)?;
                }
            }
        }
        // 1. Build preprocessor pipeline.
        let fixing_pp = FixingPreprocessor::new(
            self.setup.model.reference_date(),
            self.setup.model.day_counter(),
            self.fixing_store.clone(),
        );

        let mut inspector = PreprocessorExecutor::new().with_preprocessor(Box::new(fixing_pp));

        // 2. Visit all netting sets in-place, assigning global indices.
        let mut ordered_sets = netting_sets.iter_mut().collect::<Vec<_>>();
        ordered_sets.sort_by_key(|(id, _)| *id);
        inspector.visit(ordered_sets.into_iter().map(|(_, set)| set));
        self.setup.requests = inspector.requests().to_vec();

        // 3. Build simulation dates.
        let max_maturity = self
            .portfolio_maturity
            .or_else(|| maximum_payment_date(netting_sets))
            .map_or_else(|| reference_date.advance(1, TimeUnit::Years), Ok)?;

        let sim_dates = if max_maturity <= reference_date {
            vec![reference_date]
        } else {
            MakeSchedule::new(reference_date, max_maturity)
                .with_frequency(self.frequency)
                .build()?
                .dates()
                .clone()
        };
        let margins = self.build_variation_margin_requests(netting_sets, &sim_dates)?;
        self.setup.model.validate_requests(&self.setup.requests)?;

        // 3b. System-curve discount factors DF(0, t_d) at the simulation
        // dates, taken from the engine's base (domestic) curve. Exposures at
        // future dates are values as of t_d; multiplying by these
        // deterministic DFs expresses every XVA in present-value terms on the
        // system curve. (Deterministic approximation: no rate sensitivity is
        // propagated through this discounting term.)
        let base_index = self.setup.model.domestic_index();
        let system_curve = self.setup.model.curve(base_index).ok_or_else(|| {
            QSError::NotFoundErr(format!("Missing system discount curve {base_index}"))
        })?;
        let system_ts = PrimalCurve::new(system_curve);
        let system_dfs: Vec<f64> = sim_dates
            .iter()
            .map(|d| system_ts.discount_factor(*d))
            .collect::<Result<Vec<f64>>>()?;

        // 4. Per-netting-set aggregator factories from each client's CSA terms.
        let mut factories: HashMap<String, Vec<Box<dyn XvaAggregatorFactory>>> = HashMap::new();
        for (id, ns) in netting_sets.iter() {
            let csa = ns.csa_terms().ok_or_else(|| {
                QSError::InvalidValueErr(format!(
                    "Netting set '{id}' has no CSA terms; build it with NettingSet::with_csa_terms"
                ))
            })?;

            // CVA: bootstrapped credit curve when assigned, flat spread otherwise.
            let cva_factory: Box<dyn XvaAggregatorFactory> =
                if let Some(credit_index) = &csa.credit_index {
                    let snapshot = self.credit_curves.get(credit_index).ok_or_else(|| {
                        QSError::NotFoundErr(format!(
                            "Netting set '{id}' references credit curve {credit_index}, but it \
                             was not bootstrapped in the pricing context"
                        ))
                    })?;
                    Box::new(CreditCurveCvaFactory {
                        pillar_dates: snapshot.pillar_dates.clone(),
                        pillar_survivals: snapshot.survivals.clone(),
                        pillar_labels: snapshot.labels.clone(),
                        recovery: csa.recovery,
                        n_paths: self.setup.model.n_paths(),
                        day_counter: snapshot.day_counter,
                        system_dfs: Some(system_dfs.clone()),
                    })
                } else {
                    Box::new(CvaFactory {
                        credit_spread: csa.credit_spread,
                        recovery: csa.recovery,
                        n_paths: self.setup.model.n_paths(),
                        system_dfs: Some(system_dfs.clone()),
                    })
                };

            // FVA: funding curve when assigned, explicit spread term
            // structure otherwise, flat spread as fallback.
            let fva_factory =
                self.build_fva_factory(id, csa, &system_ts, &system_dfs, &sim_dates)?;

            factories.insert(id.clone(), vec![cva_factory, fva_factory]);
        }

        Ok(XvaRunInputs {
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
            let Some(csa) = ns.csa_terms().filter(|terms| terms.variation_margin) else {
                continue;
            };
            if self.setup.model.curve(&csa.collateral_index).is_none() {
                return Err(QSError::NotFoundErr(format!(
                    "Netting set '{id}' requires simulated CSA remuneration curve {}",
                    csa.collateral_index
                )));
            }
            let fx_request_index =
                if csa.collateral_currency == self.setup.model.domestic_currency() {
                    None
                } else {
                    if !self.setup.model.has_fx_model(csa.collateral_currency) {
                        return Err(QSError::NotFoundErr(format!(
                            "Netting set '{id}' requires an FX model for collateral currency {}",
                            csa.collateral_currency
                        )));
                    }
                    let slot = self.setup.requests.len();
                    self.setup.requests.push(SimulationRequest {
                        fx_request: Some(FxRequest::single(csa.collateral_currency)),
                        ..SimulationRequest::default()
                    });
                    Some(slot)
                };
            let accrual_request_indices = dates
                .iter()
                .skip(1)
                .map(|&date| {
                    let slot = self.setup.requests.len();
                    self.setup.requests.push(SimulationRequest {
                        expiration_date: Some(date),
                        discount_request: Some(DiscountRequest::new(
                            csa.collateral_index.clone(),
                            date,
                        )),
                        ..SimulationRequest::default()
                    });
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

    /// Builds the FVA aggregator factory for one netting set from its CSA
    /// terms: funding curve when assigned (with any explicit spread curve
    /// applied as an additive overlay on top), explicit spread term
    /// structure otherwise, flat spread as fallback.
    fn build_fva_factory(
        &self,
        id: &str,
        csa: &CsaTerms,
        system_ts: &PrimalCurve<'_>,
        system_dfs: &[f64],
        sim_dates: &[Date],
    ) -> Result<Box<dyn XvaAggregatorFactory>> {
        if let Some(curve) = &csa.funding_spread_curve {
            for date in sim_dates {
                let spread = curve.zero_rate(*date)?;
                if !spread.is_finite() {
                    return Err(QSError::InvalidValueErr(format!(
                        "Non-finite funding spread at {date}"
                    )));
                }
            }
        }

        if let Some(funding_index) = &csa.funding_index {
            let snapshot = self.funding_curves.get(funding_index).ok_or_else(|| {
                QSError::NotFoundErr(format!(
                    "Netting set '{id}' references funding curve {funding_index}, but it was \
                     not bootstrapped in the pricing context"
                ))
            })?;
            let funding_ts = PrimalCurve::new(snapshot.as_ref());
            let nodes = funding_ts.nodes().ok_or_else(|| {
                QSError::NotFoundErr(format!("Funding curve {funding_index} has no nodes"))
            })?;
            // Forward funding spreads over the system curve, one per
            // funding-curve node bucket (assigned to the bucket's right
            // endpoint).
            let dc = funding_ts
                .day_counter()
                .ok_or_else(|| QSError::ValueNotSetErr("Funding curve day count".into()))?;
            let ref_date = self.setup.model.reference_date();
            let mut pillar_dates = Vec::new();
            let mut pillar_spreads = Vec::new();
            let mut prev = ref_date;
            for (date, _) in nodes.iter().filter(|(date, _)| *date > ref_date) {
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
            let mut labels = snapshot.pillar_labels().unwrap_or_default();
            if labels.len() != pillar_dates.len() {
                labels = pillar_dates
                    .iter()
                    .map(|d| format!("{funding_index}.{d}"))
                    .collect();
            }
            Ok(Box::new(FundingCurveFvaFactory {
                pillar_dates,
                pillar_spreads,
                pillar_labels: labels,
                spread_curve: csa.funding_spread_curve.clone(),
                n_paths: self.setup.model.n_paths(),
                day_counter: dc,
                system_dfs: Some(system_dfs.to_vec()),
            }))
        } else if csa.funding_spread_curve.is_some() {
            Ok(Box::new(FundingCurveFvaFactory {
                pillar_dates: Vec::new(),
                pillar_spreads: Vec::new(),
                pillar_labels: Vec::new(),
                spread_curve: csa.funding_spread_curve.clone(),
                n_paths: self.setup.model.n_paths(),
                day_counter: DayCounter::Actual365,
                system_dfs: Some(system_dfs.to_vec()),
            }))
        } else {
            Ok(Box::new(FvaFactory {
                funding_spread: csa.funding_spread,
                n_paths: self.setup.model.n_paths(),
                system_dfs: Some(system_dfs.to_vec()),
            }))
        }
    }
}

/// Snapshot of a bootstrapped credit (survival) curve. The reference-date
/// node (`S = 1`) is excluded.
#[derive(Clone)]
struct CreditCurveSnapshot {
    pillar_dates: Vec<Date>,
    survivals: Vec<f64>,
    labels: Vec<String>,
    day_counter: DayCounter,
}

struct ExposureSetup {
    model: LgmSimulation,
    requests: Vec<SimulationRequest>,
}

impl XvaModelSetup for ExposureSetup {
    fn n_paths(&self) -> usize {
        self.model.n_paths()
    }

    fn with_model<R>(&self, dates: &[Date], callback: &mut ModelCallback<'_, R>) -> Result<R> {
        self.model.with_model(&mut |model, leaves| {
            model.set_evaluation_dates(dates.to_vec());
            model.set_requests(self.requests.clone());
            callback(model, leaves)
        })
    }
}

#[cfg(test)]
mod preparation_tests {
    use super::*;
    use crate::prelude::*;
    use crate::xva::claimevaluationstrategy::ClaimEvaluationStrategy;
    use std::collections::BTreeMap;
    use std::{cell::RefCell, rc::Rc};

    /// Builds the XVA engine, claims and market used by preparation regressions.
    fn fixture(
        margin: bool,
        discount: f64,
    ) -> Result<(XvaEngine, HashMap<String, NettingSet>, PricingContext)> {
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
        .with_ift_sensitivities(vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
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
        let engine = XvaEngine::new(
            &context,
            XvaEngineConfig {
                model_configs: vec![LgmModelConfig {
                    market_index: MarketIndex::SOFR,
                    lambda: Some(0.05),
                    driver: None,
                    parameter_source: Some(ParameterSource::Fixed(
                        GaussianRateModelParameters::new(0.015),
                    )),
                }],
                fx_configs: vec![],
                n_paths: 64,
                seed: 42,
                frequency: Frequency::Quarterly,
            },
        )?;
        let terms = CsaTerms {
            collateral_index: MarketIndex::SOFR,
            collateral_currency: Currency::USD,
            variation_margin: margin,
            counterparty_threshold: 15.0,
            own_threshold: 20.0,
            minimum_transfer_amount: 5.0,
            credit_spread: 0.01,
            recovery: 0.4,
            funding_spread: 0.005,
            funding_spread_curve: None,
            funding_index: None,
            credit_index: None,
        };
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
        let floating = ContingentClaim::new(
            "floating".into(),
            1,
            maturity,
            Some(reference),
            Some(reference),
            Some(maturity),
            Currency::USD,
            None,
            5_000.0,
            Side::PayShort,
            ClaimEvaluationStrategy::LinearRate {
                spread: 0.001,
                day_counter: DayCounter::Actual365,
            },
            Some(MarketIndex::SOFR),
        );
        Ok((
            engine,
            HashMap::from([(
                "client".into(),
                NettingSet::with_csa_terms(vec![fixed, floating], terms),
            )]),
            context,
        ))
    }
    /// Indexes adjustment results by netting set and measure.
    fn values(result: &ExposureResult) -> BTreeMap<String, f64> {
        result
            .xva_values
            .as_ref()
            .into_iter()
            .flatten()
            .map(|value| {
                (
                    format!("{}.{}", value.netting_set, value.measure),
                    value.value,
                )
            })
            .collect()
    }
    /// Indexes every published first-risk row for exact label comparison.
    fn risks(result: &ExposureResult) -> BTreeMap<String, f64> {
        result
            .sensitivities
            .as_ref()
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }
    /// Compares complete prepared and per-path numerical results in the XVA fixture.
    fn check(actual: &ExposureResult, expected: &ExposureResult) {
        assert_eq!(actual.cubes.len(), expected.cubes.len());
        for (actual, expected) in actual.cubes.iter().zip(&expected.cubes) {
            assert_eq!(actual.trade_id, expected.trade_id);
            assert_eq!(actual.dates, expected.dates);
            assert_eq!(actual.npvs.len(), expected.npvs.len());
            for (actual, expected) in actual
                .npvs
                .iter()
                .flatten()
                .zip(expected.npvs.iter().flatten())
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
    /// Evaluates the per-path compiler route independently of the prepared program.
    fn reference(
        engine: &mut XvaEngine,
        sets: &mut HashMap<String, NettingSet>,
    ) -> Result<ExposureResult> {
        let inputs = engine.prepare_run(sets)?;
        let trades = sets
            .iter()
            .map(|(id, set)| (id.clone(), set.claims()))
            .collect::<HashMap<_, _>>();
        evaluate_grouped_exposure(
            &inputs.dates,
            &trades,
            &inputs.factories,
            &inputs.margins,
            &engine.setup,
            engine.outputs,
        )
    }

    /// Checks automatic preparation matches reference for small runs.
    #[test]
    fn automatic_preparation_matches_reference_for_small_runs() -> Result<()> {
        for margin in [false, true] {
            let (mut engine, mut sets, _) = fixture(margin, 0.94)?;
            let expected = reference(&mut engine, &mut sets)?;
            assert!(engine.setup.model.n_paths() < 1_000);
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
    fn prepared_execution_tracks_only_the_selected_outputs() -> Result<()> {
        let (mut engine, mut sets, _) = fixture(true, 0.94)?;
        let combined = engine.run(&mut sets)?;
        let mut engine = engine.with_outputs(ExposureOutputs {
            cubes: Some(CubeGrouping::NettingSet),
            sensitivities: false,
        });
        let exposure_only = engine.run(&mut sets)?;
        assert!(exposure_only.sensitivities.is_none());
        assert_eq!(values(&exposure_only), values(&combined));
        assert_eq!(exposure_only.cubes[0].npvs, combined.cubes[0].npvs);
        let mut engine = engine.with_outputs(ExposureOutputs {
            cubes: None,
            sensitivities: true,
        });
        let risk_only = engine.run(&mut sets)?;
        assert!(risk_only.cubes.is_empty());
        assert_eq!(risks(&risk_only), risks(&combined));
        Ok(())
    }

    /// Checks quote refresh reuses code and refreshes values and risk.
    #[test]
    fn quote_refresh_reuses_code_and_refreshes_values_and_risk() -> Result<()> {
        let (mut engine, mut sets, _) = fixture(true, 0.94)?;
        engine.prepare(&mut sets)?;
        let old = engine.run(&mut sets)?;
        let (mut fresh, mut fresh_sets, context) = fixture(true, 0.91)?;
        let expected = reference(&mut fresh, &mut fresh_sets)?;
        engine.update_market(&context)?;
        engine.prepare(&mut sets)?;
        assert!(engine.preparation_reused_code());
        let current = engine.run(&mut sets)?;
        check(&current, &expected);
        assert_ne!(values(&old), values(&current));
        assert_ne!(risks(&old), risks(&current));
        Ok(())
    }

    /// Checks claim mutation invalidates prepared values.
    #[test]
    fn claim_mutation_invalidates_prepared_values() -> Result<()> {
        let (mut engine, mut sets, _) = fixture(false, 0.94)?;
        engine.prepare(&mut sets)?;
        let old = engine.run(&mut sets)?;
        sets.get_mut("client").unwrap().claims_vec_mut().remove(0);
        let expected = reference(&mut engine, &mut sets)?;
        engine.prepare(&mut sets)?;
        let current = engine.run(&mut sets)?;
        check(&current, &expected);
        assert_ne!(values(&old), values(&current));
        Ok(())
    }
}
