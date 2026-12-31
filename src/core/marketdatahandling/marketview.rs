//! Revaluation under market shocks using the base market's quotes and fixings.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use crate::{
    core::{
        elements::{
            curveelement::{CreditCurveElement, DiscountCurveElement, DividendCurveElement},
            volatilitycubelement::VolatilityCubeElement,
            volatilitysurfaceelement::VolatilitySurfaceElement,
        },
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            constructedelementstore::ConstructedElementStore,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        },
        pricingcontext::PricingContext,
    },
    indices::marketindex::MarketIndex,
    models::modelconfiguration::{ModelConfiguration, ParameterSource},
    quotes::{quote::Quote, quoteselector::QuoteSelector, scenario::Scenario},
    rates::bootstrapping::{
        bootstrapdiscountpolicy::BootstrapDiscountPolicy, bootstrappedcurve::BootstrappedCurve,
        creditcurvebootstrapper::CreditCurveBootstrapper,
        multicurvebootstrapper::MultiCurveBootstrapper,
    },
    simulations::simulationbuilder::SimulationBuilder,
    time::date::Date,
    utils::errors::{QSError, Result},
    volatility::{
        calibration::modelcalibration::{CalibrationSource, ModelCalibrationConfiguration},
        cubes::volatilitycubebuilder::VolatilityCubeBuilder,
        surfaces::volatilitysurfacebuilder::VolatilitySurfaceBuilder,
    },
};

/// Identifies the base market and sequence of shocks used to calibrate a scenario.
/// A change to the base quotes or a fresh calibration invalidates the previous
/// scenario curves, even when the shocks themselves stay the same.
#[derive(Default)]
enum CacheOwner {
    #[default]
    Unbound,
    Base(Rc<()>),
    Scenario {
        inputs: Rc<()>,
        shocks: Scenario,
    },
}

/// Curves, volatility markets and simulations available for a valuation.
/// The dependency maps identify which markets need recalibration after a shock.
#[derive(Default)]
struct CachedMarket {
    owner: CacheOwner,
    elements: ConstructedElementStore,
    snapshots: HashMap<MarketIndex, Rc<BootstrappedCurve>>,
    affected_curves: HashMap<MarketIndex, bool>,
    affected_surfaces: HashMap<MarketIndex, bool>,
    affected_cubes: HashMap<MarketIndex, bool>,
}

/// Stores calibrated curves, volatility markets and simulations for reuse
/// across valuations with the same market inputs.
///
/// Clones share the stored markets. Before reusing a scenario calibration,
/// the cache checks that both the base market and the order of the shocks match.
#[derive(Clone, Default)]
pub struct MarketCache(Rc<RefCell<CachedMarket>>);

impl MarketCache {
    /// Creates an empty cache reserved for the unshocked market of a pricing context.
    /// Use [`Self::default`] for a cache shared by scenario views.
    #[must_use]
    pub fn for_context() -> Self {
        Self(Rc::new(RefCell::new(CachedMarket {
            owner: CacheOwner::Base(Rc::new(())),
            ..CachedMarket::default()
        })))
    }

    fn replacement_owner(&self) -> CacheOwner {
        if matches!(self.0.borrow().owner, CacheOwner::Base(_)) {
            CacheOwner::Base(Rc::new(()))
        } else {
            CacheOwner::Unbound
        }
    }

    fn bind(&self, base: &Self, scenario: &Scenario) {
        if Rc::ptr_eq(&self.0, &base.0) {
            return;
        }
        let base = base.0.borrow();
        let CacheOwner::Base(inputs) = &base.owner else {
            unreachable!("PricingContext owns a base cache")
        };
        let mut cached = self.0.borrow_mut();
        if let CacheOwner::Scenario {
            inputs: previous,
            shocks,
        } = &cached.owner
        {
            if Rc::ptr_eq(previous, inputs) && shocks == scenario {
                return;
            }
            *cached = CachedMarket::default();
        }
        cached.owner = CacheOwner::Scenario {
            inputs: Rc::clone(inputs),
            shocks: scenario.clone(),
        };
    }

    /// Counts the discount curves available for pricing without further calibration.
    #[must_use]
    pub fn discount_curve_count(&self) -> usize {
        self.0.borrow().elements.discount_curves().len()
    }

    /// Discards calibrated curves, volatility surfaces and simulated paths before the next valuation.
    pub fn clear(&self) {
        let owner = self.replacement_owner();
        *self.0.borrow_mut() = CachedMarket {
            owner,
            ..CachedMarket::default()
        };
    }

