//! A [contingent claim](crate::xva::claims::contingentclaim::ContingentClaim)
//! describes one cashflow in an exposure calculation.
//!
//! [`simulation_requests`](crate::xva::claims::contingentclaim::ContingentClaim::simulation_requests)
//! specifies the market observations needed to value the claim.
//! [`evaluate`](crate::xva::claims::contingentclaim::ContingentClaim::evaluate) uses those
//! observations to value it on one simulated path.
//!
//! Use [trade conversion](crate::xva::claims::makecontingentclaim::IntoContingentClaims)
//! to obtain all claims for a trade or the
//! [claim builder](crate::xva::claims::makecontingentclaim::MakeContingentClaim)
//! to specify a single cashflow.

use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    core::{
        collateral::Discountable,
        instrument::AssetClass,
        marketdatahandling::marketrequesttypes::{
            forwardraterequest::ForwardRateRequest, fxrequest::FXRequest,
            pathdependentrequest::PathDependentRequest, spotrequest::SpotRequest,
        },
        trade::Side,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
    xva::{
        claims::claimevaluationstrategy::ClaimEvaluationStrategy,
        processors::{marketmodel::SimulationResponse, preprocessorexecutor::SimulationRequest},
    },
};

/// A single contingent cashflow — the atomic building block for XVA exposure.
///
/// Each claim carries:
/// * **Identity** — `trade_id`, `leg_id`, and a flat-vector `idx` assigned by
///   the [`PreprocessorExecutor`](crate::xva::processors::preprocessorexecutor::PreprocessorExecutor).
/// * **Dates** — `payment_date`, optional `fixing_date`, `accrual_start`, `accrual_end`.
/// * **Economics** — `currency`, optional `foreign_currency`, `notional`, `side`.
/// * **Valuation rule** — a [`ClaimEvaluationStrategy`] that defines how the raw
///   payoff is computed from simulated market data.
/// * **Market reference** — an optional [`MarketIndex`] identifying the underlying
///   rate or spot used for simulation.
/// * **Fixing info** — if the fixing is fully or partially realized at the
///   reference date, the resolved values are stored here so the simulation
///   does not need to recompute them.
pub struct ContingentClaim {
    trade_id: String,
    leg_id: usize,
    idx: Option<usize>,
    payment_date: Date,
    fixing_date: Option<Date>,
    accrual_start: Option<Date>,
    accrual_end: Option<Date>,
    /// The currency in which this claim pays.
    currency: Currency,
    /// If set, the claim involves two currencies (e.g. FX forward, cross-currency swap).
    /// Both `currency` and `foreign_currency` are passed to the FX request so the context
    /// can triangulate and convert to the reporting currency.
    /// If `None`, only `currency` is passed — the context resolves conversion to reporting.
    foreign_currency: Option<Currency>,
    notional: f64,
    side: Side,
    evaluation_strategy: ClaimEvaluationStrategy,
    /// Market index for the underlying (forward rate, spot, etc.).
    /// Discounting is resolved by the context (CSA / discount policy).
    index: Option<MarketIndex>,
    fixing: Option<Fixing>,
    /// Only historical preparation is discarded when changing the market.
    fixing_from_history: bool,
}

/// Either all of the coupon is fixed or only its remaining interval is projected.
enum Fixing {
    Realized(f64),
    Partial {
        details: PartialFixing,
        forecast_start: Date,
    },
}

/// Information for an in-arrears coupon whose accrual period straddles the
/// reference date: the realized portion is locked in, the rest is forecast.
pub struct PartialFixing {
    /// Compound accrual factor for the realized portion: `P₀(start)/P₀(ref_date)`.
    realized_accrual_factor: f64,
    /// Original accrual start date (before adjustment to `ref_date`).
    original_accrual_start: Date,
}

impl PartialFixing {
    /// Returns the compound factor earned over the observed part of the coupon.
    #[must_use]
    pub const fn realized_accrual_factor(&self) -> f64 {
        self.realized_accrual_factor
    }

    /// Returns the contractual start before the forecast interval was shortened.
    #[must_use]
    pub const fn original_accrual_start(&self) -> Date {
        self.original_accrual_start
    }
}

