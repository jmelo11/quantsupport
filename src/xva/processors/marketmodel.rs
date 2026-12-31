//! Simulated market observations for exposure calculations.
//!
//! A [market model](crate::xva::processors::marketmodel::MarketModel) generates Monte Carlo paths. At each
//! simulation date it supplies a [response](crate::xva::processors::marketmodel::SimulationResponse) for each
//! [market data request](crate::xva::processors::preprocessorexecutor::SimulationRequest).
//!
//! Most claims need a single response. Claims that combine several payoffs
//! can use a sequence of adjacent responses on the same path.

#![deny(missing_docs)]

use crate::{
    ad::scalar::Scalar,
    core::marketdatahandling::marketrequesttypes::{
        discountrequest::DiscountRequest, forwardraterequest::ForwardRateRequest,
        fxrequest::FXRequest, pathdependentrequest::PathDependentRequest, spotrequest::SpotRequest,
    },
    models::lgm::marketpathplan::MarketPathPlan,
    time::date::Date,
    utils::errors::Result,
    xva::processors::preprocessorexecutor::SimulationRequest,
};

/// A full Monte Carlo path: one `Vec<SimulationResponse<T>>` per simulation date.
///
/// In full layout, `scenario[d][i]` is the response for request slot `i` at
/// simulation date `d`. Compact dated layouts contain only that date's active
/// request mapping, preserving global request order.
pub type PathScenario<T> = Vec<Vec<SimulationResponse<T>>>;

/// Market data produced by a [`MarketModel`] for a single claim at a single
/// simulation date.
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

/// Trait for Monte Carlo market models that generate simulated paths.
///
/// Implementors (e.g. LGM) must provide:
/// * [`generate_path`](Self::generate_path) — yields one [`PathScenario`] per MC path.
/// * [`set_evaluation_dates`](Self::set_evaluation_dates) — configures the time grid.
/// * [`set_requests`](Self::set_requests) — configures the data produced at each date.
/// * Individual `resolve_*` methods for each market data category.
///
/// The default [`resolve_request`](Self::resolve_request) dispatches forward,
/// FX, spot, and path-dependent requests only. Models must override it or
/// populate responses separately to provide discount factors or numeraires.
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
    /// Each index should select a deterministic path for a fixed setup.
    /// Paths need not be independent: LGM pairs consecutive Sobol paths
    /// antithetically.
    ///
    /// # Errors
    /// Returns an error when path generation or request resolution fails.
    fn generate_path(&self, index: usize) -> Result<PathScenario<T>>;

    /// Sets the simulation date grid.
    fn set_evaluation_dates(&mut self, dates: Vec<Date>);

    /// Sets the market-data requests that must be materialized on every path.
    ///
    /// XVA preprocessing and the scripting runtime both use the same request
    /// representation, which keeps model implementations independent of the
    /// consumer evaluating their paths.
    fn set_requests(&mut self, requests: Vec<SimulationRequest>);

    /// Optionally identifies the one evaluation date on which each request is
    /// needed. Portfolio/XVA callers can keep the default (all requests on all
    /// dates); scripted pricing uses this to avoid quadratic request work.
    fn set_request_dates(&mut self, _request_dates: Vec<Option<Date>>) {}

    /// Whether generated paths contain only the requests active on each date,
    /// rather than the full global request vector at every date.
    fn uses_compact_dated_requests(&self) -> bool {
        false
    }

    /// Resolves the supported categories of a [`SimulationRequest`] into a
    /// [`SimulationResponse`] through the individual `resolve_*` methods.
    ///
    /// The default resolves forwards, FX, spots, and path observations only.
    /// It never calls `resolve_discount_request` and leaves discount factors
    /// and numeraires unset. Override this method, or populate responses
    /// separately during path generation, when those quantities are required.
    ///
    /// # Errors
    /// Returns an error if any of the individual resolvers fail.
    fn resolve_request(
        &self,
        eval_date: Date,
        request: &SimulationRequest,
    ) -> Result<SimulationResponse<T>> {
        let mut response = SimulationResponse::new();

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
    fn resolve_discount_request(&self, eval_date: Date, request: &DiscountRequest) -> Result<T>;
    /// Resolves a forward rate from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the forward rate cannot be resolved.
    fn resolve_forward_rate_request(
        &self,
        eval_date: Date,
        request: &ForwardRateRequest,
    ) -> Result<T>;
    /// Resolves an FX rate from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the FX rate cannot be resolved.
    fn resolve_fx_request(&self, eval_date: Date, request: &FXRequest) -> Result<T>;
    /// Resolves a spot observation from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the spot observation cannot be resolved.
    fn resolve_spot_request(&self, eval_date: Date, request: &SpotRequest) -> Result<T>;
    /// Resolves a path-dependent observation from the simulated state.
    ///
    /// # Errors
    /// Returns an error if the path-dependent observation cannot be resolved.
    fn resolve_path_dependent_request(
        &self,
        eval_date: Date,
        request: &PathDependentRequest,
    ) -> Result<T>;
}
