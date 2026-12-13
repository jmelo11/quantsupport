use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{
    core::{
        collateral::SingleCurveCSADiscountPolicy,
        elements::curveelement::DividendCurveElement,
        forwardmarket::configuration::MarketAdvancementDetails,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            constructedelementstore::ConstructedElementStore,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            marketview::{MarketCache, MarketView},
        },
        pricerconfiguration::{InstrumentType, PricerConfiguration},
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    models::modelconfiguration::SimulationConfiguration,
    quotes::{
        fixingstore::FixingStore, fxstore::FxStore, quote::Level, quoteselector::QuoteSelector,
        quotestore::QuoteStore,
    },
    rates::bootstrapping::{
        bootstrapdiscountpolicy::BootstrapDiscountPolicy,
        creditcurvebootstrapper::CreditCurveBootstrapper,
        creditcurveconfiguration::CreditCurveConfiguration, curveconfiguration::CurveConfiguration,
        multicurvebootstrapper::MultiCurveBootstrapper,
    },
    simulations::simulationbuilder::SimulationBuilder,
    time::{date::Date, datetime::DateTime},
    utils::errors::{QSError, Result},
    volatility::{
        volatilitycubebuilder::VolatilityCubeBuilder,
        volatilitycubeconfiguration::VolatilityCubeConfiguration,
        volatilitysurfacebuilder::VolatilitySurfaceBuilder,
        volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
    },
};

/// Market inputs, construction configuration, and cached valuation dependencies.
///
/// The quote store's reference date is the evaluation date. [`Self::new`] uses
/// mid quotes, USD as base currency, and SOFR as the base collateral index;
/// callers must supply the observations or runtime objects needed for pricing.
///
/// A pricer's market-data request constructs only its required dependencies
/// through a cached [`MarketView`]. [`Self::initialize`] instead validates the
/// configuration and eagerly builds all configured objects. Neither operation
/// makes this context the owner of an AD capture: recording is thread-local and
/// managed by valuation engines.
///
/// Input-setting methods invalidate constructed caches and the selected snapshot
/// timestamp. Cloning a context copies its inputs but can share reference-counted
/// runtime objects and caches; a clone is not a guarantee of independent AD state.
#[derive(Clone)]
pub struct PricingContext {
    /// The quote store provides access to direct market data quotes and reference date information.
    quote_store: QuoteStore,
    /// Quote level used for market construction and model calibration.
    quote_level: Level,
    /// The fixing store provides access to historical fixing values for indices and other reference data.
    fixing_store: FixingStore,
    /// Exchange rate store for FX spot rates used in cross-currency discounting.
    fx_store: FxStore,
    /// Curve specifications for curve construction.    
    curve_configurations: Vec<CurveConfiguration>,
    /// Direct quote-based dividend curve specifications.
    dividend_curve_configurations: Vec<CurveConfiguration>,
    /// Credit (survival) curve specifications.
    credit_curve_configurations: Vec<CreditCurveConfiguration>,
    /// Volatility surface specifications.
    volatility_surface_configurations: Vec<VolatilitySurfaceConfiguration>,
    /// Volatility cube specifications.
    volatility_cube_configurations: Vec<VolatilityCubeConfiguration>,
    /// Model-driven Monte Carlo simulation specifications.
    simulation_configurations: Vec<SimulationConfiguration>,
    /// Instrument-level pricer selections and their typed model assignments.
    pricer_configurations: Vec<PricerConfiguration>,
    /// Constructed market data elements, such as discount curves, volatility surfaces, among others.
    constructed_elements: ConstructedElementStore,
    /// Market objects and construction snapshots cached by request-driven market views.
    request_cache: MarketCache,
    /// Caller-supplied runtime objects retained when constructed caches are invalidated.
    supplied_elements: ConstructedElementStore,
    /// Selected market observation instant, cleared when market inputs change.
    snapshot_timestamp: Option<DateTime>,
    market_advancement_details: Option<MarketAdvancementDetails>,
    /// Base collateral currency used for curve construction and default discounting; defaults to USD.
    base_currency: Currency,
    /// Base collateral remuneration index used with the base currency; defaults to SOFR.
    base_index: MarketIndex,
    /// Per-currency discount curves replacing `Collateral(currency, base)` curves.
    collateral_curves: Vec<(Currency, MarketIndex)>,
    /// Requires stored index fixings strictly before evaluation when true (the default).
    /// Today and future observations are projected; false projects every observation.
    anchor_fixings: bool,
}

impl Default for PricingContext {
    fn default() -> Self {
        Self::new()
    }
}

impl PricingContext {
    /// Clears snapshot identity and cached market data while retaining supplied elements.
    fn invalidate_market(&mut self) {
        self.snapshot_timestamp = None;
        self.market_advancement_details = None;
        self.request_cache = MarketCache::default();
        self.constructed_elements = self.supplied_elements.clone();
    }

    /// Sets the default collateral policy used to construct curves.
    #[must_use]
    pub fn with_csa_policy(mut self, policy: &SingleCurveCSADiscountPolicy) -> Self {
        self.invalidate_market();
        self.base_currency = policy.base_currency();
        self.base_index = policy.collateral_index().clone();
        self.collateral_curves = policy.collateral_curves().to_vec();
        self
    }