impl ContingentClaim {
    /// Creates a new `ContingentClaim` with all fields specified explicitly.
    ///
    /// Prefer using [`MakeContingentClaim`](super::makecontingentclaim::MakeContingentClaim)
    /// for a more ergonomic builder interface.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub const fn new(
        trade_id: String,
        leg_id: usize,
        payment_date: Date,
        fixing_date: Option<Date>,
        accrual_start: Option<Date>,
        accrual_end: Option<Date>,
        currency: Currency,
        foreign_currency: Option<Currency>,
        notional: f64,
        side: Side,
        evaluation_strategy: ClaimEvaluationStrategy,
        index: Option<MarketIndex>,
    ) -> Self {
        Self {
            trade_id,
            leg_id,
            idx: None,
            payment_date,
            fixing_date,
            accrual_start,
            accrual_end,
            currency,
            foreign_currency,
            notional,
            side,
            evaluation_strategy,
            index,
            fixing: None,
            fixing_from_history: false,
        }
    }

    /// Returns the trade identifier this claim belongs to.
    #[must_use]
    pub fn trade_id(&self) -> &str {
        &self.trade_id
    }

    /// Returns the leg identifier within the trade.
    #[must_use]
    pub const fn leg_id(&self) -> usize {
        self.leg_id
    }

    /// Returns the date on which this cashflow is paid.
    #[must_use]
    pub const fn payment_date(&self) -> Date {
        self.payment_date
    }

    /// Returns the fixing date, if any.
    #[must_use]
    pub const fn fixing_date(&self) -> Option<Date> {
        self.fixing_date
    }

    /// Returns the accrual period start date, if any.
    #[must_use]
    pub const fn accrual_start(&self) -> Option<Date> {
        self.accrual_start
    }

    /// Returns the accrual period end date, if any.
    #[must_use]
    pub const fn accrual_end(&self) -> Option<Date> {
        self.accrual_end
    }

    /// Returns the payment currency.
    #[must_use]
    pub const fn currency(&self) -> Currency {
        self.currency
    }

    /// Returns the foreign currency, if this is a multi-currency claim.
    #[must_use]
    pub const fn foreign_currency(&self) -> Option<Currency> {
        self.foreign_currency
    }

    /// Returns the notional amount.
    #[must_use]
    pub const fn notional(&self) -> f64 {
        self.notional
    }

    /// Returns the side (long/receive or short/pay).
    #[must_use]
    pub const fn side(&self) -> Side {
        self.side
    }

    /// Returns the evaluation strategy that defines how the raw payoff is computed.
    #[must_use]
    pub const fn evaluation_strategy(&self) -> &ClaimEvaluationStrategy {
        &self.evaluation_strategy
    }

    /// Returns the market index for the underlying, if any.
    #[must_use]
    pub const fn index(&self) -> Option<&MarketIndex> {
        self.index.as_ref()
    }

    /// Returns the response-block index assigned by the [`PreprocessorExecutor`](crate::xva::processors::preprocessorexecutor::PreprocessorExecutor).
    /// Identical market-request blocks can be shared by several independent claims.
    #[must_use]
    pub const fn idx(&self) -> Option<usize> {
        self.idx
    }

    /// Sets the flat-vector index used to locate this claim's
    /// [`SimulationResponse`] within a scenario step.
    pub const fn set_idx(&mut self, idx: usize) {
        self.idx = Some(idx);
    }

    /// Discards the previous response binding and any historical fixing.
    /// Explicit fixings supplied by the caller remain in effect.
    pub const fn reset_preparation(&mut self) {
        self.idx = None;
        if self.fixing_from_history {
            self.fixing = None;
            self.fixing_from_history = false;
        }
    }

    /// Applies a historical annual rate when the coupon has no fixing.
    /// The next preparation discards this observation.
    pub const fn apply_historical_rate(&mut self, rate: f64) {
        if self.fixing.is_none() {
            self.set_realized_fixing(rate);
            self.fixing_from_history = true;
        }
    }

    /// Applies the observed compound factor up to `forecast_start` when the
    /// coupon has no fixing. The next preparation discards this observation.
    pub const fn apply_historical_accrual(
        &mut self,
        realized_accrual_factor: f64,
        original_accrual_start: Date,
        forecast_start: Date,
    ) {
        if self.fixing.is_none() {
            self.set_partial_fixing(
                realized_accrual_factor,
                original_accrual_start,
                forecast_start,
            );
            self.fixing_from_history = true;
        }
    }

    /// Supplies a fully realized fixing independent of the history store.
    pub const fn set_realized_fixing(&mut self, rate: f64) {
        self.reset_preparation();
        self.fixing = Some(Fixing::Realized(rate));
    }

    /// Returns the realized fixing, if set.
    #[must_use]
    pub const fn realized_fixing(&self) -> Option<f64> {
        match &self.fixing {
            Some(Fixing::Realized(rate)) => Some(*rate),
            _ => None,
        }
    }

    /// Supplies an explicit partial fixing without changing the contractual
    /// start. Only the forward projection starts at `new_start`.
    pub const fn set_partial_fixing(
        &mut self,
        realized_accrual_factor: f64,
        original_accrual_start: Date,
        new_start: Date,
    ) {
        self.reset_preparation();
        self.fixing = Some(Fixing::Partial {
            details: PartialFixing {
                realized_accrual_factor,
                original_accrual_start,
            },
            forecast_start: new_start,
        });
    }

    /// Returns the partial fixing info, if set.
    #[must_use]
    pub const fn partial_fixing(&self) -> Option<&PartialFixing> {
        match &self.fixing {
            Some(Fixing::Partial { details, .. }) => Some(details),
            _ => None,
        }
    }

    /// Returns the first date of the remaining projection for a partially
    /// fixed coupon, or the contractual accrual start otherwise.
    #[must_use]
    pub const fn forecast_start(&self) -> Option<Date> {
        match &self.fixing {
            Some(Fixing::Partial { forecast_start, .. }) => Some(*forecast_start),
            _ => self.accrual_start,
        }
    }

    /// Builds the simulation data requests needed to evaluate this claim.
    ///
    /// Discounting and reporting-currency conversion are handled by the context
    /// (discount policy / CSA). The claim only declares what market data it needs:
    /// currencies, forward rates, spot observations, or path-dependent observations.
    #[must_use]
    pub fn simulation_request(&self) -> SimulationRequest {
        let fx_request = self.foreign_currency.map_or_else(
            || FXRequest::single(self.currency),
            |quote| FXRequest::pair(self.currency, quote),
        );
        let request = match (&self.evaluation_strategy, &self.index) {
            (
                ClaimEvaluationStrategy::LinearRate { .. }
                | ClaimEvaluationStrategy::NonLinearRate { .. },
                Some(index),
            ) if self.realized_fixing().is_none() => {
                let fixing_date = self.fixing_date.unwrap_or(self.payment_date);
                let forward = ForwardRateRequest::new(index.clone(), fixing_date)
                    .with_start_date(self.forecast_start().unwrap_or(fixing_date))
                    .with_end_date(self.accrual_end.unwrap_or(self.payment_date));
                SimulationRequest::default().with_forward_rate_request(forward)
            }
            (
                ClaimEvaluationStrategy::SpotPayoff {
                    observation_date, ..
                },
                Some(index),
            ) => SimulationRequest::default()
                .with_spot_request(SpotRequest::new(index.clone(), *observation_date)),
            (
                ClaimEvaluationStrategy::PathDependent {
                    observation_dates, ..
                },
                Some(index),
            ) => SimulationRequest::default().with_path_dependent_request(
                PathDependentRequest::new(observation_dates.clone(), index.clone()),
            ),
            (ClaimEvaluationStrategy::ExerciseContingent { inner, .. }, _) => {
                inner.simulation_request()
            }
            _ => SimulationRequest::default(),
        };
        request.with_fx_request(fx_request)
    }

    /// Builds the complete response block needed to evaluate this claim.
    ///
    /// Most claims need one request. A scripted claim adds the requests used
    /// while replaying its event stream after that primary discount/FX request.
    #[must_use]
    pub fn simulation_requests(&self) -> Vec<SimulationRequest> {
        let mut requests = vec![self.simulation_request()];
        if let ClaimEvaluationStrategy::Scripted { payoff } = self.evaluation_strategy() {
            requests.extend_from_slice(payoff.simulation_requests());
        }
        requests
    }

    /// Returns the annual rate including spread and the contractual year fraction.
    fn coupon_terms<T: Scalar>(
        &self,
        response: &SimulationResponse<T>,
        spread: f64,
        day_counter: DayCounter,
    ) -> Result<(T, f64)> {
        let start = self.forecast_start().unwrap_or(self.payment_date);
        let end = self.accrual_end.unwrap_or(self.payment_date);
        let remaining_fraction = day_counter.year_fraction(start, end);
        if let Some(fixing) = self.realized_fixing() {
            return Ok((T::scalar(fixing + spread), remaining_fraction));
        }

        let forward = response
            .forward_rates()
            .ok_or_else(|| self.missing_observation("forward rate"))?;
        let Some(partial) = self.partial_fixing() else {
            return Ok((forward.add_val(T::scalar(spread)), remaining_fraction));
        };

        let full_fraction = day_counter.year_fraction(partial.original_accrual_start, end);
        let projected_factor = T::one().add_val(forward.mul_val(T::scalar(remaining_fraction)));
        let compound = T::scalar(partial.realized_accrual_factor).mul_val(projected_factor);
        let rate = compound.sub_val(T::one()).div_val(T::scalar(full_fraction));
        Ok((rate.add_val(T::scalar(spread)), full_fraction))
    }

    fn missing_observation(&self, name: &str) -> QSError {
        QSError::EvaluationErr(format!(
            "missing {name} for trade '{}' leg {} paying on {}",
            self.trade_id, self.leg_id, self.payment_date
        ))
    }

    /// Checks that the claim's payoff can be simulated without an exercise decision.
    ///
    /// # Errors
    /// Returns an error for exercise-contingent claims, which require an exercise policy.
    pub fn validate_for_simulation(&self) -> Result<()> {
        if matches!(
            self.evaluation_strategy,
            ClaimEvaluationStrategy::ExerciseContingent { .. }
        ) {
            return Err(self.unsupported_exercise());
        }
        Ok(())
    }

    fn unsupported_exercise(&self) -> QSError {
        QSError::NotImplementedErr(format!(
            "exercise policy required for contingent claim '{}'",
            self.trade_id
        ))
    }

    /// Applies discount, FX, direction and notional once to a unit payoff.
    fn payment_value<T: Scalar>(&self, raw: T, response: &SimulationResponse<T>) -> Result<T> {
        let discount = response
            .discounts()
            .ok_or_else(|| self.missing_observation("discount factor"))?;
        let fx = match response.fx_rates() {
            Some(rate) => rate,
            // Stand-alone, single-currency valuation can stay in payment currency.
            None if self.idx.is_none() && self.foreign_currency.is_none() => T::one(),
            None => return Err(self.missing_observation("FX rate")),
        };
        Ok(raw
            .mul_val(discount)
            .mul_val(fx)
            .mul_val(T::scalar(self.side.sign() * self.notional)))
    }

    /// Evaluates a unit payoff and applies its payment terms.
    ///
    /// Supply a discount factor of one for an undiscounted payment. Only a
    /// single-currency claim without a simulation response index may omit
    /// the FX rate. Once preprocessing assigns a response index, supply the
    /// FX rate explicitly, even when it is one.
    ///
    /// # Errors
    /// Returns an error for missing observations, failed payoff evaluation,
    /// unsupported exercise decisions or scripts requiring `evaluate_recorded`.
    pub fn evaluate<T: Scalar + 'static>(&self, response: &SimulationResponse<T>) -> Result<T> {
        let raw = match self.evaluation_strategy() {
            ClaimEvaluationStrategy::Deterministic { amount } => T::scalar(*amount),
            ClaimEvaluationStrategy::LinearRate {
                spread,
                day_counter,
            } => {
                let (rate, accrual) = self.coupon_terms(response, *spread, *day_counter)?;
                rate.mul_val(T::scalar(accrual))
            }
            ClaimEvaluationStrategy::NonLinearRate {
                payoff_ops,
                spread,
                day_counter,
                ..
            } => {
                let (rate, accrual) = self.coupon_terms(response, *spread, *day_counter)?;
                payoff_ops.eval(rate)?.mul_val(T::scalar(accrual))
            }
            ClaimEvaluationStrategy::SpotPayoff { payoff_ops, .. } => {
                let spot = response
                    .spots()
                    .ok_or_else(|| self.missing_observation("spot"))?;
                payoff_ops.eval(spot)?
            }
            ClaimEvaluationStrategy::PathDependent { payoff_ops, .. } => {
                let observation = response
                    .path_dependent_observations()
                    .ok_or_else(|| self.missing_observation("path observation"))?;
                payoff_ops.eval(observation)?
            }
            ClaimEvaluationStrategy::ExerciseContingent { .. } => {
                return Err(self.unsupported_exercise());
            }
            ClaimEvaluationStrategy::Scripted { .. } => {
                return Err(QSError::NotImplementedErr(
                    "scripted claims require scenario-row Recorded evaluation".to_string(),
                ));
            }
        };
        self.payment_value(raw, response)
    }

    /// Evaluates this claim from its indexed response block in a `Recorded` scenario row.
    ///
    /// # Errors
    /// Returns an error if preprocessing has not assigned an index, the model
    /// returned an incomplete response block, or the scripted payoff fails.
    pub fn evaluate_recorded(
        &self,
        evaluation_date: Date,
        responses: &[SimulationResponse<Recorded>],
    ) -> Result<Recorded> {
        let index = self.idx.ok_or_else(|| {
            QSError::EvaluationErr(format!(
                "contingent claim '{}' has not been indexed",
                self.trade_id
            ))
        })?;
        let primary = responses.get(index).ok_or_else(|| {
            QSError::EvaluationErr(format!(
                "missing response {index} for contingent claim '{}'",
                self.trade_id
            ))
        })?;

        let ClaimEvaluationStrategy::Scripted { payoff } = self.evaluation_strategy() else {
            return self.evaluate(primary);
        };

        let first_script_response = index + 1;
        let end_script_response = first_script_response + payoff.simulation_requests().len();
        let script_responses = responses
            .get(first_script_response..end_script_response)
            .ok_or_else(|| {
                QSError::EvaluationErr(format!(
                    "incomplete scripted response block for contingent claim '{}'",
                    self.trade_id
                ))
            })?;
        let raw = payoff.evaluate(evaluation_date, script_responses)?;
        self.payment_value(raw, primary)
    }
}

