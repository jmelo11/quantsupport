//! Shared interface for generating simulated market observations.
//!
//! At each simulation date, a [`MarketModel`] supplies a [`SimulationResponse`]
//! for each applicable [`SimulationRequest`] in request order.

use crate::{
    ad::scalar::Scalar,
    core::marketdatahandling::{
        discountrequest::DiscountRequest, forwardraterequest::ForwardRateRequest,
        fxrequest::FXRequest, pathdependentrequest::PathDependentRequest, spotrequest::SpotRequest,
    },
    simulations::{MarketPathPlan, SimulationRequest},
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// A full Monte Carlo path: one `Vec<SimulationResponse<T>>` per simulation date.
///
/// In full layout, `scenario[d][i]` is the response for request slot `i` at
/// simulation date `d`. Compact dated layouts contain only that date's active
/// request mapping, preserving global request order.
pub type PathScenario<T> = Vec<Vec<SimulationResponse<T>>>;

/// Market data produced by a [`MarketModel`] for a single request at one date.
///
/// Each field corresponds to a request category in [`SimulationRequest`].
/// Fields can be `None` for unrequested, inactive, or unsupported categories;
/// absence does not establish that no corresponding request was supplied.
#[derive(Default)]
pub struct SimulationResponse<T: Scalar> {
    /// Simulated discount factor.
    discounts: Option<T>,
    /// Simulated forward rate.
    forward_rates: Option<T>,
    /// Simulated FX rate.
    fx_rates: Option<T>,
    /// Simulated spot observation.
    spots: Option<T>,
    /// Simulated path-dependent observation.
    path_dependent_observations: Option<T>,
    /// Numeraire value.
    numeraire: Option<T>,
}

impl<T> SimulationResponse<T>
where
    T: Scalar,
{
    /// Creates an empty response with all fields set to `None`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            discounts: None,
            forward_rates: None,
            fx_rates: None,
            spots: None,
            path_dependent_observations: None,
            numeraire: None,
        }
    }

    /// Returns the discount factor, when available.
    #[must_use]
    pub const fn discounts(&self) -> Option<T> {
        self.discounts
    }

    /// Sets the discount factor. Use `None` to clear the observation.
    pub const fn set_discounts(&mut self, value: Option<T>) {
        self.discounts = value;
    }

    /// Returns the annual forward rate as a decimal, when available.
    #[must_use]
    pub const fn forward_rates(&self) -> Option<T> {
        self.forward_rates
    }

    /// Sets the annual forward rate as a decimal. Use `None` to clear the observation.
    pub const fn set_forward_rates(&mut self, value: Option<T>) {
        self.forward_rates = value;
    }

    /// Returns the FX conversion rate, when available.
    #[must_use]
    pub const fn fx_rates(&self) -> Option<T> {
        self.fx_rates
    }

    /// Sets the FX conversion rate. Use `None` to clear the observation.
    pub const fn set_fx_rates(&mut self, value: Option<T>) {
        self.fx_rates = value;
    }

    /// Returns the spot observation, when available.
    #[must_use]
    pub const fn spots(&self) -> Option<T> {
        self.spots
    }

    /// Sets the spot observation. Use `None` to clear the observation.
    pub const fn set_spots(&mut self, value: Option<T>) {
        self.spots = value;
    }

    /// Returns the path-dependent observation, when available.
    #[must_use]
    pub const fn path_dependent_observations(&self) -> Option<T> {
        self.path_dependent_observations
    }

    /// Sets the path-dependent observation. Use `None` to clear the observation.
    pub const fn set_path_dependent_observations(&mut self, value: Option<T>) {
        self.path_dependent_observations = value;
    }

    /// Returns the numeraire, when available.
    #[must_use]
    pub const fn numeraire(&self) -> Option<T> {
        self.numeraire
    }

    /// Sets the numeraire. Use `None` to clear the observation.
    pub const fn set_numeraire(&mut self, value: Option<T>) {
        self.numeraire = value;
    }
}

/// Generates the market observations for one indexed scenario at a time.
///
/// The model selects the factors, correlations, probability measure and
/// random sequence. A path must be internally consistent across dates and
/// curves. For instance, all loans issued on a given path and date should
/// see the same conditional benchmark discounts. A rate observed later on
/// the path cannot be used to set today's offer.
///
/// Implement [`n_paths`](Self::n_paths), [`set_requests`](Self::set_requests),
/// [`set_evaluation_dates`](Self::set_evaluation_dates) and
/// [`generate_path`](Self::generate_path). For [dated market requests](crate::simulations::MarketRequirements)
/// the required stochastic responses are conditional discount factors.
/// The index convention converts the ratio of two conditional discounts to an annual rate.
///
/// Full response rows support models with any factor structure. Compact
/// dated rows and a reusable [`MarketPathPlan`] are optional optimizations.
/// The individual `resolve_*` methods serve consumers needing observations
/// outside path generation, such as control variates in scripted pricing.
pub trait MarketModel<T: Scalar>: Send + Sync {
    /// Prepares equivalent native path arithmetic, when supported by this model.
    ///
    /// # Errors
    /// Propagates unsupported configurations and missing market dependencies.
    fn compiled_path_plan(&self) -> Result<Option<MarketPathPlan<T>>> {
        Ok(None)
    }
    /// Returns the number of Monte Carlo paths.
    fn n_paths(&self) -> usize;