    /// Returns the default collateral policy for derivative valuation and
    /// curve construction, including its per-currency collateral curves.
    #[must_use]
    pub fn csa_policy(&self) -> SingleCurveCSADiscountPolicy {
        let mut policy =
            SingleCurveCSADiscountPolicy::new(self.base_index.clone(), self.base_currency);
        for (currency, index) in &self.collateral_curves {
            policy = policy.with_collateral_curve(*currency, index.clone());
        }
        policy
    }

    /// Creates a new pricing data context.
    #[must_use]
    pub fn new() -> Self {
        Self {
            quote_store: QuoteStore::default(),
            quote_level: Level::Mid,
            fixing_store: FixingStore::default(),
            fx_store: FxStore::default(),
            curve_configurations: Vec::new(),
            dividend_curve_configurations: Vec::new(),
            credit_curve_configurations: Vec::new(),
            volatility_surface_configurations: Vec::new(),
            volatility_cube_configurations: Vec::new(),
            simulation_configurations: Vec::new(),
            pricer_configurations: Vec::new(),
            constructed_elements: ConstructedElementStore::default(),
            request_cache: MarketCache::default(),
            supplied_elements: ConstructedElementStore::default(),
            snapshot_timestamp: None,
            market_advancement_details: None,
            base_currency: Currency::USD, // Default base currency
            base_index: MarketIndex::SOFR,
            collateral_curves: Vec::new(),
            anchor_fixings: true,
        }
    }

    /// Selects whether historical index observations require stored fixings.
    /// Defaults to true. False projects all observation dates from curves.
    #[must_use]
    pub const fn with_anchor_fixings(mut self, enabled: bool) -> Self {
        self.anchor_fixings = enabled;
        self
    }

    /// Whether historical observations are anchored to the fixing store.
    #[must_use]
    pub const fn anchor_fixings(&self) -> bool {
        self.anchor_fixings
    }

    /// Returns the original quote store.
    #[must_use]
    pub const fn quote_store(&self) -> &QuoteStore {
        &self.quote_store
    }

    /// Returns the selected observation instant, or none after inputs change.
    #[must_use]
    pub const fn snapshot_timestamp(&self) -> Option<DateTime> {
        self.snapshot_timestamp
    }

    /// Sets the observation instant associated with this context's inputs.
    ///
    /// Changing market inputs clears this timestamp.
    #[must_use]
    pub const fn with_snapshot_timestamp(mut self, timestamp: DateTime) -> Self {
        self.snapshot_timestamp = Some(timestamp);
        self
    }

    /// Describes the source observations and assumptions of a generated forward market.
    #[must_use]
    pub const fn market_advancement_details(&self) -> Option<&MarketAdvancementDetails> {
        self.market_advancement_details.as_ref()
    }

    /// Records the source date, source scenario, and advancement assumptions.
    #[must_use]
    pub fn with_market_advancement_details(mut self, details: MarketAdvancementDetails) -> Self {
        self.market_advancement_details = Some(details);
        self
    }

    /// Returns whether runtime market objects were supplied directly.
    #[must_use]
    pub fn has_supplied_elements(&self) -> bool {
        !self.supplied_elements.is_empty()
    }

    /// Returns the cache shared by base-market request views.
    #[must_use]
    pub const fn request_cache(&self) -> &MarketCache {
        &self.request_cache
    }

    /// Returns the fixings store.
    #[must_use]
    pub const fn fixing_store(&self) -> &FixingStore {
        &self.fixing_store
    }

    /// Returns the exchange rate store.
    #[must_use]
    pub const fn fx_store(&self) -> &FxStore {
        &self.fx_store
    }

    /// Sets the quote store.
    #[must_use]
    pub fn with_quote_store(mut self, quote_store: QuoteStore) -> Self {
        self.invalidate_market();
        self.quote_store = quote_store;
        self
    }

    /// Selects the quote level for market construction and model calibration.
    /// Defaults to [`Level::Mid`]. Call [`Self::initialize`] after changing it
    /// to rebuild configured market objects. Missing levels produce an error.
    #[must_use]
    pub fn with_quote_level(mut self, quote_level: Level) -> Self {
        self.invalidate_market();
        self.quote_level = quote_level;
        self
    }

    /// Returns the quote level used for market construction and calibration.
    #[must_use]
    pub const fn quote_level(&self) -> Level {
        self.quote_level
    }

    /// Sets the base currency of the context.
    #[must_use]
    pub fn with_base_currency(mut self, base_currency: Currency) -> Self {
        self.invalidate_market();
        self.base_currency = base_currency;
        self
    }

    /// Sets the base collateral remuneration index.
    #[must_use]
    pub fn with_base_index(mut self, base_index: MarketIndex) -> Self {
        self.invalidate_market();
        self.base_index = base_index;
        self
    }

    /// Sets the fixing store.
    #[must_use]
    pub fn with_fixing_store(mut self, fixing_store: FixingStore) -> Self {
        self.invalidate_market();
        self.fixing_store = fixing_store;
        self
    }

    /// Sets the FX store.
    #[must_use]
    pub fn with_fx_store(mut self, fx_store: FxStore) -> Self {
        self.invalidate_market();
        self.fx_store = fx_store;
        self
    }

    /// Sets the constructed elements store, replacing any previously registered elements.
    #[must_use]
    pub fn with_constructed_elements(
        mut self,
        constructed_elements: ConstructedElementStore,
    ) -> Self {
        self.snapshot_timestamp = None;
        self.request_cache = MarketCache::default();
        self.supplied_elements = constructed_elements.clone();
        self.constructed_elements = constructed_elements;
        self
    }