    /// Stores the market and its curve calibrations for valuations on the same inputs.
    ///
    /// Supplied curves and volatility markets are marked as unaffected by shocks.
    /// The caller must ensure they match the view's base inputs and scenario.
    pub fn seed(
        &self,
        elements: ConstructedElementStore,
        snapshots: HashMap<MarketIndex, BootstrappedCurve>,
    ) {
        let affected_curves = elements
            .discount_curves()
            .keys()
            .map(|index| (index.clone(), false))
            .collect();
        let affected_surfaces = elements
            .volatility_surfaces()
            .keys()
            .map(|index| (index.clone(), false))
            .collect();
        let affected_cubes = elements
            .volatility_cubes()
            .keys()
            .map(|index| (index.clone(), false))
            .collect();
        let owner = self.replacement_owner();
        *self.0.borrow_mut() = CachedMarket {
            owner,
            elements,
            snapshots: snapshots
                .into_iter()
                .map(|(index, snapshot)| (index, Rc::new(snapshot)))
                .collect(),
            affected_curves,
            affected_surfaces,
            affected_cubes,
        };
    }
}

/// Supplies the market data needed to reprice trades under a specified scenario.
///
/// For example, a swap rate shock can require recalibrating the projection
/// curve while leaving the discount curve unchanged. The view reuses unaffected
/// calibrations and keeps scenario sensitivities separate from base-market risk.
pub struct MarketView<'a> {
    base: &'a PricingContext,
    scenario: Scenario,
    cache: MarketCache,
}

impl<'a> MarketView<'a> {
    /// Returns the scenario applied to this market view.
    #[must_use]
    pub const fn applied_scenario(&self) -> &Scenario {
        &self.scenario
    }