    /// Generates a single path for the given path index.
    ///
    /// Each index should select a reproducible path for a fixed setup.
    /// Paths may be dependent, for example through antithetic sampling.
    ///
    /// # Errors
    /// Returns an error when path generation or request resolution fails.
    fn generate_path(&self, index: usize) -> Result<PathScenario<T>>;

    /// Sets the simulation date grid.
    fn set_evaluation_dates(&mut self, dates: Vec<Date>);

    /// Sets the market-data requests that must be materialized on every path.
    ///
    /// Replaces any previous requests and resets any dated request mapping.
    fn set_requests(&mut self, requests: Vec<SimulationRequest>);

    /// Optionally identifies the one evaluation date on which each request is
    /// needed. `None` means every date. Models that honor this mapping must
    /// also return true from [`uses_compact_dated_requests`](Self::uses_compact_dated_requests).
    fn set_request_dates(&mut self, _request_dates: Vec<Option<Date>>) {}

    /// Whether generated paths contain only the requests active on each date,
    /// rather than the full global request vector at every date.
    fn uses_compact_dated_requests(&self) -> bool {
        false
    }

    /// Resolves the supported categories of a [`SimulationRequest`] into a
    /// [`SimulationResponse`] through the individual `resolve_*` methods.
    ///
    /// Each populated key, including a conditional discount, must resolve.
    /// Models that return a numeraire add it when generating the path.
    ///
    /// # Errors
    /// Returns an error if any of the individual resolvers fail.
    fn resolve_request(
        &self,
        eval_date: Date,
        request: &SimulationRequest,
    ) -> Result<SimulationResponse<T>> {
        let mut response = SimulationResponse::new();

        if let Some(discount) = request.discount_request() {
            response.discounts = Some(self.resolve_discount_request(eval_date, discount)?);
        }
        if let Some(forward) = request.forward_rate_request() {
            response.forward_rates = Some(self.resolve_forward_rate_request(eval_date, forward)?);
        }
        if let Some(fx) = request.fx_request() {
            response.fx_rates = Some(self.resolve_fx_request(eval_date, fx)?);
        }
        if let Some(spot) = request.spot_request() {
            response.spots = Some(self.resolve_spot_request(eval_date, spot)?);
        }
        if let Some(path) = request.path_dependent_request() {
            response.path_dependent_observations =
                Some(self.resolve_path_dependent_request(eval_date, path)?);
        }

        Ok(response)
    }

    /// Resolves a discount factor `P(eval_date, payment_date)` from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the discount factor cannot be resolved.
    fn resolve_discount_request(&self, _date: Date, _request: &DiscountRequest) -> Result<T> {
        Err(QSError::NotImplementedErr(
            "Discount factor resolution".into(),
        ))
    }

    /// Resolves a forward rate from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the forward rate cannot be resolved.
    fn resolve_forward_rate_request(
        &self,
        _date: Date,
        _request: &ForwardRateRequest,
    ) -> Result<T> {
        Err(QSError::NotImplementedErr("Forward rate resolution".into()))
    }

    /// Resolves an FX rate from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the FX rate cannot be resolved.
    fn resolve_fx_request(&self, _date: Date, _request: &FXRequest) -> Result<T> {
        Err(QSError::NotImplementedErr("FX rate resolution".into()))
    }

    /// Resolves a spot observation from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the spot observation cannot be resolved.
    fn resolve_spot_request(&self, _date: Date, _request: &SpotRequest) -> Result<T> {
        Err(QSError::NotImplementedErr("Spot resolution".into()))
    }

    /// Resolves a path-dependent observation from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the path-dependent observation cannot be resolved.
    fn resolve_path_dependent_request(
        &self,
        _date: Date,
        _request: &PathDependentRequest,
    ) -> Result<T> {
        Err(QSError::NotImplementedErr(
            "Path-dependent observation resolution".into(),
        ))
    }
}

// Keep optional capabilities when the caller selects a model at run time.
impl<T: Scalar, M: MarketModel<T> + ?Sized> MarketModel<T> for Box<M> {
    fn n_paths(&self) -> usize {
        (**self).n_paths()
    }