    /// Sets direct quote-based dividend curve configurations.
    #[must_use]
    pub fn with_dividend_curve_configurations(mut self, configs: Vec<CurveConfiguration>) -> Self {
        self.invalidate_market();
        self.dividend_curve_configurations = configs;
        self
    }

    /// Returns dividend curve construction inputs.
    #[must_use]
    pub const fn dividend_curve_configurations(&self) -> &Vec<CurveConfiguration> {
        &self.dividend_curve_configurations
    }

    /// Sets the curve configurations for bootstrapping.
    #[must_use]
    pub fn with_curve_configurations(mut self, configs: Vec<CurveConfiguration>) -> Self {
        self.invalidate_market();
        self.curve_configurations = configs;
        self
    }

    /// Sets the credit curve configurations for bootstrapping.
    #[must_use]
    pub fn with_credit_curve_configurations(
        mut self,
        configs: Vec<CreditCurveConfiguration>,
    ) -> Self {
        self.invalidate_market();
        self.credit_curve_configurations = configs;
        self
    }

    /// Sets the volatility surface configurations.
    #[must_use]
    pub fn with_volatility_surface_configurations(
        mut self,
        configs: Vec<VolatilitySurfaceConfiguration>,
    ) -> Self {
        self.invalidate_market();
        self.volatility_surface_configurations = configs;
        self
    }

    /// Sets the volatility cube configurations.
    #[must_use]
    pub fn with_volatility_cube_configurations(
        mut self,
        configs: Vec<VolatilityCubeConfiguration>,
    ) -> Self {
        self.invalidate_market();
        self.volatility_cube_configurations = configs;
        self
    }

    /// Sets the model-driven simulation configurations.
    #[must_use]
    pub fn with_simulation_configurations(mut self, configs: Vec<SimulationConfiguration>) -> Self {
        self.invalidate_market();
        self.simulation_configurations = configs;
        self
    }

    /// Sets instrument-level pricer configurations loaded from typed data or
    /// JSON.
    #[must_use]
    pub fn with_pricer_configurations(mut self, configs: Vec<PricerConfiguration>) -> Self {
        self.invalidate_market();
        self.pricer_configurations = configs;
        self
    }

    /// Returns the curve configurations used for bootstrapping.
    #[must_use]
    pub const fn curve_configurations(&self) -> &Vec<CurveConfiguration> {
        &self.curve_configurations
    }

    /// Returns the credit curve configurations used for bootstrapping.
    #[must_use]
    pub const fn credit_curve_configurations(&self) -> &Vec<CreditCurveConfiguration> {
        &self.credit_curve_configurations
    }

    /// Returns the volatility surface configurations.
    #[must_use]
    pub const fn volatility_surface_configurations(&self) -> &Vec<VolatilitySurfaceConfiguration> {
        &self.volatility_surface_configurations
    }

    /// Returns the volatility cube configurations.
    #[must_use]
    pub const fn volatility_cube_configurations(&self) -> &Vec<VolatilityCubeConfiguration> {
        &self.volatility_cube_configurations
    }

    /// Returns the model-driven simulation configurations.
    #[must_use]
    pub const fn simulation_configurations(&self) -> &Vec<SimulationConfiguration> {
        &self.simulation_configurations
    }

    /// Returns all instrument-level pricer configurations.
    #[must_use]
    pub const fn pricer_configurations(&self) -> &Vec<PricerConfiguration> {
        &self.pricer_configurations
    }

    /// Returns the configuration for one instrument family, if supplied.
    #[must_use]
    pub fn pricer_configuration(
        &self,
        instrument_type: InstrumentType,
    ) -> Option<&PricerConfiguration> {
        self.pricer_configurations
            .iter()
            .find(|configuration| configuration.instrument_type() == instrument_type)
    }

    /// Returns the current reference date.
    #[must_use]
    pub const fn evaluation_date(&self) -> Date {
        self.quote_store.reference_date()
    }

    /// Returns explicitly supplied and eagerly initialized market objects.
    ///
    /// Objects constructed by lazy requests live in [`Self::request_cache`];
    /// this accessor is not an inventory of everything requested so far.
    #[must_use]
    pub const fn constructed_elements(&self) -> &ConstructedElementStore {
        &self.constructed_elements
    }

    /// Returns a mutable reference to the constructed elements store.
    pub fn constructed_elements_mut(&mut self) -> &mut ConstructedElementStore {
        self.snapshot_timestamp = None;
        self.request_cache.clear();
        &mut self.constructed_elements
    }

    /// Returns the base currency.
    #[must_use]
    pub const fn base_currency(&self) -> Currency {
        self.base_currency
    }

    /// Returns the base index.
    #[must_use]
    pub const fn base_index(&self) -> &MarketIndex {
        &self.base_index
    }