    /// Returns the base context from which this view is derived.
    #[must_use]
    pub const fn source_context(&self) -> &'a PricingContext {
        self.base
    }

    /// Selects a market scenario and calibrates the required curves on the first pricing request.
    ///
    /// This constructor does not validate the scenario. Prefer
    /// [`Scenario::apply`] when shocks must be checked against the base inputs.
    #[must_use]
    pub fn new(base: &'a PricingContext, scenario: Scenario) -> Self {
        Self {
            base,
            scenario,
            cache: MarketCache::default(),
        }
    }

    /// Reuses the calibrated curves and volatility surfaces for the same base market and ordered shocks.
    ///
    /// Switching inputs or shocks rebuilds on the next request. A context-owned
    /// cache is only used for its own unshocked market. Other views stay independent.
    #[must_use]
    pub fn with_cache(mut self, cache: MarketCache) -> Self {
        let context_owned = matches!(cache.0.borrow().owner, CacheOwner::Base(_));
        if !context_owned
            || (self.scenario.shocks().is_empty()
                && Rc::ptr_eq(&cache.0, &self.base.request_cache().0))
        {
            self.cache = cache;
        }
        self
    }

    /// Prices on the unshocked market, reusing curves calibrated by the context.
    #[must_use]
    pub fn base(context: &'a PricingContext) -> Self {
        Self {
            base: context,
            scenario: Scenario::default(),
            cache: context.request_cache().clone(),
        }
    }

    /// Checks whether the active scenario affects any of the supplied quote identifiers.
    fn quote_changed(&self, identifiers: &[String]) -> bool {
        identifiers
            .iter()
            .any(|identifier| self.scenario.matches(identifier))
    }

    /// Resolves curve dependencies and rebuilds curves affected by the active scenario.
    fn ensure_curve(
        &self,
        index: &MarketIndex,
        visiting: &mut HashSet<MarketIndex>,
    ) -> Result<bool> {
        if let Some(affected) = self.cache.0.borrow().affected_curves.get(index) {
            return Ok(*affected);
        }
        if !visiting.insert(index.clone()) {
            return Err(QSError::InvalidValueErr(format!(
                "Circular curve dependency at {index}"
            )));
        }
        let mut configuration = self
            .base
            .curve_configurations()
            .iter()
            .find(|configuration| configuration.market_index() == index)
            .cloned();
        let mut affected = false;
        let mut dependencies = HashSet::new();
        let policy =
            BootstrapDiscountPolicy::new(self.base.base_index().clone(), self.base.base_currency());
        if let Some(configuration) = &mut configuration {
            affected = self.quote_changed(configuration.quotes());
            let fx = if let MarketIndex::Collateral(currency, collateral) = index {
                self.base
                    .fx_store()
                    .get_fx_rate(*collateral, *currency)
                    .ok()
                    .map(|value| value.value())
            } else {
                None
            };
            configuration.resolve(self, self.base.quote_level(), fx)?;
            dependencies = configuration.dependencies(&policy)?;
            dependencies.remove(index);
            for dependency in &dependencies {
                affected |= self.ensure_curve(dependency, visiting)?;
            }
        }
        visiting.remove(index);

        if !affected && self.copy_base_curve(index)? {
            return Ok(false);
        }
        let configuration = configuration.ok_or_else(|| {
            QSError::NotFoundErr(format!(
                "No discount curve or construction configuration for {index}"
            ))
        })?;
        let (curves, snapshots) = {
            let cache = self.cache.0.borrow();
            let curves = dependencies
                .iter()
                .filter_map(|dependency| {
                    cache
                        .elements
                        .discount_curve(dependency)
                        .map(|element| (dependency.clone(), element.clone()))
                })
                .collect();
            let snapshots = dependencies
                .iter()
                .filter_map(|dependency| {
                    cache
                        .snapshots
                        .get(dependency)
                        .map(|snapshot| (dependency.clone(), (**snapshot).clone()))
                })
                .collect();
            (curves, snapshots)
        };
        let (element, snapshot) = MultiCurveBootstrapper::new(Vec::new(), policy)
            .with_market_stores(self.base.fx_store(), self.base.fixing_store())
            .construct_curve(&configuration, &curves, &snapshots)?;
        let mut cache = self.cache.0.borrow_mut();
        cache
            .elements
            .discount_curves_mut()
            .insert(index.clone(), element);
        cache.snapshots.insert(index.clone(), Rc::new(snapshot));
        cache.affected_curves.insert(index.clone(), affected);
        Ok(affected)
    }

    /// Copies an available cached or supplied base curve into the scenario cache.
    fn copy_base_curve(&self, index: &MarketIndex) -> Result<bool> {
        let cached = self.base.request_cache().0.borrow();
        if let Some(element) = cached
            .elements
            .discount_curve(index)
            .or_else(|| self.base.constructed_elements().discount_curve(index))
        {
            let curve = element.curve().clone_curve()?;
            let element = DiscountCurveElement::new(index.clone(), Rc::new(RefCell::new(curve)));
            let snapshot = cached.snapshots.get(index).cloned();
            drop(cached);
            let mut cache = self.cache.0.borrow_mut();
            cache
                .elements
                .discount_curves_mut()
                .insert(index.clone(), element);
            if let Some(snapshot) = snapshot {
                cache.snapshots.insert(index.clone(), snapshot);
            }
            cache.affected_curves.insert(index.clone(), false);
            return Ok(true);
        }
        Ok(false)
    }

    /// Loads or constructs the requested credit curve in the scenario cache.
    fn ensure_credit(&self, index: &MarketIndex) -> Result<()> {
        if self.cache.0.borrow().elements.credit_curve(index).is_some() {
            return Ok(());
        }
        let configuration = self
            .base
            .credit_curve_configurations()
            .iter()
            .find(|configuration| configuration.market_index() == index);
        let affected = if let Some(configuration) = configuration {
            self.ensure_curve(configuration.discount_index(), &mut HashSet::new())?
                || self.quote_changed(configuration.quotes())
        } else {
            false
        };
        if !affected {
            let cached = self.base.request_cache().0.borrow();
            if let Some(element) = cached
                .elements
                .credit_curve(index)
                .or_else(|| self.base.constructed_elements().credit_curve(index))
            {
                let curve = element.curve().clone_curve()?;
                let element = CreditCurveElement::new(
                    index.clone(),
                    element.recovery(),
                    Rc::new(RefCell::new(curve)),
                );
                drop(cached);
                self.cache
                    .0
                    .borrow_mut()
                    .elements
                    .credit_curves_mut()
                    .insert(index.clone(), element);
                return Ok(());
            }
        }
        let configuration = configuration.ok_or_else(|| {
            QSError::NotFoundErr(format!("No credit curve configuration for {index}"))
        })?;
        let curves = CreditCurveBootstrapper::new(vec![configuration.clone()]).bootstrap(
            self,
            self.base.quote_level(),
            self.cache.0.borrow().elements.discount_curves(),
        )?;
        self.cache
            .0
            .borrow_mut()
            .elements
            .credit_curves_mut()
            .extend(curves);
        Ok(())
    }

    /// Ensures a volatility surface is available and reports whether the scenario affects it.
    fn ensure_surface(&self, index: &MarketIndex) -> Result<bool> {
        if let Some(affected) = self.cache.0.borrow().affected_surfaces.get(index) {
            return Ok(*affected);
        }
        let configuration = self
            .base
            .volatility_surface_configurations()
            .iter()
            .find(|configuration| configuration.market_index() == index);
        let affected =
            configuration.is_some_and(|configuration| self.quote_changed(configuration.quotes()));
        if !affected {
            let cached = self.base.request_cache().0.borrow();
            if let Some(element) = cached
                .elements
                .volatility_surface(index)
                .or_else(|| self.base.constructed_elements().volatility_surface(index))
            {
                let surface = element.surface().clone_surface()?;
                let element = VolatilitySurfaceElement::new(index.clone(), surface);
                drop(cached);
                let mut cache = self.cache.0.borrow_mut();
                cache
                    .elements
                    .volatility_surfaces_mut()
                    .insert(index.clone(), element);
                cache.affected_surfaces.insert(index.clone(), false);
                return Ok(false);
            }
        }
        let configuration = configuration.ok_or_else(|| {
            QSError::NotFoundErr(format!("No volatility surface configuration for {index}"))
        })?;
        let surfaces = VolatilitySurfaceBuilder::new(vec![configuration.clone()])
            .build(self, self.base.quote_level())?;
        let mut cache = self.cache.0.borrow_mut();
        cache.elements.volatility_surfaces_mut().extend(surfaces);
        cache.affected_surfaces.insert(index.clone(), affected);
        Ok(affected)
    }

    /// Ensures a volatility cube is available and reports whether the scenario affects it.
    fn ensure_cube(&self, index: &MarketIndex) -> Result<bool> {
        if let Some(affected) = self.cache.0.borrow().affected_cubes.get(index) {
            return Ok(*affected);
        }
        let configuration = self
            .base
            .volatility_cube_configurations()
            .iter()
            .find(|configuration| configuration.market_index() == index);
        let affected =
            configuration.is_some_and(|configuration| self.quote_changed(configuration.quotes()));
        if !affected {
            let cached = self.base.request_cache().0.borrow();
            if let Some(element) = cached
                .elements
                .volatility_cube(index)
                .or_else(|| self.base.constructed_elements().volatility_cube(index))
            {
                let cube = element.cube().clone_cube()?;
                let element = VolatilityCubeElement::new(index.clone(), cube);
                drop(cached);
                let mut cache = self.cache.0.borrow_mut();
                cache
                    .elements
                    .volatility_cubes_mut()
                    .insert(index.clone(), element);
                cache.affected_cubes.insert(index.clone(), false);
                return Ok(false);
            }
        }
        let configuration = configuration.ok_or_else(|| {
            QSError::NotFoundErr(format!("No volatility cube configuration for {index}"))
        })?;
        let cubes = VolatilityCubeBuilder::new(vec![configuration.clone()])
            .build(self, self.base.quote_level())?;
        let mut cache = self.cache.0.borrow_mut();
        cache.elements.volatility_cubes_mut().extend(cubes);
        cache.affected_cubes.insert(index.clone(), affected);
        Ok(affected)
    }

    /// Resolves the surface or cube required by a model calibration configuration.
    fn ensure_calibration(&self, configuration: &ModelCalibrationConfiguration) -> Result<bool> {
        match configuration.source() {
            CalibrationSource::Surface { market_index } => self.ensure_surface(market_index),
            CalibrationSource::Cube { market_index } => self.ensure_cube(market_index),
        }
    }

    /// Reuses or rebuilds a simulation according to its scenario-affected market dependencies.
    fn ensure_simulation(&self, index: &MarketIndex) -> Result<()> {
        if self
            .cache
            .0
            .borrow()
            .elements
            .simulations()
            .contains_key(index)
        {
            return Ok(());
        }
        if self
            .base
            .simulation_configurations()
            .iter()
            .all(|configuration| configuration.market_index() != index)
        {
            if let Some(element) = self.base.constructed_elements().simulations().get(index) {
                self.cache
                    .0
                    .borrow_mut()
                    .elements
                    .simulations_mut()
                    .insert(index.clone(), element.clone());
                return Ok(());
            }
        }
        let configuration = self
            .base
            .simulation_configurations()
            .iter()
            .find(|configuration| configuration.market_index() == index)
            .ok_or_else(|| {
                QSError::NotFoundErr(format!("No simulation configuration for {index}"))
            })?;
        let mut affected = self.ensure_curve(index, &mut HashSet::new())?;
        let calibration = match configuration.model() {
            ModelConfiguration::HullWhite {
                parameter_source, ..
            }
            | ModelConfiguration::LGM {
                parameter_source, ..
            } => match parameter_source {
                ParameterSource::Calibrated(configuration) => Some(configuration),
                ParameterSource::Fixed(_) => None,
            },
            ModelConfiguration::BrownianMotion {
                parameter_source, ..
            } => match parameter_source {
                ParameterSource::Calibrated(configuration) => Some(configuration),
                ParameterSource::Fixed(_) => None,
            },
        };
        if let Some(calibration) = calibration {
            affected |= self.ensure_calibration(calibration)?;
        }
        if !affected {
            let cached = self.base.request_cache().0.borrow();
            if let Some(element) = cached
                .elements
                .simulations()
                .get(index)
                .or_else(|| self.base.constructed_elements().simulations().get(index))
            {
                let element = element.clone();
                drop(cached);
                self.cache
                    .0
                    .borrow_mut()
                    .elements
                    .simulations_mut()
                    .insert(index.clone(), element);
                return Ok(());
            }
        }
        let simulations = SimulationBuilder::new(vec![configuration.clone()]).build(
            &self.cache.0.borrow().elements,
            self,
            self.base.fixing_store(),
            self.base.quote_level(),
        )?;
        self.cache
            .0
            .borrow_mut()
            .elements
            .simulations_mut()
            .extend(simulations);
        Ok(())
    }

    /// Loads a supplied dividend curve, allowing its absence when the request is optional.
    fn ensure_dividend(&self, index: &MarketIndex, optional: bool) -> Result<()> {
        if self
            .base
            .dividend_curve_configurations()
            .iter()
            .any(|spec| spec.market_index() == index)
        {
            if !self
                .cache
                .0
                .borrow()
                .elements
                .dividend_curves()
                .contains_key(index)
            {
                let curves = self.base.build_dividend_curves(self)?;
                self.cache
                    .0
                    .borrow_mut()
                    .elements
                    .dividend_curves_mut()
                    .extend(curves);
            }
            return Ok(());
        }

        if self
            .cache
            .0
            .borrow()
            .elements
            .dividend_curve(index)
            .is_some()
        {
            return Ok(());
        }
        let element = self.base.constructed_elements().dividend_curve(index);
        if let Some(element) = element {
            let curve = element.curve().clone_curve()?;
            self.cache
                .0
                .borrow_mut()
                .elements
                .dividend_curves_mut()
                .insert(
                    index.clone(),
                    DividendCurveElement::new(index.clone(), Rc::new(RefCell::new(curve))),
                );
            Ok(())
        } else if optional {
            Ok(())
        } else {
            Err(QSError::NotFoundErr(format!(
                "No dividend curve for {index}"
            )))
        }
    }
}