    fn set_evaluation_dates(&mut self, dates: Vec<Date>) {
        (**self).set_evaluation_dates(dates);
    }

    fn set_requests(&mut self, requests: Vec<SimulationRequest>) {
        (**self).set_requests(requests);
    }

    fn generate_path(&self, index: usize) -> Result<PathScenario<T>> {
        (**self).generate_path(index)
    }

    fn compiled_path_plan(&self) -> Result<Option<MarketPathPlan<T>>> {
        (**self).compiled_path_plan()
    }

    fn set_request_dates(&mut self, dates: Vec<Option<Date>>) {
        (**self).set_request_dates(dates);
    }

    fn uses_compact_dated_requests(&self) -> bool {
        (**self).uses_compact_dated_requests()
    }

    fn resolve_request(
        &self,
        date: Date,
        request: &SimulationRequest,
    ) -> Result<SimulationResponse<T>> {
        (**self).resolve_request(date, request)
    }

    fn resolve_discount_request(&self, date: Date, request: &DiscountRequest) -> Result<T> {
        (**self).resolve_discount_request(date, request)
    }

    fn resolve_forward_rate_request(&self, date: Date, request: &ForwardRateRequest) -> Result<T> {
        (**self).resolve_forward_rate_request(date, request)
    }

    fn resolve_fx_request(&self, date: Date, request: &FXRequest) -> Result<T> {
        (**self).resolve_fx_request(date, request)
    }

    fn resolve_spot_request(&self, date: Date, request: &SpotRequest) -> Result<T> {
        (**self).resolve_spot_request(date, request)
    }

    fn resolve_path_dependent_request(
        &self,
        date: Date,
        request: &PathDependentRequest,
    ) -> Result<T> {
        (**self).resolve_path_dependent_request(date, request)
    }
}

#[cfg(test)]
mod tests {
    //! Prepare market observations using a user-defined discount model.

    use crate::{
        prelude::{
            Date, DayCounter, DiscountRequest, ForwardRateRequest, MarketIndex, MarketRequirements,
            PricingContext, QSError, QuoteStore, RateObservationProvider, Result,
        },
        simulations::{MarketModel, PathScenario, SimulationRequest, SimulationResponse},
    };

    struct Curves<F> {
        rate: F,
        dates: Vec<Date>,
        requests: Vec<SimulationRequest>,
    }

    impl<F: Fn(usize, f64) -> f64 + Send + Sync> MarketModel<f64> for Curves<F> {
        fn n_paths(&self) -> usize {
            2
        }

        fn set_evaluation_dates(&mut self, dates: Vec<Date>) {
            self.dates = dates;
        }

        fn set_requests(&mut self, requests: Vec<SimulationRequest>) {
            self.requests = requests;
        }

        fn generate_path(&self, path: usize) -> Result<PathScenario<f64>> {
            let mut rows = Vec::new();
            for (step, &date) in self.dates.iter().enumerate() {
                let mut row = Vec::new();
                for request in &self.requests {
                    let discount = request.discount_request().ok_or_else(|| {
                        QSError::NotImplementedErr("Only discounts are supported".into())
                    })?;
                    let years = DayCounter::Actual360.year_fraction(date, discount.date());
                    let rate = if step == 0 {
                        0.02
                    } else {
                        (self.rate)(path, years)
                    };
                    let mut response = SimulationResponse::new();
                    response.set_discounts(Some(1.0 / rate.mul_add(years, 1.0)));
                    row.push(response);
                }
                rows.push(row);
            }
            Ok(rows)
        }
    }

    fn market(
        rate: impl Fn(usize, f64) -> f64 + Send + Sync + 'static,
    ) -> Box<dyn MarketModel<f64>> {
        Box::new(Curves {
            rate,
            dates: Vec::new(),
            requests: Vec::new(),
        })
    }