    /// Validates pricing configuration and eagerly constructs all configured
    /// market objects in dependency order.
    ///
    /// Discount/forward curves precede credit curves, volatility grids, and
    /// stored simulations. Existing constructed state is reset to explicitly
    /// supplied elements before construction. Failure can therefore leave a
    /// partially rebuilt store; it does not restore the previous market.
    /// A successful call seeds the request cache for subsequent lazy valuations.
    ///
    /// # Errors
    /// Returns an error for duplicate or incompatible configuration or failed
    /// curve, volatility, or simulation construction.
    pub fn initialize(&mut self) -> Result<()> {
        self.validate()?;
        self.request_cache.clear();
        self.constructed_elements = self.supplied_elements.clone();
        // Bootstrap discount curves.
        let policy = BootstrapDiscountPolicy::from_csa_policy(self.csa_policy());
        let bootstrapper = MultiCurveBootstrapper::new(self.curve_configurations.clone(), policy)
            .with_market_stores(&self.fx_store, &self.fixing_store);
        let (curves, snapshots) = bootstrapper
            .bootstrap_with_snapshots(self.quote_store(), self.quote_level)
            .map_err(|error| error.context("bootstrapping discount curves"))?;
        for (index, curve) in curves {
            self.constructed_elements
                .discount_curves_mut()
                .insert(index, curve);
        }

        // Dividend curves use direct zero-rate or discount-factor quotes.
        let dividend_curves = self.build_dividend_curves(self.quote_store())?;
        self.constructed_elements
            .dividend_curves_mut()
            .extend(dividend_curves);

        // Bootstrap credit (survival) curves. Runs after the discount curves
        // since CDS pillar instruments are discounted with them.
        if !self.credit_curve_configurations.is_empty() {
            let credit_bootstrapper =
                CreditCurveBootstrapper::new(self.credit_curve_configurations.clone());
            let credit_curves = credit_bootstrapper
                .bootstrap(
                    self.quote_store(),
                    self.quote_level,
                    self.constructed_elements.discount_curves(),
                )
                .map_err(|error| error.context("bootstrapping credit curves"))?;
            for (index, curve) in credit_curves {
                self.constructed_elements
                    .credit_curves_mut()
                    .insert(index, curve);
            }
        }

        // Build volatility surfaces.
        if !self.volatility_surface_configurations.is_empty() {
            let surface_builder =
                VolatilitySurfaceBuilder::new(self.volatility_surface_configurations.clone());
            let surfaces = surface_builder
                .build(self.quote_store(), self.quote_level)
                .map_err(|error| error.context("initializing volatility surfaces"))?;
            for (index, surface) in surfaces {
                self.constructed_elements
                    .volatility_surfaces_mut()
                    .insert(index, surface);
            }
        }

        // Build volatility cubes.
        if !self.volatility_cube_configurations.is_empty() {
            let cube_builder =
                VolatilityCubeBuilder::new(self.volatility_cube_configurations.clone());
            let cubes = cube_builder
                .build(self.quote_store(), self.quote_level)
                .map_err(|error| error.context("initializing volatility cubes"))?;
            for (index, cube) in cubes {
                self.constructed_elements
                    .volatility_cubes_mut()
                    .insert(index, cube);
            }
        }

        // Build model-driven Monte Carlo simulations. Runs last so that
        // models can consume the constructed curves, surfaces, and cubes.
        if !self.simulation_configurations.is_empty() {
            let simulation_builder = SimulationBuilder::new(self.simulation_configurations.clone());
            let simulations = simulation_builder
                .build(
                    &self.constructed_elements,
                    self.quote_store(),
                    &self.fixing_store,
                    self.quote_level,
                )
                .map_err(|error| error.context("building Monte Carlo simulations"))?;
            for (index, simulation) in simulations {
                self.constructed_elements
                    .simulations_mut()
                    .insert(index, simulation);
            }
        }

        self.request_cache
            .seed(self.constructed_elements.clone(), snapshots);
        Ok(())
    }
    /// Builds configured dividend curves from selected market quotes.
    ///
    /// # Errors
    /// Returns an error when quotes or construction dependencies are missing.
    pub fn build_dividend_curves(
        &self,
        selector: &impl QuoteSelector,
    ) -> Result<HashMap<MarketIndex, crate::core::elements::curveelement::DividendCurveElement>>
    {
        let policy = BootstrapDiscountPolicy::from_csa_policy(self.csa_policy());
        let curves =
            MultiCurveBootstrapper::new(self.dividend_curve_configurations.clone(), policy)
                .with_market_stores(&self.fx_store, &self.fixing_store)
                .bootstrap(selector, self.quote_level)?;
        curves
            .into_iter()
            .map(|(index, element)| {
                let curve = element.curve().clone_curve()?;
                Ok((
                    index.clone(),
                    DividendCurveElement::new(
                        index,
                        std::rc::Rc::new(std::cell::RefCell::new(curve)),
                    ),
                ))
            })
            .collect()
    }

