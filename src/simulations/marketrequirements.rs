//! Collect contractual observations once and assign their slots on the existing market model.

use std::{
    collections::{hash_map::Entry, BTreeSet, HashMap, HashSet},
    mem::take,
};

use crate::{
    ad::{scalar::Scalar, Recorded},
    core::marketdatahandling::{
        discountrequest::DiscountRequest,
        fixingrequest::FixingRequest,
        forwardraterequest::ForwardRateRequest,
        marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        rateobservationprovider::RateObservationProvider,
    },
    indices::marketindex::MarketIndex,
    rates::interestrate::RateDefinition,
    simulations::{
        MarketModel, MarketPathPlan, PathScenario, SimulationRequest, SimulationResponse,
    },
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// Conditional discount factors and index observations a simulation may need.
///
/// An offer on 1 June for a five-year loan needs a curve on 1 June through
/// the last payment, even if the simulation ends in December or no customer
/// accepts. Many possible contracts share each request. Register only data
/// dependencies here. The consumer controls when to trade and when to report.
///
/// [`Self::prepare`] resolves publications and deterministic curves from the
/// opening provider. Only dates requiring stochastic discounts enter the
/// market model's time grid and determine its random coordinates.
pub struct MarketRequirements {
    opening: Date,
    horizon: Date,
    deterministic: HashSet<MarketIndex>,
    requests: Vec<(Date, DiscountRequest)>,
    discounts: HashMap<MarketIndex, HashMap<(Date, Date), usize>>,
    fixings: HashMap<ForwardRateRequest, (ForwardRateRequest, f64)>,
}

impl MarketRequirements {
    /// Bound observation dates without requesting any prices.
    ///
    /// # Errors
    /// Requires a valid opening date and a strictly later horizon.
    pub fn new(opening: Date, horizon: Date) -> Result<Self> {
        if opening == Date::empty() || horizon <= opening {
            return Err(QSError::InvalidValueErr(
                "Projection horizon must follow opening".into(),
            ));
        }
        Ok(Self {
            opening,
            horizon,
            deterministic: HashSet::new(),
            requests: Vec::new(),
            discounts: HashMap::new(),
            fixings: HashMap::new(),
        })
    }

    /// The valuation cut for historical publications and opening curves.
    #[must_use]
    pub const fn opening_date(&self) -> Date {
        self.opening
    }

    /// Last observation date. Payments and reset tenors may extend beyond it.
    #[must_use]
    pub const fn horizon(&self) -> Date {
        self.horizon
    }

    /// Combine the price requirements of portfolios or alternative policies.
    /// Use one prepared union to compare policies on common market paths.
    /// An explicit basis takes precedence over a direct fixing in either order.
    ///
    /// # Errors
    /// Rejects different horizons or conflicting explicit fixing sources.
    pub fn merge_requirements(&mut self, other: Self) -> Result<()> {
        if (self.opening, self.horizon) != (other.opening, other.horizon) {
            return Err(QSError::InvalidValueErr(
                "Market requirements need the same opening date and horizon".into(),
            ));
        }
        for (target, (reference, basis)) in &other.fixings {
            if target != reference || *basis != 0.0 {
                self.check_fixing_source(target, reference, *basis)?;
            }
        }
        for (target, (reference, basis)) in other.fixings {
            if target == reference && basis == 0.0 {
                self.fixings.entry(target).or_insert((reference, basis));
            } else {
                self.fixings.insert(target, (reference, basis));
            }
        }
        self.deterministic.extend(other.deterministic);
        for (date, request) in other.requests {
            self.observe_discount(date, request)?;
        }
        Ok(())
    }

    /// Use deterministic forward discount factors from the opening market for one curve.
    ///
    /// For an observation at `t` and payment at `T`, use `P(0,T) / P(0,t)`.
    /// For example, treasury can roll down the liquidity premium term structure
    /// while the benchmark rate follows stochastic paths. All scenarios then
    /// share the same premium discount for that date pair. A recorded run
    /// retains sensitivities to the opening curve.
    pub fn roll_down(&mut self, index: MarketIndex) {
        self.deterministic.insert(index);
    }

    /// Curves whose future discounts are ratios of opening discount factors.
    pub fn roll_down_indices(&self) -> impl Iterator<Item = &MarketIndex> {
        self.deterministic.iter()
    }

    /// Distinct curves the simulation may need for discounts and projected fixings.
    ///
    /// Call after setting index bases and deterministic curves. A fixing on
    /// the opening date may still require projection until history is loaded.
    pub fn required_indices(&self) -> impl Iterator<Item = &MarketIndex> {
        let references = self
            .fixings
            .values()
            .filter(|(request, _)| request.fixing_date() >= self.opening)
            .map(|(request, _)| request.market_index_ref());
        let mut seen = HashSet::new();
        self.discounts
            .keys()
            .chain(references)
            .filter(move |&index| !self.deterministic.contains(index) && seen.insert(index))
    }

    /// Curves needed to forecast earlier resets in projection-only mode.
    /// Include these in opening curve risk even if the corresponding index
    /// requires no stochastic factor. With anchored history the set is empty.
    pub fn historical_projection_indices(
        &self,
        anchor_fixings: bool,
    ) -> impl Iterator<Item = &MarketIndex> {
        let mut seen = HashSet::new();
        self.fixings
            .keys()
            .filter(move |request| !anchor_fixings && request.fixing_date() < self.opening)
            .map(ForwardRateRequest::market_index_ref)
            .filter(move |&index| seen.insert(index))
    }

    /// Requests one conditional discount, deduplicated across books.
    ///
    /// # Errors
    /// Rejects a past maturity or an observation date outside the horizon.
    pub fn observe_discount(&mut self, date: Date, request: DiscountRequest) -> Result<()> {
        if date < self.opening || date > self.horizon {
            return Err(QSError::InvalidValueErr(format!(
                "Observation {date} outside projection horizon"
            )));
        }
        let maturity = request.date();
        if maturity < date {
            return Err(QSError::InvalidValueErr(format!(
                "Discount {maturity} predates {date}"
            )));
        }
        if maturity != date {
            self.discounts
                .entry(request.market_index())
                .or_default()
                .entry((date, maturity))
                .or_insert_with(|| {
                    let slot = self.requests.len();
                    self.requests.push((date, request));
                    slot
                });
        }
        Ok(())
    }

    /// Schedules a fixing on its own date, even between reporting dates.
    /// Later fixings remain part of the trade but need no simulated value.
    ///
    /// # Errors
    /// Rejects a missing fixing date. A direct request for an index whose
    /// basis is already specified keeps that basis.
    pub fn observe_fixing(&mut self, request: &ForwardRateRequest) -> Result<()> {
        if self.fixings.contains_key(request) {
            return Ok(());
        }
        self.observe_basis_fixing(request, request, 0.0)
    }

    /// Links all collected fixings of one index to a reference rate plus a
    /// constant annual decimal basis. Apply this after collecting the portfolio
    /// observations. The reference keeps its own tenor, calendar and day count.
    /// The original published target fixes any past or opening observation.
    ///
    /// # Errors
    /// Rejects identical indices, nonfinite spreads, conflicting assignments
    /// and a target fixing date on which the reference is unavailable.
    pub fn with_index_basis(
        mut self,
        target: &MarketIndex,
        reference: &MarketIndex,
        spread: f64,
    ) -> Result<Self> {
        if target == reference || !spread.is_finite() {
            return Err(QSError::InvalidValueErr(format!(
                "Invalid index basis from {reference} to {target}"
            )));
        }
        let requests: Vec<_> = self
            .fixings
            .keys()
            .filter(|request| {
                request.market_index() == *target && request.fixing_date() >= self.opening
            })
            .cloned()
            .collect();
        for request in requests {
            let fixing =
                ForwardRateRequest::published_on_or_before(reference, request.fixing_date())?;
            self.observe_basis_fixing(&request, &fixing, spread)?;
        }
        Ok(self)
    }

    /// Simulates an index as a reference fixing plus a fixed annual decimal basis.
    /// The reference carries its own tenor and conventions. A published target
    /// fixing, including today's fixing, takes precedence over this model.
    /// This can replace a direct request collected from an opening loan.
    ///
    /// # Errors
    /// Rejects inconsistent observation dates, nonfinite basis or conflicting sources.
    pub fn observe_basis_fixing(
        &mut self,
        target: &ForwardRateRequest,
        reference: &ForwardRateRequest,
        basis: f64,
    ) -> Result<()> {
        if target.fixing_date() > self.horizon {
            return Ok(());
        }
        self.check_fixing_source(target, reference, basis)?;
        self.fixings
            .insert(target.clone(), (reference.clone(), basis));
        Ok(())
    }

    fn check_fixing_source(
        &self,
        target: &ForwardRateRequest,
        reference: &ForwardRateRequest,
        basis: f64,
    ) -> Result<()> {
        if target.fixing_date() == Date::empty()
            || target.fixing_date() != reference.fixing_date()
            || !basis.is_finite()
            || self.fixings.get(target).is_some_and(|(source, spread)| {
                let direct = source == target && *spread == 0.0;
                !direct && (source != reference || spread.to_bits() != basis.to_bits())
            })
        {
            return Err(QSError::InvalidValueErr(format!(
                "Conflicting fixing source for {} on {}",
                target.market_index(),
                target.fixing_date()
            )));
        }
        Ok(())
    }

    // Batch the eligible publications. Only an unpublished reset at the
    // opening cut may fall back to a reference fixing plus an index basis.
    fn request_publications(&self, context: &impl MarketDataProvider) -> Result<MarketData> {
        let mut requests = Vec::new();
        let mut seen = HashSet::new();
        let mut request_rate = |rate: &ForwardRateRequest| {
            if let Some(request) = FixingRequest::for_rate(
                rate.market_index_ref(),
                rate.fixing_date(),
                self.opening,
                context.anchor_fixings(),
            ) {
                if seen.insert((request.market_index().clone(), request.date())) {
                    requests.push(request);
                }
            }
        };
        for (target, (reference, _)) in &self.fixings {
            request_rate(target);
            if target != reference && target.fixing_date() == self.opening {
                request_rate(reference);
            }
        }
        if requests.is_empty() {
            return Ok(MarketData::default());
        }
        context.handle_request(&MarketDataRequest::default().with_fixings_request(requests))
    }

    fn prepare_fixings<T: Scalar + From<Recorded>>(
        &mut self,
        context: &impl MarketDataProvider,
    ) -> Result<HashMap<ForwardRateRequest, IndexObservation<T>>> {
        let history = self.request_publications(context)?;
        let opening = self.opening;
        let published = |request: &ForwardRateRequest| -> Result<Option<f64>> {
            FixingRequest::for_rate(
                request.market_index_ref(),
                request.fixing_date(),
                opening,
                context.anchor_fixings(),
            )
            .map_or(Ok(None), |fixing| fixing.published_rate(&history))
        };
        // Projection-only historical resets are opening forwards. Do not
        // ask the model to simulate an observation before its reference date.
        let past_indices: Vec<_> = self
            .historical_projection_indices(context.anchor_fixings())
            .collect();
        let past_curves = context.valuation_curves(&past_indices)?;
        let mut fixings = HashMap::with_capacity(self.fixings.len());
        // Schedule discount factors on the observation date. The index's quote
        // basis can differ from the stochastic model's time convention.
        let mut pending: Vec<_> = take(&mut self.fixings).into_iter().collect();
        pending.sort_by_cached_key(|(target, _)| {
            (
                target.fixing_date(),
                target.market_index().to_string(),
                target.start_date(),
                target.end_date(),
            )
        });
        for (target, (reference, basis)) in pending {
            let date = target.fixing_date();
            if let Some(value) = published(&target)? {
                fixings.insert(target, IndexObservation::Opening(T::scalar(value)));
                continue;
            }
            if date < opening {
                let rate = target.resolve_index_rate(&past_curves, opening, false)?;
                fixings.insert(target, IndexObservation::Opening(T::from(rate)));
                continue;
            }
            if target != reference {
                if let Some(value) = published(&reference)? {
                    fixings.insert(target, IndexObservation::Opening(T::scalar(value + basis)));
                    continue;
                }
            }
            let (Some(start), Some(end)) = (reference.start_date(), reference.end_date()) else {
                return Err(QSError::ValueNotSetErr(format!(
                    "Missing fixing interval on {date}"
                )));
            };
            let index = reference.market_index();
            if start < date || end <= start {
                return Err(QSError::InvalidValueErr(format!(
                    "Invalid fixing interval for {index} on {date}"
                )));
            }
            let definition = index.rate_index_details()?.rate_definition();
            self.observe_discount(date, DiscountRequest::new(index.clone(), start))?;
            self.observe_discount(date, DiscountRequest::new(index.clone(), end))?;
            let years = definition.day_counter().year_fraction(start, end);
            let maturities = &self.discounts[&index];
            fixings.insert(
                target,
                IndexObservation::Projected {
                    start: maturities.get(&(date, start)).copied(),
                    end: maturities[&(date, end)],
                    years,
                    definition,
                    basis,
                },
            );
        }
        Ok(fixings)
    }

    // Each stochastic observation date consumes a time step in the model.
    // Publications and deterministic discounts use no random coordinates.
    fn stochastic_dates(&self) -> Vec<Date> {
        self.requests
            .iter()
            .filter(|(_, request)| !self.deterministic.contains(request.market_index_ref()))
            .map(|(date, _)| *date)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    // Many dealing dates share repayment dates. Keep one opening discount
    // per curve and date, including its recorded inputs.
    fn rolled_discount(
        date: Date,
        request: &DiscountRequest,
        opening: &MarketData,
        cache: &mut HashMap<MarketIndex, HashMap<Date, Recorded>>,
    ) -> Result<Recorded> {
        let index = request.market_index_ref();
        let discounts = cache.entry(index.clone()).or_default();
        request.conditional_discount(date, |payment| match discounts.entry(payment) {
            Entry::Occupied(entry) => Ok(*entry.get()),
            Entry::Vacant(entry) => {
                let curve = opening
                    .constructed_elements()
                    .discount_curve(index)
                    .ok_or_else(|| QSError::NotFoundErr(format!("Discount curve for {index}")))?;
                Ok(*entry.insert(curve.curve().discount_factor(payment)?))
            }
        })
    }

    /// Bind dated observations to a market-data provider and a model at the same valuation cut.
    ///
    /// Anchored history is mandatory and today's publication takes precedence.
    /// With anchoring disabled, historical resets are forecast from the opening
    /// index curve. A future publication in the provider is ignored. Later resets are
    /// projected from conditional discount factors using the index conventions
    /// and any configured basis. Curves selected for [`Self::roll_down`] come
    /// from the opening market. The remaining requests go to a concrete model
    /// or a `Box<dyn MarketModel<T>>` selected at run time.
    ///
    /// The supplied model determines the probability measure and factor
    /// structure. Keep its benchmark, projection and liquidity curves
    /// consistent with the meanings assigned to the requested indices.
    ///
    /// # Errors
    /// Rejects inconsistent dates, absent historical fixings and empty path sets.
    pub fn prepare<T: Scalar + From<Recorded>, M: MarketModel<T>>(
        mut self,
        context: &impl MarketDataProvider,
        mut model: M,
    ) -> Result<PreparedScenarios<T, M>> {
        if context.evaluation_date() != self.opening || model.n_paths() == 0 {
            return Err(QSError::InvalidValueErr(
                "Projection requires matching valuation dates and at least one path".into(),
            ));
        }
        let fixings = self.prepare_fixings(context)?;
        let curves = self
            .deterministic
            .iter()
            .filter(|index| self.discounts.contains_key(*index))
            .collect::<Vec<_>>();
        let market = context.valuation_curves(&curves)?;
        let dates = self.stochastic_dates();
        let mut requests = Vec::new();
        let mut request_dates = Vec::new();
        let mut slots = Vec::with_capacity(self.requests.len());
        let mut counts = vec![0; dates.len()];
        let mut simulated = Vec::new();
        let mut initial_discounts = HashMap::new();
        for (date, discount) in self.requests {
            if self.deterministic.contains(discount.market_index_ref()) {
                let factor =
                    Self::rolled_discount(date, &discount, &market, &mut initial_discounts)?;
                slots.push(DiscountObservation::Deterministic(T::from(factor)));
                continue;
            }
            let step = dates
                .binary_search(&date)
                .map_err(|_| QSError::NotFoundErr(format!("Observation date {date}")))?;
            slots.push(DiscountObservation::Simulated(requests.len()));
            simulated.push((step, counts[step]));
            counts[step] += 1;
            requests.push(SimulationRequest::default().with_discount_request(discount));
            request_dates.push(Some(date));
        }
        // Configure the compact slots before assigning the full grid.
        // This lets compact models avoid building every request on every date.
        model.set_requests(requests);
        model.set_request_dates(request_dates);
        model.set_evaluation_dates(dates.clone());
        if !model.uses_compact_dated_requests() {
            for (global, (_, index)) in simulated.iter_mut().enumerate() {
                *index = global;
            }
        }
        // Reuse the model's path arithmetic when available.
        let plan = if simulated.is_empty() {
            None
        } else {
            model.compiled_path_plan()?
        };
        Ok(PreparedScenarios {
            opening: self.opening,
            horizon: self.horizon,
            simulated,
            model,
            plan,
            dates,
            slots,
            discounts: self.discounts,
            fixings,
        })
    }
}

/// A publication or opening forward, or a reset from future conditional prices.
enum IndexObservation<T> {
    Opening(T),
    Projected {
        start: Option<usize>,
        end: usize,
        years: f64,
        definition: RateDefinition,
        basis: f64,
    },
}

/// A deterministic roll-down or a slot in the active market observations.
enum DiscountObservation<T> {
    Deterministic(T),
    Simulated(usize),
}

/// A market model and the mapping from financial observations to responses on each path.
///
/// Preparation resolves dependencies once. [`Self::discount_factors`] then
/// loads one scenario and [`Self::observations_on`] exposes its market as of
/// any date inside the horizon. The same mapping can be used to compare portfolios with
/// compatible calendars and observation needs.
pub struct PreparedScenarios<T: Scalar, M: MarketModel<T>> {
    model: M,
    plan: Option<MarketPathPlan<T>>,
    opening: Date,
    horizon: Date,
    dates: Vec<Date>,
    slots: Vec<DiscountObservation<T>>,
    simulated: Vec<(usize, usize)>,
    discounts: HashMap<MarketIndex, HashMap<(Date, Date), usize>>,
    fixings: HashMap<ForwardRateRequest, IndexObservation<T>>,
}

impl<T: Scalar, M: MarketModel<T>> PreparedScenarios<T, M> {
    /// The model after it has received the dated requests and evaluation grid.
    /// External providers can use this to load the requested observations in
    /// one batch before parallel path generation begins.
    #[must_use]
    pub const fn model(&self) -> &M {
        &self.model
    }

    /// Number of scenarios configured on the market model.
    #[must_use]
    pub fn path_count(&self) -> usize {
        self.model.n_paths()
    }

    /// Cut at which the market and historical observations were resolved.
    #[must_use]
    pub const fn opening_date(&self) -> Date {
        self.opening
    }

    /// Last date for which an observation can be read.
    #[must_use]
    pub const fn horizon(&self) -> Date {
        self.horizon
    }

    /// Dates with stochastic discount requests, in model step order.
    /// An empty grid is valid for a portfolio with only deterministic inputs.
    #[must_use]
    pub fn model_dates(&self) -> &[Date] {
        &self.dates
    }

    /// Extracts the requested stochastic discounts in schedule order from
    /// the market model's compact or full response grid.
    ///
    /// # Errors
    /// Rejects missing or invalid observations and out-of-range path indices.
    pub fn discount_factors(&self, scenario: usize) -> Result<Vec<T>> {
        if scenario >= self.path_count() {
            return Err(QSError::InvalidValueErr(format!(
                "Unknown market scenario {scenario}"
            )));
        }
        if self.simulated.is_empty() {
            return Ok(Vec::new());
        }
        let path = self
            .plan
            .as_ref()
            .map_or_else(
                || self.model.generate_path(scenario),
                |plan| plan.generate_path(scenario),
            )
            .map_err(|error| error.context(format!("market scenario {scenario}")))?;
        self.extract_discounts(&path, scenario)
    }

    fn extract_discounts(&self, path: &PathScenario<T>, scenario: usize) -> Result<Vec<T>> {
        if path.len() != self.dates.len() {
            return Err(QSError::InvalidValueErr(format!(
                "Incomplete market grid on scenario {scenario}"
            )));
        }
        let mut discounts = Vec::with_capacity(self.simulated.len());
        for &(step, index) in &self.simulated {
            let discount = path
                .get(step)
                .and_then(|row| row.get(index))
                .and_then(SimulationResponse::discounts)
                .ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "Missing discount {index} on {} in scenario {scenario}",
                        self.dates[step]
                    ))
                })?;
            if !discount.value().is_finite() || discount <= 0.0 {
                return Err(QSError::InvalidValueErr(format!(
                    "Invalid discount {index} on {} in scenario {scenario}",
                    self.dates[step]
                )));
            }
            discounts.push(discount);
        }
        Ok(discounts)
    }

    /// Read a path at an arbitrary date, including days between market steps.
    /// A fixing remains visible after publication. A conditional discount
    /// is available only on its exact observation date. Prices are never
    /// interpolated or carried forward to create an extra market step.
    ///
    /// # Errors
    /// Rejects dates outside the projection and inconsistent discount vectors.
    pub fn observations_on<'a>(
        &'a self,
        date: Date,
        discounts: &'a [T],
    ) -> Result<impl RateObservationProvider<T> + 'a> {
        if date < self.opening || date > self.horizon {
            return Err(QSError::InvalidValueErr(format!(
                "Observation {date} outside projection horizon"
            )));
        }
        if discounts.len() != self.simulated.len() {
            return Err(QSError::InvalidValueErr(
                "Inconsistent discount layout".into(),
            ));
        }
        Ok(ScenarioObservation {
            layout: self,
            discounts,
            date,
        })
    }
}