    #[test]
    fn market_requirements_accept_flat_or_two_factor_curves_at_runtime() -> Result<()> {
        let opening = Date::new(2026, 1, 15);
        let fixing = opening + 7;
        let context = PricingContext::new().with_quote_store(QuoteStore::new(opening));
        let index = MarketIndex::EURIBOR3m;
        let request = ForwardRateRequest::new(index.clone(), fixing)
            .with_start_date(fixing)
            .with_end_date(fixing + 90);

        let flat = market(|path, _| [0.02, 0.03][path]);
        let tilted = market(|path, years| {
            let (level, slope) = [(0.02, 0.04), (0.03, -0.02)][path];
            years.mul_add(slope, level)
        });
        for (model, rates) in [(flat, [0.02, 0.03]), (tilted, [0.03, 0.025])] {
            let mut schedule = MarketRequirements::new(opening, fixing)?;
            schedule.observe_fixing(&request)?;
            schedule
                .observe_discount(opening, DiscountRequest::new(index.clone(), opening + 90))?;
            let scenarios = schedule.prepare(&context, model)?;
            assert_eq!(scenarios.path_count(), rates.len());
            for (path, rate) in rates.into_iter().enumerate() {
                let discounts = scenarios.discount_factors(path)?;
                for &date in scenarios.model_dates() {
                    let observations = scenarios.observations_on(date, &discounts)?;
                    if date == opening {
                        assert!(matches!(
                            observations.index_fixing(&request),
                            Err(QSError::InvalidValueErr(_))
                        ));
                        let discount = observations
                            .discount_factor(&DiscountRequest::new(index.clone(), opening + 90))?;
                        assert!((discount - 1.0 / 1.005).abs() < 1e-12);
                    } else {
                        assert!((observations.index_fixing(&request)? - rate).abs() < 1e-12);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn default_response_resolves_each_requested_discount_or_fails() -> Result<()> {
        use crate::prelude::{
            Compounding, Currency, FlatForwardTermStructure, Frequency, LGMMarketModel,
            LGMRateModel, RateDefinition,
        };
        let cut = Date::new(2026, 1, 15);
        let basis = DayCounter::Actual365;
        let definition = RateDefinition::new(basis, Compounding::Continuous, Frequency::Annual);
        let curve = FlatForwardTermStructure::new(cut, 0.025_f64, definition);
        let mut model = LGMMarketModel::new(Currency::EUR, MarketIndex::ESTR, cut, basis);
        let key = DiscountRequest::new(MarketIndex::ESTR, cut + 365);
        let request = SimulationRequest::default().with_discount_request(key.clone());
        assert!(model.resolve_request(cut, &request).is_err());
        assert!(market(|_, _| 0.02).resolve_request(cut, &request).is_err());
        model.add_curve_model(MarketIndex::ESTR, LGMRateModel::new(0.03, 0.01, &curve));
        let direct = model.resolve_discount_request(cut, &key)?;
        assert!((direct - (-0.025_f64).exp()).abs() < 1e-14);
        assert_eq!(
            model.resolve_request(cut, &request)?.discounts(),
            Some(direct)
        );
        assert!(model
            .resolve_request(cut, &SimulationRequest::default())?
            .discounts()
            .is_none());
        Ok(())
    }

    #[test]
    fn only_explicit_drivers_share_the_benchmark_factor() -> Result<()> {
        use crate::prelude::{
            Compounding, Currency, DiscountRequest, FlatForwardTermStructure, Frequency,
            LGMMarketModel, LGMRateModel, RateDefinition,
        };

        let cut = Date::new(2026, 1, 15);
        let date = cut + 90;
        let maturity = date + 365;
        let basis = DayCounter::Actual365;
        let rates = RateDefinition::new(basis, Compounding::Continuous, Frequency::Annual);
        let benchmark = FlatForwardTermStructure::new(cut, 0.025, rates);
        let premium = FlatForwardTermStructure::new(cut, 0.004, rates);
        let lp = MarketIndex::Other("EUR-LP".into());
        let mut model =
            LGMMarketModel::new(Currency::EUR, MarketIndex::ESTR, cut, basis).with_n_paths(2);
        model.add_curve_model(MarketIndex::ESTR, LGMRateModel::new(0.03, 0.01, &benchmark));
        model.add_curve_model(lp.clone(), LGMRateModel::new(0.03, 0.0, &premium));
        model.set_requests(vec![SimulationRequest::default()
            .with_discount_request(DiscountRequest::new(lp.clone(), maturity))]);
        model.set_evaluation_dates(vec![date]);
        let discounts = |rates: &LGMMarketModel<'_, f64>| -> Result<[f64; 2]> {
            let compiled = rates.prepare_path_plan()?;
            let mut discounts = [0.0; 2];
            for (path, value) in discounts.iter_mut().enumerate() {
                let direct = rates.generate_path(path)?;
                let cached = compiled.generate_path(path)?;
                *value = direct[0][0]
                    .discounts()
                    .ok_or_else(|| QSError::NotFoundErr("LP".into()))?;
                assert!((*value - cached[0][0].discounts().unwrap_or_default()).abs() < 1e-12);
            }
            Ok(discounts)
        };
        for discount in discounts(&model)? {
            assert!((discount - (-0.004_f64).exp()).abs() < 1e-12);
        }
        model.add_curve_model(lp.clone(), LGMRateModel::new(0.03, 0.01, &premium));
        let independent = discounts(&model)?;
        assert!((independent[0] - independent[1]).abs() > 1e-8);
        model.set_curve_driver(lp, MarketIndex::ESTR);
        let shared = discounts(&model)?;
        assert!((independent[0] - shared[0]).abs() > 1e-8);
        Ok(())
    }
}