    /// Validates pricer compatibility and unique market configuration indices.
    ///
    /// # Errors
    /// Returns an error for duplicate configurations or incompatible pricers.
    pub fn validate(&self) -> Result<()> {
        let mut configured_instruments = HashSet::new();
        for configuration in &self.pricer_configurations {
            configuration.validate().map_err(|error| {
                error.context(format!(
                    "validating pricer configuration for {:?}",
                    configuration.instrument_type()
                ))
            })?;
            if !configured_instruments.insert(configuration.instrument_type()) {
                return Err(QSError::InvalidValueErr(format!(
                    "Duplicate pricer configuration for instrument type {:?}",
                    configuration.instrument_type()
                )));
            }
        }

        for (kind, indices) in [
            (
                "curve",
                self.curve_configurations
                    .iter()
                    .map(CurveConfiguration::market_index)
                    .collect::<Vec<_>>(),
            ),
            (
                "dividend curve",
                self.dividend_curve_configurations
                    .iter()
                    .map(CurveConfiguration::market_index)
                    .collect(),
            ),
            (
                "credit curve",
                self.credit_curve_configurations
                    .iter()
                    .map(CreditCurveConfiguration::market_index)
                    .collect(),
            ),
            (
                "volatility surface",
                self.volatility_surface_configurations
                    .iter()
                    .map(VolatilitySurfaceConfiguration::market_index)
                    .collect(),
            ),
            (
                "volatility cube",
                self.volatility_cube_configurations
                    .iter()
                    .map(VolatilityCubeConfiguration::market_index)
                    .collect(),
            ),
            (
                "simulation",
                self.simulation_configurations
                    .iter()
                    .map(SimulationConfiguration::market_index)
                    .collect(),
            ),
        ] {
            let mut seen = HashSet::new();
            for index in indices {
                if !seen.insert(index) {
                    return Err(QSError::InvalidValueErr(format!(
                        "Duplicate {kind} configuration for {index}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Resolves a request using the supplied constructed objects and quote selector.
    ///
    /// Fixings, FX rates, pricer configurations and the quote level come from this
    /// context. Required constructed objects must already exist in `store`.
    ///
    /// # Errors
    /// Returns an error if required constructed objects, fixings, FX rates,
    /// pricer configurations or calibration quotes are unavailable.
    #[allow(clippy::too_many_lines)]
    pub fn resolve_request(
        &self,
        request: &MarketDataRequest,
        store: &ConstructedElementStore,
        selector: &impl QuoteSelector,
    ) -> Result<MarketData> {
        // 1. Resolve constructed elements from the internal store.
        let mut constructed_elements = ConstructedElementStore::default();
        if let Some(element_requests) = request.constructed_elements_request() {
            for req in element_requests {
                match req {
                    ConstructedElementRequest::DiscountCurve { market_index } => {
                        let curve = store.discount_curve(market_index).ok_or_else(|| {
                            QSError::NotFoundErr(format!(
                                "Discount curve not found for index {market_index}"
                            ))
                        })?;
                        constructed_elements
                            .discount_curves_mut()
                            .insert(market_index.clone(), curve.clone());
                    }
                    ConstructedElementRequest::OptionalDividendCurve { market_index } => {
                        if let Some(curve) = store.dividend_curve(market_index) {
                            constructed_elements
                                .dividend_curves_mut()
                                .insert(market_index.clone(), curve.clone());
                        }
                    }
                    ConstructedElementRequest::DividendCurve { market_index } => {
                        let curve = store.dividend_curve(market_index).ok_or_else(|| {
                            QSError::NotFoundErr(format!(
                                "Dividend curve not found for index {market_index}"
                            ))
                        })?;
                        constructed_elements
                            .dividend_curves_mut()
                            .insert(market_index.clone(), curve.clone());
                    }
                    ConstructedElementRequest::CreditCurve { market_index } => {
                        let curve = store.credit_curve(market_index).ok_or_else(|| {
                            QSError::NotFoundErr(format!(
                                "Credit curve not found for index {market_index}"
                            ))
                        })?;
                        constructed_elements
                            .credit_curves_mut()
                            .insert(market_index.clone(), curve.clone());
                    }
                    ConstructedElementRequest::VolatilitySurface { market_index } => {
                        let surface = store.volatility_surface(market_index).ok_or_else(|| {
                            QSError::NotFoundErr(format!(
                                "Volatility surface not found for index {market_index}"
                            ))
                        })?;
                        constructed_elements
                            .volatility_surfaces_mut()
                            .insert(market_index.clone(), surface.clone());
                    }
                    ConstructedElementRequest::VolatilityCube { market_index } => {
                        let cube = store.volatility_cube(market_index).ok_or_else(|| {
                            QSError::NotFoundErr(format!(
                                "Volatility cube not found for index {market_index}"
                            ))
                        })?;
                        constructed_elements
                            .volatility_cubes_mut()
                            .insert(market_index.clone(), cube.clone());
                    }
                    // probably this will be moved out
                    ConstructedElementRequest::Simulation { market_index } => {
                        let sim = store.simulations().get(market_index).ok_or_else(|| {
                            QSError::NotFoundErr(format!(
                                "Simulation not found for index {market_index}"
                            ))
                        })?;
                        constructed_elements
                            .simulations_mut()
                            .insert(market_index.clone(), sim.clone());
                    }
                }
            }
        }

        // 2. Resolve fixings from the fixing store.
        let mut fixings: HashMap<MarketIndex, BTreeMap<Date, f64>> = HashMap::new();
        if let Some(fixing_requests) = request.fixings_request() {
            for fix_req in fixing_requests {
                let market_index = fix_req.market_index();
                let date = fix_req.date();
                let value = match self.fixing_store.fixing(market_index, date) {
                    Ok(value) => value,
                    Err(_) if fix_req.missing_fixing_allowed() => continue,
                    Err(error) => return Err(error),
                };
                fixings
                    .entry(market_index.clone())
                    .or_default()
                    .insert(date, value);
            }
        }

        // 3. Validate requested FX paths and retain original spot observations.
        // Differentiating a synthesized inverse/pair as a fresh quote would
        // report risk in coordinates that do not exist in the input store.
        let fx_store = if let Some(fx_requests) = request.fx_request() {
            for fx_req in fx_requests {
                if let Some(quote_ccy) = fx_req.quote() {
                    let _ = self.fx_store.get_fx_rate(fx_req.base(), quote_ccy)?;
                }
            }
            // Conversion to the context base is composed on the pricer's AD capture.
            if fx_requests
                .iter()
                .any(|request| request.is_pair() || request.base() != self.base_currency)
            {
                FxStore::from_records(self.fx_store.records())
            } else {
                FxStore::new()
            }
        } else {
            FxStore::new()
        };

        // 4. Assemble final MarketData.
        let mut pricer_configurations = HashMap::new();
        if let Some(configuration_requests) = request.pricer_configuration_request() {
            for instrument_type in configuration_requests {
                let configuration = self
                    .pricer_configurations
                    .iter()
                    .find(|configuration| configuration.instrument_type() == *instrument_type)
                    .ok_or_else(|| {
                        QSError::NotFoundErr(format!(
                            "Pricer configuration not found for instrument type {instrument_type:?}"
                        ))
                    })?;
                pricer_configurations.insert(*instrument_type, configuration.clone());
            }
        }

        let mut calibration_quotes = QuoteStore::new(self.evaluation_date());
        for basket in request.calibration_requests() {
            for identifier in basket.resolve_instrument_ids(&constructed_elements)? {
                let quote = selector.select(&identifier).ok_or_else(|| {
                    QSError::NotFoundErr(format!("Calibration quote not found: {identifier}"))
                })?;
                calibration_quotes.add_quote(quote);
            }
        }
        let mut md = MarketData::new(fixings, constructed_elements)
            .with_base_currency(self.base_currency)
            .with_base_index(self.base_index.clone())
            .with_anchor_fixings(self.anchor_fixings)
            .with_quote_level(self.quote_level)
            .with_fx_store(fx_store)
            .with_pricer_configurations(pricer_configurations);
        if request.fixing_history_requested() {
            md = md.with_fixing_history(self.fixing_store.clone());
        }
        if !request.calibration_requests().is_empty() {
            md = md.with_calibration_quotes(calibration_quotes);
        }

        Ok(md)
    }
}

impl MarketDataProvider for PricingContext {
    fn anchor_fixings(&self) -> bool {
        self.anchor_fixings
    }
    fn evaluation_date(&self) -> Date {
        self.evaluation_date()
    }

    fn handle_request(&self, request: &MarketDataRequest) -> Result<MarketData> {
        MarketView::base(self).handle_request(request)
    }
}

#[cfg(test)]
mod tests {
    use crate::prelude::*;
    use serde_json::json;

    type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

    const DEPOSIT: &str = "FixedRateDeposit_USD_SOFR_1D";
    const SWAP: &str = "OIS_USD_SOFR_5Y";
    const CDS: &str = "Cds_TEST_USD_5Y";
    const CAPLET: &str = "CapletFloorlet_USD_SOFR_3M_1Y_Absolute_0.04_Straddle_Black";
    const SWAPTION: &str = "Swaption_USD_SOFR_1Y_5Y_Absolute_0.04_Black";

    /// Builds the multi-asset market fixture with the requested quote level and available quote sides.
    fn context(level: Level, only_selected_level: bool) -> TestResult<PricingContext> {
        let mut quotes = QuoteStore::new(Date::new(2026, 2, 24));
        let surface_quotes: Vec<_> = ["1Y", "2Y"]
            .into_iter()
            .flat_map(|expiry| {
                ["0.02", "0.04", "0.06"].into_iter().map(move |strike| {
                    format!("CapletFloorlet_USD_SOFR_3M_{expiry}_Absolute_{strike}_Straddle_Black")
                })
            })
            .collect();
        for (identifier, mid, bid, ask) in [
            (DEPOSIT, 0.04, 0.03, 0.05),
            (SWAP, 0.04, 0.03, 0.05),
            (CDS, 0.01, 0.005, 0.02),
            (SWAPTION, 0.25, 0.20, 0.35),
        ]
        .into_iter()
        .chain(
            surface_quotes
                .iter()
                .map(|id| (id.as_str(), 0.20, 0.15, 0.30)),
        ) {
            quotes.add_quote(Quote::new(
                identifier.parse()?,
                QuoteLevels::new(
                    (!only_selected_level || level == Level::Mid).then_some(mid),
                    (!only_selected_level || level == Level::Bid).then_some(bid),
                    (!only_selected_level || level == Level::Ask).then_some(ask),
                ),
            ));
        }
        Ok(PricingContext::new()
            .with_quote_level(level)
            .with_quote_store(quotes)
            .with_curve_configurations(vec![serde_json::from_value(json!({
                "market_index": "SOFR", "quotes": [DEPOSIT, SWAP]
            }))?])
            .with_credit_curve_configurations(vec![CreditCurveConfiguration::new(
                MarketIndex::Credit("TEST".into()),
                Currency::USD,
                MarketIndex::SOFR,
                0.4,
                vec![CDS.into()],
            )])
            .with_volatility_surface_configurations(vec![VolatilitySurfaceConfiguration::new(
                MarketIndex::SOFR,
                VolatilityType::Black,
                SmileType::Strike,
                surface_quotes,
            )])
            .with_volatility_cube_configurations(vec![VolatilityCubeConfiguration::new(
                MarketIndex::SOFR,
                VolatilityType::Black,
                SmileType::Strike,
                vec![SWAPTION.into()],
            )])
            .with_simulation_configurations(vec![serde_json::from_value(json!({
                "market_index": "SOFR",
                "model": {"HullWhite": {"alpha": 0.05, "parameter_source": {
                    "Calibrated": {"source": {"Surface": {"market_index": "SOFR"}},
                        "calibration_basket": {"strike": "Atm"}}
                }}},
                "n_paths": 4, "seed": 42, "horizon": "1Y", "frequency": "Quarterly"
            }))?]))
    }

    #[test]
    fn selected_level_reaches_all_builders_and_xva_calibration() -> TestResult {
        for level in [Level::Mid, Level::Bid, Level::Ask] {
            // With no other levels present, any hard-coded mid in a downstream
            // calibrator fails, even if its constructed surface uses the right side.
            let mut ctx = context(level, true)?;
            ctx.initialize()?;
            let elements = ctx.constructed_elements();
            assert!(elements
                .credit_curve(&MarketIndex::Credit("TEST".into()))
                .is_some());
            let simulation = elements
                .simulations()
                .get(&MarketIndex::SOFR)
                .ok_or("simulation")?;
            assert_eq!(simulation.simulation().borrow().n_paths(), 4);
            let surface = elements
                .volatility_surface(&MarketIndex::SOFR)
                .ok_or("surface")?
                .surface();
            let expected = ctx
                .quote_store()
                .quote(CAPLET)
                .ok_or("caplet")?
                .levels()
                .value(level)?;
            assert!((surface.pillars().ok_or("pillars")?[0].1.value() - expected).abs() < 1e-12);
            let cube = elements
                .volatility_cube(&MarketIndex::SOFR)
                .ok_or("cube")?
                .cube();
            let expected = ctx
                .quote_store()
                .quote(SWAPTION)
                .ok_or("swaption")?
                .levels()
                .value(level)?;
            assert!((cube.pillars().ok_or("pillars")?[0].1.value() - expected).abs() < 1e-12);

            let market = ctx.handle_request(
                &MarketDataRequest::default()
                    .with_calibration_request(ModelCalibrationConfiguration::new(
                        CalibrationSource::Surface {
                            market_index: MarketIndex::SOFR,
                        },
                    ))
                    .with_constructed_elements_request(vec![
                        ConstructedElementRequest::VolatilitySurface {
                            market_index: MarketIndex::SOFR,
                        },
                    ]),
            )?;
            assert_eq!(market.quote_level(), level);
            assert!(market.calibration_quotes().is_some());

            let config = serde_json::from_value(json!({
                "model_configs": [{"market_index": "SOFR", "lambda": 0.05,
                    "parameter_source": {"Calibrated": {
                        "source": {"Surface": {"market_index": "SOFR"}},
                        "calibration_basket": {"strike": "Atm"}
                    }}
                }],
                "n_paths": 4, "seed": 42, "frequency": "Quarterly"
            }))?;
            XvaEngine::new(&ctx, config)?;
        }
        Ok(())
    }

    #[test]
    fn selecting_and_changing_levels_rebuilds_the_market() -> TestResult {
        assert_eq!(PricingContext::new().quote_level(), Level::Mid);
        assert_eq!(PricingContext::default().quote_level(), Level::Mid);
        assert_eq!(MarketData::default().quote_level(), Level::Mid);
        let mut ctx = context(Level::Bid, false)?;
        let mut discount_factors = Vec::new();
        let mut survivals = Vec::new();
        for level in [Level::Bid, Level::Mid, Level::Ask] {
            ctx = ctx.with_quote_level(level);
            ctx.initialize()?;
            let elements = ctx.constructed_elements();
            discount_factors.push(
                elements
                    .discount_curve(&MarketIndex::SOFR)
                    .ok_or("curve")?
                    .curve()
                    .discount_factor(Date::new(2030, 2, 24))?
                    .value(),
            );
            survivals.push(
                elements
                    .credit_curve(&MarketIndex::Credit("TEST".into()))
                    .ok_or("credit")?
                    .curve()
                    .discount_factor(Date::new(2030, 2, 24))?
                    .value(),
            );
        }
        assert!(discount_factors.windows(2).all(|pair| pair[0] > pair[1]));
        assert!(survivals.windows(2).all(|pair| pair[0] > pair[1]));
        Ok(())
    }

    #[test]
    fn missing_selected_level_is_an_error() -> TestResult {
        for level in [Level::Bid, Level::Ask] {
            let mut ctx = context(Level::Mid, true)?.with_quote_level(level);
            let error = ctx
                .initialize()
                .err()
                .ok_or("expected missing level error")?;
            assert!(error.to_string().contains(&format!(
                "No {} quote available",
                format!("{level:?}").to_lowercase()
            )));
            assert!(matches!(error.root_cause(), QSError::NotFoundErr(_)));
            assert!(error.to_string().contains("bootstrapping discount curves"));
            assert!(error.to_string().contains("reading"));
            assert!(error.to_string().contains("SOFR"));
        }
        Ok(())
    }

    #[test]
    fn scenarios_preserve_the_selected_level_and_base_quotes() -> TestResult {
        let ctx = context(Level::Ask, true)?;
        let scenario = Scenario::new(vec![Shock::new(CAPLET, 0.01, ScenarioType::Absolute)]);
        let market = scenario.apply(&ctx)?;
        for _ in 0..2 {
            let response = market.handle_request(
                &MarketDataRequest::default().with_constructed_elements_request(vec![
                    ConstructedElementRequest::VolatilitySurface {
                        market_index: MarketIndex::SOFR,
                    },
                ]),
            )?;
            let surface = response
                .constructed_elements()
                .volatility_surface(&MarketIndex::SOFR)
                .ok_or("surface")?
                .surface();
            let pillars = surface.pillars().ok_or("pillars")?;
            let (_, value) = pillars
                .iter()
                .find(|(label, _)| label == CAPLET)
                .ok_or("caplet pillar")?;
            assert!((value.value() - 0.31).abs() < 1e-12);
            assert_eq!(
                ctx.quote_store()
                    .quote(CAPLET)
                    .ok_or("caplet")?
                    .levels()
                    .ask(),
                Some(0.30)
            );
        }
        Ok(())
    }

    #[test]
    fn explicit_spread_scenarios_compose_without_changing_base_inputs() -> TestResult {
        let reference = Date::new(2026, 2, 24);
        let date = Date::new(2028, 2, 24);
        let funding = MarketIndex::Other("FUNDING".into());
        let mut quotes = QuoteStore::new(reference);
        let mut curves = Vec::new();
        for (index, rates) in [
            ("BENCHMARK", [0.04, 0.04, 0.04]),
            ("SPREAD", [0.005, 0.01, 0.015]),
        ] {
            let mut identifiers = Vec::new();
            for (date, rate) in [reference, Date::new(2027, 2, 24), Date::new(2028, 2, 24)]
                .iter()
                .zip(rates)
            {
                let identifier = format!("ZeroRate_USD_OTHER:{index}_{date}");
                quotes.add_quote(Quote::new(identifier.parse()?, QuoteLevels::with_mid(rate)));
                identifiers.push(identifier);
            }
            curves.push(CurveConfiguration::new(
                MarketIndex::Other(index.into()),
                DayCounter::Actual360,
                Interpolator::Linear,
                true,
                identifiers,
            ));
        }
        curves.push(CurveConfiguration::composite(
            funding.clone(),
            MarketIndex::Other("BENCHMARK".into()),
            MarketIndex::Other("SPREAD".into()),
        ));
        let mut context = PricingContext::new()
            .with_quote_store(quotes)
            .with_curve_configurations(curves);
        let base_inputs = serde_json::to_value(context.curve_configurations())?;
        context.initialize()?;
        let factor = |context: &dyn MarketDataProvider| -> TestResult<f64> {
            let response = context.handle_request(
                &MarketDataRequest::default().with_constructed_elements_request(vec![
                    ConstructedElementRequest::DiscountCurve {
                        market_index: funding.clone(),
                    },
                ]),
            )?;
            let value = response
                .constructed_elements()
                .discount_curve(&funding)
                .ok_or("funding")?
                .curve()
                .discount_factor(date)?
                .value();
            Ok(value)
        };
        let base = factor(&context)?;
        let scenario = Scenario::new(vec![
            Shock::new("OTHER:SPREAD_2028-02-24", 0.01, ScenarioType::Absolute),
            Shock::new("OTHER:SPREAD", 0.10, ScenarioType::Relative),
        ]);
        let market = scenario.apply(&context)?;
        let tau = DayCounter::Actual360.year_fraction(reference, date);
        let expected = base * (-((0.015 + 0.01) * 1.10 - 0.015) * tau).exp();
        for _ in 0..2 {
            assert!((factor(&market)? - expected).abs() < 1e-12);
            assert_eq!(
                serde_json::to_value(context.curve_configurations())?,
                base_inputs
            );
        }
        assert!((factor(&context)? - base).abs() < 1e-12);
        Ok(())
    }

    /// Zero-basis setup: the EUR OIS curve discounts itself under a USD CSA.
    #[test]
    fn collateral_curve_lets_foreign_ois_curve_discount_itself() -> TestResult {
        let mut quotes = QuoteStore::new(Date::new(2026, 2, 24));
        let mut usd = Vec::new();
        let mut eur = Vec::new();
        for (tenor, rate) in [("1Y", 0.036), ("2Y", 0.035), ("5Y", 0.034)] {
            for (identifier, value, list) in [
                (format!("OIS_USD_SOFR_{tenor}"), rate, &mut usd),
                (format!("OIS_EUR_ESTR_{tenor}"), rate - 0.015, &mut eur),
            ] {
                quotes.add_quote(Quote::new(
                    identifier.parse()?,
                    QuoteLevels::with_mid(value),
                ));
                list.push(identifier);
            }
        }
        let curve = |index, identifiers: &Vec<String>| {
            CurveConfiguration::new(
                index,
                DayCounter::Actual360,
                Interpolator::LogLinear,
                true,
                identifiers.clone(),
            )
        };
        let configurations = vec![
            curve(MarketIndex::SOFR, &usd),
            curve(MarketIndex::ESTR, &eur),
        ];
        let base = SingleCurveCSADiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        let mut missing = PricingContext::new()
            .with_quote_store(quotes.clone())
            .with_curve_configurations(configurations.clone())
            .with_csa_policy(&base);
        assert!(missing.initialize().is_err());

        let policy = base.with_collateral_curve(Currency::EUR, MarketIndex::ESTR);
        let mut context = PricingContext::new()
            .with_quote_store(quotes)
            .with_curve_configurations(configurations)
            .with_csa_policy(&policy);
        context.initialize()?;
        assert_eq!(
            context
                .csa_policy()
                .discount_index_for_currency(Currency::EUR),
            MarketIndex::ESTR
        );
        assert!(context
            .constructed_elements()
            .discount_curve(&MarketIndex::ESTR)
            .is_some());
        let snapshot =
            MarketSnapshot::from_context(DateTime::new(2026, 2, 24, 18, 0, 0)?, &context)?;
        let restored: MarketSnapshot = serde_json::from_value(serde_json::to_value(&snapshot)?)?;
        assert_eq!(
            restored
                .csa_policy()
                .discount_index_for_currency(Currency::EUR),
            MarketIndex::ESTR
        );
        Ok(())
    }
}