impl Discountable for ContingentClaim {
    fn asset_class(&self) -> AssetClass {
        AssetClass::InterestRate
    }

    fn currency(&self) -> Currency {
        self.currency
    }

    fn discount_index(&self) -> Option<MarketIndex> {
        self.index.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::ContingentClaim;
    use crate::{
        core::trade::Side,
        currencies::currency::Currency,
        instruments::cashflows::payoffops::PayoffOps,
        time::{date::Date, daycounter::DayCounter},
        utils::errors::{QSError, Result},
        xva::{
            claims::claimevaluationstrategy::{ClaimEvaluationStrategy, PathAggregator},
            processors::marketmodel::SimulationResponse,
        },
    };

    fn payment(strategy: ClaimEvaluationStrategy, side: Side) -> ContingentClaim {
        ContingentClaim::new(
            "payment".into(),
            0,
            Date::new(2026, 1, 1),
            None,
            Some(Date::new(2025, 1, 1)),
            Some(Date::new(2026, 1, 1)),
            Currency::USD,
            None,
            1.0,
            side,
            strategy,
            None,
        )
    }

    #[test]
    fn preparation_discards_history_and_preserves_explicit_fixings() {
        let start = Date::new(2025, 1, 1);
        let mut coupon = payment(
            ClaimEvaluationStrategy::LinearRate {
                day_counter: DayCounter::Actual360,
                spread: 0.0,
            },
            Side::LongReceive,
        );
        coupon.apply_historical_accrual(1.002, start, start + 30);
        assert_eq!(coupon.forecast_start(), Some(start + 30));
        coupon.set_idx(2);
        coupon.reset_preparation();
        assert_eq!(coupon.idx(), None);
        assert_eq!(coupon.forecast_start(), Some(start));

        coupon.apply_historical_rate(0.0);
        assert_eq!(coupon.realized_fixing(), Some(0.0));
        coupon.reset_preparation();
        assert_eq!(coupon.realized_fixing(), None);

        coupon.set_realized_fixing(0.03);
        coupon.apply_historical_rate(0.04);
        coupon.apply_historical_accrual(1.002, start, start + 30);
        coupon.reset_preparation();
        assert_eq!(coupon.realized_fixing(), Some(0.03));
    }

    #[test]
    fn exercise_needs_a_decision_before_valuing_the_child() -> Result<()> {
        for side in [Side::LongReceive, Side::ShortPay] {
            for conversion in [1.0, 1.2] {
                let child = payment(
                    ClaimEvaluationStrategy::Deterministic { amount: 100.0 },
                    side,
                );
                let mut response = SimulationResponse::new();
                response.set_discounts(Some(0.95));
                response.set_fx_rates(Some(conversion));
                assert!(
                    f64::mul_add(95.0 * conversion, -side.sign(), child.evaluate(&response)?).abs()
                        < 1e-12
                );
                let wrapper = payment(
                    ClaimEvaluationStrategy::ExerciseContingent {
                        exercise_date: Date::new(2025, 7, 1),
                        exercise_group: 0,
                        inner: Box::new(child),
                    },
                    side,
                );
                assert!(matches!(
                    wrapper.validate_for_simulation(),
                    Err(QSError::NotImplementedErr(_))
                ));
                assert!(matches!(
                    wrapper.evaluate(&response),
                    Err(QSError::NotImplementedErr(_))
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn unit_discount_and_zero_observations_must_be_explicit() -> Result<()> {
        let mut payment_terms = SimulationResponse::<f64>::new();
        payment_terms.set_discounts(Some(1.0));
        payment_terms.set_fx_rates(Some(1.0));
        let mut fixed = payment(
            ClaimEvaluationStrategy::Deterministic { amount: 100.0 },
            Side::LongReceive,
        );
        assert!((fixed.evaluate(&payment_terms)? - 100.0).abs() < 1e-12);
        let mut missing_discount = SimulationResponse::<f64>::new();
        missing_discount.set_fx_rates(Some(1.0));
        assert!(fixed.evaluate(&missing_discount).is_err());

        let mut domestic = SimulationResponse::<f64>::new();
        domestic.set_discounts(Some(0.95));
        assert!((fixed.evaluate(&domestic)? - 95.0).abs() < 1e-12);
        fixed.set_idx(0);
        assert!(fixed.evaluate(&domestic).is_err());

        for strategy in [
            ClaimEvaluationStrategy::SpotPayoff {
                payoff_ops: PayoffOps::Index,
                strike: 0.0,
                observation_date: Date::new(2025, 7, 1),
            },
            ClaimEvaluationStrategy::PathDependent {
                observation_dates: vec![Date::new(2025, 7, 1)],
                aggregator: PathAggregator::ArithmeticMean,
                payoff_ops: PayoffOps::Index,
                strike: 0.0,
            },
            ClaimEvaluationStrategy::NonLinearRate {
                payoff_ops: PayoffOps::Index,
                spread: 0.0,
                strike: 0.0,
                day_counter: DayCounter::Actual365,
            },
            ClaimEvaluationStrategy::LinearRate {
                spread: 0.0,
                day_counter: DayCounter::Actual365,
            },
        ] {
            let claim = payment(strategy, Side::LongReceive);
            assert!(matches!(
                claim.evaluate(&payment_terms),
                Err(QSError::EvaluationErr(_))
            ));
            let mut observed_zero = SimulationResponse::<f64>::new();
            observed_zero.set_discounts(Some(1.0));
            observed_zero.set_fx_rates(Some(1.0));
            observed_zero.set_forward_rates(Some(0.0));
            observed_zero.set_spots(Some(0.0));
            observed_zero.set_path_dependent_observations(Some(0.0));
            assert!(claim.evaluate(&observed_zero)?.abs() < f64::EPSILON);
        }
        Ok(())
    }
}