/// A dated view borrows the common observations and prevents future fixing access.
struct ScenarioObservation<'a, T: Scalar, M: MarketModel<T>> {
    layout: &'a PreparedScenarios<T, M>,
    discounts: &'a [T],
    date: Date,
}

impl<T: Scalar, M: MarketModel<T>> ScenarioObservation<'_, T, M> {
    fn resolve(&self, slot: usize) -> T {
        match self.layout.slots[slot] {
            DiscountObservation::Deterministic(discount) => discount,
            DiscountObservation::Simulated(index) => self.discounts[index],
        }
    }
}

impl<T: Scalar, M: MarketModel<T>> RateObservationProvider<T> for ScenarioObservation<'_, T, M> {
    fn observation_date(&self) -> Date {
        self.date
    }

    fn discount_factor(&self, request: &DiscountRequest) -> Result<T> {
        let index = request.market_index_ref();
        let maturity = request.date();
        if maturity < self.date {
            return Err(QSError::InvalidValueErr(format!(
                "Past discount date {maturity}"
            )));
        }
        if maturity == self.date {
            return Ok(T::one());
        }
        let slot = self
            .layout
            .discounts
            .get(index)
            .and_then(|dates| dates.get(&(self.date, maturity)))
            .ok_or_else(|| {
                QSError::NotFoundErr(format!(
                    "Discount for {index} to {maturity} on {}",
                    self.date
                ))
            })?;
        Ok(self.resolve(*slot))
    }

    fn index_fixing(&self, request: &ForwardRateRequest) -> Result<T> {
        if request.fixing_date() > self.date {
            return Err(QSError::InvalidValueErr(format!(
                "Future fixing on {}",
                request.fixing_date()
            )));
        }
        let slot = self.layout.fixings.get(request).ok_or_else(|| {
            QSError::NotFoundErr(format!(
                "Unscheduled fixing for {} on {}",
                request.market_index(),
                request.fixing_date()
            ))
        })?;
        match *slot {
            IndexObservation::Opening(value) => Ok(value),
            IndexObservation::Projected {
                start,
                end,
                years,
                definition,
                basis,
            } => {
                let first = start.map_or_else(T::one, |index| self.resolve(index));
                let factor = first.div_val(self.resolve(end));
                Ok(definition
                    .rate_from_factor(factor, years)?
                    .add_val(T::scalar(basis)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use crate::{
        ad::{Recorded, Recording, RecordingScope},
        core::marketdatahandling::rateobservationprovider::RateObservationProvider,
        core::{
            elements::curveelement::DiscountCurveElement,
            marketdatahandling::{
                constructedelementstore::ConstructedElementStore, discountrequest::DiscountRequest,
                forwardraterequest::ForwardRateRequest,
            },
            pricingcontext::PricingContext,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        models::lgm::{lgmcomponents::LGMRateModel, lgmmarketmodel::LGMMarketModel},
        quotes::{fixingstore::FixingStore, quotestore::QuoteStore},
        rates::{
            compounding::Compounding, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        simulations::MarketModel,
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    use super::MarketRequirements;

    #[test]
    fn a_projection_needs_a_real_opening_date_and_positive_horizon() {
        let start = Date::new(2026, 1, 15);
        assert!(MarketRequirements::new(Date::empty(), start).is_err());
        assert!(MarketRequirements::new(start, start).is_err());
        assert!(MarketRequirements::new(start, start - 1).is_err());
    }

    #[test]
    fn index_basis_rejects_self_reference_and_nonfinite_spreads() -> Result<()> {
        let cut = Date::new(2026, 1, 15);
        let reference = MarketIndex::ESTR;
        assert!(MarketRequirements::new(cut, cut + 10)?
            .with_index_basis(&reference, &reference, 0.001)
            .is_err());
        assert!(MarketRequirements::new(cut, cut + 10)?
            .with_index_basis(&MarketIndex::EURIBOR3m, &reference, f64::NAN)
            .is_err());
        Ok(())
    }

    #[test]
    fn required_indices_follow_basis_assignments_and_exclude_history_and_roll_down() -> Result<()> {
        let opening = Date::new(2026, 1, 15);
        let mut schedule = MarketRequirements::new(opening, opening + 30)?;
        schedule.observe_fixing(&ForwardRateRequest::new(
            MarketIndex::EURIBOR6m,
            opening - 1,
        ))?;
        schedule.observe_fixing(&ForwardRateRequest::new(MarketIndex::EURIBOR3m, opening))?;
        schedule.observe_discount(
            opening,
            DiscountRequest::new(MarketIndex::SOFR, opening + 10),
        )?;
        schedule.roll_down(MarketIndex::SOFR);
        schedule = schedule.with_index_basis(&MarketIndex::EURIBOR3m, &MarketIndex::ESTR, 0.001)?;
        assert!(schedule.required_indices().eq([&MarketIndex::ESTR]));
        schedule.observe_discount(
            opening,
            DiscountRequest::new(MarketIndex::ESTR, opening + 90),
        )?;
        assert!(schedule.required_indices().eq([&MarketIndex::ESTR]));
        Ok(())
    }

    #[test]
    fn published_and_projected_observations_stay_on_their_own_dates() -> Result<()> {
        let cut = Date::new(2026, 1, 15);
        let fixing = cut + 7;
        let horizon = cut + 14;
        let request = |index, date| {
            ForwardRateRequest::new(index, date)
                .with_start_date(date)
                .with_end_date(date + 1)
        };
        let previous = request(MarketIndex::ESTR, cut - 1);
        let opening = request(MarketIndex::ESTR, cut);
        let reference = request(MarketIndex::ESTR, fixing);
        let term = request(MarketIndex::EURIBOR3m, fixing);
        let spot = request(MarketIndex::EURIBOR3m, cut);
        let published = request(MarketIndex::EURIBOR6m, cut);
        let mut history = FixingStore::default();
        history.add_fixing(&MarketIndex::ESTR, cut - 1, 0.015);
        history.add_fixing(&MarketIndex::ESTR, cut, 0.016);
        history.add_fixing(&MarketIndex::EURIBOR6m, cut, 0.021);
        // A backtest store may contain future observations. Using one would leak information.
        history.add_fixing(&MarketIndex::ESTR, fixing, 0.99);
        let context = PricingContext::new()
            .with_quote_store(QuoteStore::new(cut))
            .with_fixing_store(history);
        let basis = DayCounter::Actual365;
        let curve = FlatForwardTermStructure::new(
            cut,
            0.03,
            RateDefinition::new(basis, Compounding::Continuous, Frequency::Annual),
        );
        let mut model =
            LGMMarketModel::new(Currency::EUR, MarketIndex::ESTR, cut, basis).with_n_paths(2);
        model.add_curve_model(MarketIndex::ESTR, LGMRateModel::new(0.03, 0.01, &curve));
        let mut schedule = MarketRequirements::new(cut, horizon)?;
        for observation in [
            &previous, &opening, &reference, &reference, &term, &spot, &published,
        ] {
            schedule.observe_fixing(observation)?;
        }
        schedule = schedule
            .with_index_basis(&MarketIndex::EURIBOR3m, &MarketIndex::ESTR, 0.002)?
            .with_index_basis(&MarketIndex::EURIBOR6m, &MarketIndex::ESTR, 0.004)?;
        assert!(schedule
            .observe_basis_fixing(&term, &reference, 0.003)
            .is_err());
        let model: Box<dyn MarketModel<f64> + '_> = Box::new(model);
        let simulation = schedule.prepare(&context, model)?;
        assert!(simulation.model.uses_compact_dated_requests());
        assert!(simulation.plan.is_some());
        // Opening publications and a terminal report consume no random draws.
        assert_eq!(simulation.model_dates(), &[fixing]);
        let mut observed = [0.0; 2];
        for (path, rate) in observed.iter_mut().enumerate() {
            let discounts = simulation.discount_factors(path)?;
            let direct = simulation.model.generate_path(path)?;
            let reference_discounts = simulation.extract_discounts(&direct, path)?;
            assert_eq!(discounts.len(), reference_discounts.len());
            for (replayed, direct) in discounts.iter().zip(reference_discounts) {
                // Both routes use the same Sobol draws and term structure.
                assert!((*replayed - direct).abs() < 1e-14);
            }
            for date in [cut, fixing, horizon] {
                let market = simulation.observations_on(date, &discounts)?;
                assert!((market.index_fixing(&previous)? - 0.015).abs() < 1e-14);
                assert!((market.index_fixing(&opening)? - 0.016).abs() < 1e-14);
                assert!((market.index_fixing(&spot)? - 0.018).abs() < 1e-14);
                // The published six-month fixing overrides the assumed 40 bp basis.
                assert!((market.index_fixing(&published)? - 0.021).abs() < 1e-14);
                if date == cut {
                    assert!(market.index_fixing(&term).is_err());
                } else if date == fixing {
                    *rate = market.index_fixing(&reference)?;
                    let discount = market
                        .discount_factor(&DiscountRequest::new(MarketIndex::ESTR, fixing + 1))?;
                    // ESTR uses ACT/360, independently of the model's ACT/365 clock.
                    assert!((1.0 / discount - 1.0).mul_add(-360.0, *rate).abs() < 1e-11);
                } else {
                    assert!((market.index_fixing(&term)? - *rate - 0.002).abs() < 1e-13);
                }
            }
        }
        assert!((observed[0] - observed[1]).abs() > 1e-7);
        Ok(())
    }

    #[test]
    fn rolled_discounts_preserve_separate_curve_sensitivities_at_each_date() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let cut = Date::new(2026, 1, 15);
        let horizon = cut + 90;
        let maturity = cut + 365;
        let basis = DayCounter::Actual365;
        let definition = RateDefinition::new(basis, Compounding::Continuous, Frequency::Annual);
        let benchmark = Recorded::new(0.025);
        let premium = Recorded::new(0.005);
        let indices = [
            (MarketIndex::ESTR, benchmark),
            (MarketIndex::Other("EUR-LP".into()), premium),
        ];
        let mut elements = ConstructedElementStore::default();
        let mut schedule = MarketRequirements::new(cut, horizon)?;
        for (index, rate) in &indices {
            let curve = FlatForwardTermStructure::new(cut, *rate, definition);
            elements.discount_curves_mut().insert(
                index.clone(),
                DiscountCurveElement::new(index.clone(), Rc::new(RefCell::new(curve))),
            );
            schedule.roll_down(index.clone());
            for date in [cut, horizon] {
                schedule.observe_discount(date, DiscountRequest::new(index.clone(), maturity))?;
            }
        }
        let context = PricingContext::new()
            .with_quote_store(QuoteStore::new(cut))
            .with_constructed_elements(elements);
        let model = LGMMarketModel::<Recorded>::new(Currency::EUR, MarketIndex::ESTR, cut, basis)
            .with_n_paths(1);
        let scenarios = schedule.prepare(&context, model)?;
        assert_eq!(scenarios.model_dates(), &[]);
        assert!(scenarios.observations_on(cut - 1, &[]).is_err());
        assert!(scenarios.observations_on(horizon + 1, &[]).is_err());
        assert!(scenarios
            .observations_on(cut, &[Recorded::constant(1.0)])
            .is_err());
        let mut total = Recorded::constant(0.0);
        let mut expected = [0.0; 2];
        for date in [cut, horizon] {
            let market = scenarios.observations_on(date, &[])?;
            let remaining = basis.year_fraction(date, maturity);
            for (position, (index, rate)) in indices.iter().enumerate() {
                let discount =
                    market.discount_factor(&DiscountRequest::new(index.clone(), maturity))?;
                let direct = (-rate.value() * remaining).exp();
                assert!((discount.value() - direct).abs() < 1e-14);
                total += discount;
                // The derivative of D(0,T)/D(0,t) uses the remaining term T-t.
                expected[position] = remaining.mul_add(-direct, expected[position]);
            }
        }
        total.accumulate_gradient_once()?;
        for ((_, rate), sensitivity) in indices.iter().zip(expected) {
            assert!((rate.derivative()?.value() - sensitivity).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn opening_quotes_and_path_resets_share_publications_and_forecast_risk() -> Result<()> {
        let cut = Date::new(2026, 1, 15);
        let basis = DayCounter::Actual365;
        let index = MarketIndex::EURIBOR12m;
        let rate_definition =
            RateDefinition::new(basis, Compounding::Continuous, Frequency::Annual);
        for (lag, anchor, publication) in [
            (0, true, None),
            (0, true, Some(0.0)),
            (0, true, Some(0.06)),
            (0, false, Some(0.06)),
            (2, true, Some(0.06)),
            (2, false, None),
            (2, false, Some(0.06)),
        ] {
            let _scope = RecordingScope::new();
            Recording::start();
            let zero = Recorded::new(0.0225);
            let mut store = ConstructedElementStore::default();
            let curve = FlatForwardTermStructure::new(cut, zero, rate_definition);
            store.discount_curves_mut().insert(
                index.clone(),
                DiscountCurveElement::new(index.clone(), Rc::new(RefCell::new(curve))),
            );
            let mut history = FixingStore::default();
            if let Some(value) = publication {
                history.add_fixing(&index, cut - lag, value);
            }
            let context = PricingContext::new()
                .with_quote_store(QuoteStore::new(cut))
                .with_anchor_fixings(anchor)
                .with_fixing_store(history)
                .with_constructed_elements(store);
            let request = ForwardRateRequest::new(index.clone(), cut - lag)
                .with_start_date(cut)
                .with_end_date(cut + 365);
            let mut requirements = MarketRequirements::new(cut, cut + 30)?;
            requirements.roll_down(index.clone());
            requirements.observe_fixing(&request)?;
            let model = LGMMarketModel::<Recorded>::new(Currency::EUR, index.clone(), cut, basis)
                .with_n_paths(1);
            let scenarios = requirements.prepare(&context, model)?;
            let observed = scenarios.observations_on(cut, &[])?;
            let quoted = context.index_fixing(&request)?;
            let projected = observed.index_fixing(&request)?;
            let accrual = 100_000.0 * 365.0 / 360.0;
            let known = publication.filter(|_| anchor);
            let expected =
                known.map_or_else(|| 100_000.0 * 0.0225_f64.exp_m1(), |rate| rate * accrual);
            for reset in [quoted, projected] {
                assert!(reset.value().mul_add(accrual, -expected).abs() < 1e-8);
            }
            let difference = quoted - projected;
            if known.is_none() {
                difference.differentiate()?;
                assert!(zero.derivative()?.value().abs() < 1e-12);
                projected.differentiate()?;
                let derivative = zero.derivative()?.value() * accrual * 1e-4;
                assert!((-10.0_f64).mul_add(0.0225_f64.exp(), derivative).abs() < 1e-9);
            } else {
                // Add a zero-rate input so the reverse pass also covers a constant reset.
                (projected + zero).differentiate()?;
                assert_eq!(zero.derivative()?.value(), 1.0);
            }
        }
        Ok(())
    }

    #[test]
    fn fixing_visibility_does_not_make_a_stale_conditional_price_available() -> Result<()> {
        let opening = Date::new(2026, 1, 15);
        let fixing = opening + 7;
        let end = opening + 30;
        let index = MarketIndex::ESTR;
        let request = ForwardRateRequest::published_on_or_before(&index, fixing)?;
        let payment = DiscountRequest::new(index.clone(), end + 365);
        let mut requirements = MarketRequirements::new(opening, end)?;
        assert!(requirements
            .observe_discount(opening - 1, payment.clone())
            .is_err());
        assert!(requirements
            .observe_discount(end + 1, payment.clone())
            .is_err());
        assert!(requirements
            .observe_discount(end, DiscountRequest::new(index.clone(), opening))
            .is_err());
        requirements.observe_fixing(&request)?;
        requirements.observe_discount(fixing, payment.clone())?;
        let basis = DayCounter::Actual365;
        let curve = FlatForwardTermStructure::new(
            opening,
            0.03_f64,
            RateDefinition::new(basis, Compounding::Continuous, Frequency::Annual),
        );
        let mut model =
            LGMMarketModel::new(Currency::EUR, index.clone(), opening, basis).with_n_paths(1);
        model.add_curve_model(index, LGMRateModel::new(0.03, 0.01, &curve));
        let context = PricingContext::new().with_quote_store(QuoteStore::new(opening));
        let scenarios = requirements.prepare(&context, model)?;
        let discounts = scenarios.discount_factors(0)?;
        let before = scenarios.observations_on(fixing - 1, &discounts)?;
        let at_reset = scenarios.observations_on(fixing, &discounts)?;
        let later = scenarios.observations_on(fixing + 1, &discounts)?;
        assert!(before.index_fixing(&request).is_err());
        assert!(before.discount_factor(&payment).is_err());
        assert!(at_reset.discount_factor(&payment)? > 0.0);
        assert_eq!(
            at_reset.index_fixing(&request)?,
            later.index_fixing(&request)?
        );
        assert!(later.discount_factor(&payment).is_err());
        Ok(())
    }

    #[test]
    fn missing_history_stops_preparation() -> Result<()> {
        let cut = Date::new(2026, 1, 15);
        let mut schedule = MarketRequirements::new(cut, cut + 1)?;
        schedule.observe_fixing(&ForwardRateRequest::new(MarketIndex::ESTR, cut - 1))?;
        let market = PricingContext::new().with_quote_store(QuoteStore::new(cut));
        let model = LGMMarketModel::<f64>::new(
            Currency::EUR,
            MarketIndex::ESTR,
            cut,
            DayCounter::Actual365,
        );
        assert!(matches!(
            schedule.prepare(&market, model),
            Err(QSError::NotFoundErr(_))
        ));
        Ok(())
    }

    #[test]
    fn merged_requirements_keep_the_basis_and_deduplicate_future_discounts() -> Result<()> {
        let opening = Date::new(2026, 1, 15);
        let reset = opening + 5;
        let target = ForwardRateRequest::new(MarketIndex::EURIBOR3m, reset);
        let reference = ForwardRateRequest::new(MarketIndex::ESTR, reset);
        for basis_first in [true, false] {
            let mut combined = MarketRequirements::new(opening, opening + 30)?;
            for use_basis in [basis_first, !basis_first] {
                let mut local = MarketRequirements::new(opening, opening + 30)?;
                local.observe_discount(
                    reset,
                    DiscountRequest::new(MarketIndex::ESTR, opening + 365),
                )?;
                if use_basis {
                    local.observe_basis_fixing(&target, &reference, 0.001)?;
                } else {
                    local.observe_fixing(&target)?;
                    local.roll_down(MarketIndex::SOFR);
                }
                combined.merge_requirements(local)?;
            }
            assert_eq!(combined.fixings[&target], (reference.clone(), 0.001));
            assert!(combined.deterministic.contains(&MarketIndex::SOFR));
            assert_eq!(combined.requests.len(), 1);
            let mut conflict = MarketRequirements::new(opening, opening + 30)?;
            conflict.observe_basis_fixing(&target, &reference, 0.003)?;
            conflict.observe_discount(
                reset + 3,
                DiscountRequest::new(MarketIndex::ESTR, opening + 365),
            )?;
            assert!(combined.merge_requirements(conflict).is_err());
            assert_eq!(combined.requests.len(), 1);
            assert_eq!(combined.fixings[&target], (reference.clone(), 0.001));
            assert!(combined
                .merge_requirements(MarketRequirements::new(opening, opening + 31)?)
                .is_err());
        }
        Ok(())
    }
}