impl QuoteSelector for MarketView<'_> {
    fn select(&self, identifier: &str) -> Option<Quote> {
        self.base
            .quote_store()
            .select(identifier)
            .map(|quote| self.scenario.shock_quote(&quote))
    }

    fn reference_date(&self) -> Date {
        self.base.evaluation_date()
    }
}

impl MarketDataProvider for MarketView<'_> {
    fn anchor_fixings(&self) -> bool {
        self.base.anchor_fixings()
    }
    fn evaluation_date(&self) -> Date {
        self.base.evaluation_date()
    }

    fn handle_request(&self, request: &MarketDataRequest) -> Result<MarketData> {
        // Two live views can take turns using clones of one cache.
        self.cache.bind(self.base.request_cache(), &self.scenario);
        if let Some(elements) = request.constructed_elements_request() {
            for element in elements {
                match element {
                    ConstructedElementRequest::DiscountCurve { market_index } => {
                        self.ensure_curve(market_index, &mut HashSet::new())?;
                    }
                    ConstructedElementRequest::CreditCurve { market_index } => {
                        self.ensure_credit(market_index)?;
                    }
                    ConstructedElementRequest::DividendCurve { market_index } => {
                        self.ensure_dividend(market_index, false)?;
                    }
                    ConstructedElementRequest::OptionalDividendCurve { market_index } => {
                        self.ensure_dividend(market_index, true)?;
                    }
                    ConstructedElementRequest::VolatilitySurface { market_index } => {
                        self.ensure_surface(market_index)?;
                    }
                    ConstructedElementRequest::VolatilityCube { market_index } => {
                        self.ensure_cube(market_index)?;
                    }
                    ConstructedElementRequest::Simulation { market_index } => {
                        self.ensure_simulation(market_index)?;
                    }
                }
            }
        }
        self.base
            .resolve_request(request, &self.cache.0.borrow().elements, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
        },
        currencies::currency::Currency,
        math::interpolation::interpolator::Interpolator,
        quotes::{
            quote::{Quote, QuoteLevels},
            quotestore::QuoteStore,
            scenario::{ScenarioType, Shock},
        },
        rates::bootstrapping::curveconfiguration::CurveConfiguration,
        time::daycounter::DayCounter,
    };

    fn context() -> Result<PricingContext> {
        let mut quotes = QuoteStore::new(Date::new(2026, 2, 24));
        let mut curves = Vec::new();
        for (index, rates) in [
            ("ESTR", [0.03, 0.035, 0.04]),
            ("OTHER:SPREAD", [0.005, 0.0075, 0.01]),
        ] {
            let mut identifiers = Vec::new();
            for (tenor, rate) in ["0D", "1Y", "5Y"].iter().zip(rates) {
                let identifier = format!("ZeroRate_EUR_{index}_{tenor}");
                quotes.add_quote(Quote::new(identifier.parse()?, QuoteLevels::with_mid(rate)));
                identifiers.push(identifier);
            }
            curves.push(CurveConfiguration::new(
                index.parse()?,
                DayCounter::Actual360,
                Interpolator::Linear,
                true,
                identifiers,
            ));
        }
        curves.push(CurveConfiguration::composite(
            MarketIndex::Other("FUNDING".into()),
            MarketIndex::ESTR,
            MarketIndex::Other("SPREAD".into()),
        ));
        Ok(PricingContext::new()
            .with_quote_store(quotes)
            .with_curve_configurations(curves))
    }

    fn request(index: MarketIndex) -> MarketDataRequest {
        MarketDataRequest::default().with_constructed_elements_request(vec![
            ConstructedElementRequest::DiscountCurve {
                market_index: index,
            },
        ])
    }

    fn one_year_discount(view: &MarketView<'_>) -> Result<f64> {
        let market = view.handle_request(&request(MarketIndex::ESTR))?;
        let curve = market
            .constructed_elements()
            .discount_curve(&MarketIndex::ESTR)
            .ok_or_else(|| QSError::NotFoundErr("ESTR".into()))?;
        let discount = curve.curve().discount_factor(Date::new(2027, 2, 24))?;
        Ok(discount.value())
    }

    #[test]
    fn interleaved_views_rebuild_only_for_changed_shocks() -> Result<()> {
        let context = context()?;
        let shared = MarketCache::default();
        let absolute = Shock::exact("ZeroRate_EUR_ESTR_1Y", 0.0001, ScenarioType::Absolute);
        let relative = Shock::new("ESTR", 0.10, ScenarioType::Relative);
        let scenarios = [
            Scenario::new(vec![absolute.clone()]),
            Scenario::new(vec![Shock::exact(
                "ZeroRate_EUR_ESTR_1Y",
                -0.0001,
                ScenarioType::Absolute,
            )]),
            Scenario::new(vec![absolute.clone(), relative.clone()]),
            Scenario::new(vec![relative, absolute]),
        ];
        let views = scenarios
            .iter()
            .map(|scenario| Ok(scenario.apply(&context)?.with_cache(shared.clone())))
            .collect::<Result<Vec<_>>>()?;
        let values = scenarios
            .iter()
            .map(|scenario| one_year_discount(&scenario.apply(&context)?))
            .collect::<Result<Vec<_>>>()?;
        assert!((values[0] - values[1]).abs() > 1e-5);
        assert!((values[2] - values[3]).abs() > 1e-6);
        for index in [0, 1, 0, 2, 3, 0] {
            assert!((one_year_discount(&views[index])? - values[index]).abs() < 1e-12);
        }
        let first = shared.0.borrow().snapshots[&MarketIndex::ESTR].clone();
        let same = scenarios[0].apply(&context)?.with_cache(shared.clone());
        assert!((one_year_discount(&same)? - values[0]).abs() < 1e-12);
        assert!(Rc::ptr_eq(
            &first,
            &shared.0.borrow().snapshots[&MarketIndex::ESTR]
        ));
        Ok(())
    }

    #[test]
    fn shared_cache_tracks_input_replacement_and_protects_base_objects() -> Result<()> {
        let base = context()?;
        let scenario = Scenario::new(vec![Shock::new("ESTR", 0.0001, ScenarioType::Absolute)]);
        let shared = MarketCache::default();
        let original = one_year_discount(&scenario.apply(&base)?.with_cache(shared.clone()))?;
        let mut quotes = base.quote_store().clone();
        quotes.add_quote(Quote::new(
            "ZeroRate_EUR_ESTR_1Y".parse()?,
            QuoteLevels::with_mid(0.06),
        ));
        let changed = base.clone().with_quote_store(quotes);
        let expected = one_year_discount(&scenario.apply(&changed)?)?;
        assert!((original - expected).abs() > 0.01);
        let replacement = scenario.apply(&changed)?.with_cache(shared);
        assert!((one_year_discount(&replacement)? - expected).abs() < 1e-12);

        let base_value = one_year_discount(&MarketView::base(&base))?;
        for cache in [base.request_cache(), changed.request_cache()] {
            let shocked = scenario.apply(&base)?.with_cache(cache.clone());
            assert!((one_year_discount(&shocked)? - original).abs() < 1e-12);
            assert!((one_year_discount(&MarketView::base(&base))? - base_value).abs() < 1e-12);
        }
        assert_eq!(changed.request_cache().discount_curve_count(), 0);
        Ok(())
    }

    #[test]
    fn requested_dependencies_are_cached_without_constructing_unrelated_markets() -> Result<()> {
        let mut context = context()?;
        let mut configurations = context.curve_configurations().clone();
        for number in 0..200 {
            let configuration = serde_json::from_value(serde_json::json!({
                "market_index": {"Other": format!("UNRELATED{number}")},
                "quotes": ["MISSING_QUOTE"]
            }))
            .map_err(|error| QSError::InvalidValueErr(error.to_string()))?;
            configurations.push(configuration);
        }
        let simulations = serde_json::from_value(serde_json::json!([{
            "market_index": {"Other": "MISSING_SIMULATION_CURVE"},
            "model": {"HullWhite": {"alpha": 0.1, "parameter_source": {"Fixed": {"sigma": 0.01}}}},
            "n_paths": 1000000, "horizon": "30Y"
        }]))
        .map_err(|error| QSError::InvalidValueErr(error.to_string()))?;
        context = context
            .with_curve_configurations(configurations)
            .with_simulation_configurations(simulations);
        let scenario = Scenario::new(vec![Shock::new(
            "OTHER:SPREAD",
            0.005,
            ScenarioType::Absolute,
        )]);
        let view = scenario.apply(&context)?;
        assert!(view.cache.0.borrow().elements.discount_curves().is_empty());
        let index = MarketIndex::Other("FUNDING".into());
        let first = view.handle_request(&request(index.clone()))?;
        let second = view.handle_request(&request(index.clone()))?;
        assert!(std::ptr::eq(
            &raw const *first
                .constructed_elements()
                .discount_curve(&index)
                .ok_or_else(|| QSError::NotFoundErr("funding".into()))?
                .curve(),
            &*second
                .constructed_elements()
                .discount_curve(&index)
                .ok_or_else(|| QSError::NotFoundErr("funding".into()))?
                .curve(),
        ));
        assert_eq!(view.cache.0.borrow().elements.discount_curves().len(), 3);
        assert!(view.cache.0.borrow().elements.simulations().is_empty());
        assert!(context
            .request_cache()
            .0
            .borrow()
            .elements
            .discount_curves()
            .is_empty());
        assert!(context.constructed_elements().discount_curves().is_empty());
        Ok(())
    }

    /// Both copies must retain all zero-rate pillars, even when detached.
    fn estr_pillars(element: &DiscountCurveElement) -> Result<Vec<Recorded>> {
        let curve = element.curve();
        let pillars = curve
            .pillars()
            .ok_or_else(|| QSError::NotFoundErr("ESTR zero-rate pillars".into()))?;
        assert_eq!(pillars.len(), 3);
        Ok(pillars.into_iter().map(|(_, value)| *value).collect())
    }

    #[test]
    fn unchanged_curve_copies_detach_recorded_inputs_and_preserve_base_pillars() -> Result<()> {
        let mut context = context()?;
        context.initialize()?;
        let _scope = RecordingScope::new();
        Recording::start();
        let mut base = context
            .constructed_elements()
            .discount_curve(&MarketIndex::ESTR)
            .ok_or_else(|| QSError::NotFoundErr("ESTR".into()))?
            .clone();
        base.curve_mut().register_pillars();
        let original = estr_pillars(&base)?;
        assert!(original.iter().all(Recorded::is_recorded));

        // This spread shock leaves the ESTR zero rates unchanged. Registering the copy
        // must give it independent inputs without altering the original.
        let scenario = Scenario::new(vec![Shock::new(
            "OTHER:SPREAD",
            0.005,
            ScenarioType::Absolute,
        )]);
        let view = scenario.apply(&context)?;
        let mut market = view.handle_request(&request(MarketIndex::ESTR))?;
        let copy = market
            .constructed_elements_mut()
            .discount_curves_mut()
            .get_mut(&MarketIndex::ESTR)
            .ok_or_else(|| QSError::NotFoundErr("ESTR view".into()))?;
        assert!(estr_pillars(copy)?.iter().all(|value| !value.is_recorded()));
        copy.curve_mut().register_pillars();
        let registered = estr_pillars(copy)?;
        for ((before, after), independent) in
            original.iter().zip(estr_pillars(&base)?).zip(&registered)
        {
            assert_eq!(before.identity(), after.identity());
            assert!(independent.is_recorded());
            assert_ne!(before.identity(), independent.identity());
            assert_eq!(before.value(), independent.value());
        }

        let factor = copy.curve().discount_factor(Date::new(2027, 2, 24))?;
        factor.differentiate()?;
        assert!(registered.iter().any(|value| value
            .derivative()
            .is_ok_and(|risk| risk.value().abs() > 0.0)));
        for input in original {
            assert_eq!(input.derivative()?.value(), 0.0);
        }
        Ok(())
    }

    #[test]
    fn input_replacement_invalidates_lazy_market_cache() -> Result<()> {
        let context = context()?;
        let _ = context.handle_request(&request(MarketIndex::ESTR))?;
        assert_eq!(
            context
                .request_cache()
                .0
                .borrow()
                .elements
                .discount_curves()
                .len(),
            1
        );
        let changed = context.clone().with_curve_configurations(Vec::new());
        assert!(changed.handle_request(&request(MarketIndex::ESTR)).is_err());
        assert!(context.handle_request(&request(MarketIndex::ESTR)).is_ok());
        Ok(())
    }

    #[test]
    fn simulation_paths_are_reused_or_rebuilt_according_to_requested_dependencies() -> Result<()> {
        let configurations = serde_json::from_value(serde_json::json!([{
            "market_index": "ESTR",
            "model": {"HullWhite": {"alpha": 0.1, "parameter_source": {"Fixed": {"sigma": 0.01}}}},
            "n_paths": 4, "horizon": "1Y"
        }]))
        .map_err(|error| QSError::InvalidValueErr(error.to_string()))?;
        let mut context = context()?.with_simulation_configurations(configurations);
        context.initialize()?;
        let simulation_request =
            MarketDataRequest::default().with_constructed_elements_request(vec![
                ConstructedElementRequest::Simulation {
                    market_index: MarketIndex::ESTR,
                },
            ]);
        let base = context
            .constructed_elements()
            .simulations()
            .get(&MarketIndex::ESTR)
            .ok_or_else(|| QSError::NotFoundErr("base simulation".into()))?;
        for (target, value) in [("OTHER:SPREAD", 0.005), ("ESTR", 0.0)] {
            let unchanged = Scenario::new(vec![Shock::new(target, value, ScenarioType::Absolute)])
                .apply(&context)?;
            let response = unchanged.handle_request(&simulation_request)?;
            let reused = response
                .constructed_elements()
                .simulations()
                .get(&MarketIndex::ESTR)
                .ok_or_else(|| QSError::NotFoundErr("reused simulation".into()))?;
            assert!(Rc::ptr_eq(base.simulation(), reused.simulation()));
        }

        let changed = Scenario::new(vec![Shock::new("ESTR", 0.01, ScenarioType::Absolute)])
            .apply(&context)?;
        let _ = changed.handle_request(&request(MarketIndex::ESTR))?;
        assert!(changed.cache.0.borrow().elements.simulations().is_empty());
        let response = changed.handle_request(&simulation_request)?;
        let rebuilt = response
            .constructed_elements()
            .simulations()
            .get(&MarketIndex::ESTR)
            .ok_or_else(|| QSError::NotFoundErr("rebuilt simulation".into()))?;
        assert!(!Rc::ptr_eq(base.simulation(), rebuilt.simulation()));
        Ok(())
    }

    #[test]
    fn case_variants_of_quote_ids_still_invalidate_scenario_curve_caches() -> Result<()> {
        let date = Date::new(2026, 1, 15);
        let maturity = Date::new(2027, 1, 15);
        let mut quotes = QuoteStore::new(date);
        quotes.add_quote(Quote::new(
            "ZeroRate_EUR_ESTR_1Y_Continuous_Annual".parse()?,
            QuoteLevels::with_mid(0.05),
        ));
        let configuration = CurveConfiguration::new(
            MarketIndex::ESTR,
            DayCounter::Actual365,
            Interpolator::Linear,
            true,
            vec!["zerorate_eur_estr_1y_continuous_annual".into()],
        );
        let mut context = PricingContext::new()
            .with_quote_store(quotes)
            .with_base_currency(Currency::EUR)
            .with_base_index(MarketIndex::ESTR)
            .with_curve_configurations(vec![configuration]);
        context.initialize()?;
        let before = context
            .constructed_elements()
            .discount_curve(&MarketIndex::ESTR)
            .ok_or_else(|| QSError::NotFoundErr("ESTR".into()))?
            .curve()
            .discount_factor(maturity)?
            .value();
        let scenario = Scenario::new(vec![Shock::new(
            "ZeroRate_EUR_ESTR_1Y_Continuous_Annual",
            0.01,
            ScenarioType::Absolute,
        )]);
        let view = scenario.apply(&context)?;
        let shocked = view.handle_request(&request(MarketIndex::ESTR))?;
        let after = shocked
            .constructed_elements()
            .discount_curve(&MarketIndex::ESTR)
            .ok_or_else(|| QSError::NotFoundErr("ESTR".into()))?
            .curve()
            .discount_factor(maturity)?
            .value();
        assert!((before - (-0.05_f64).exp()).abs() < 1e-12);
        assert!((after - (-0.06_f64).exp()).abs() < 1e-12);
        Ok(())
    }
}
