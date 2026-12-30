//! Signed portfolios and aggregation of completed numerical valuations.

use crate::{
    core::{
        cashflowaggregation::{CashflowAggregator, GrossCashflowAggregator},
        evaluationresults::{CashflowKind, CashflowsTable, EvaluationResults, SensitivityMap},
        instrument::Instrument,
        makeportfolioaccumulator::MakePortfolioAccumulator,
        request::Request,
    },
    currencies::currency::Currency,
    math::compensatedsum::CompensatedSum,
    time::date::Date,
    utils::errors::{QSError, Result},
};
use std::{
    any::Any,
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

/// A shared native transaction in a mixed [`Portfolio`].
///
/// This is an ownership handle to the original Rust trade. The underlying
/// type is preserved for [`Evaluator`](crate::core::evaluator::Evaluator)
/// dispatch and typed access with `downcast_ref`. Cloning the handle shares
/// the same contract, including its payment schedule and historical fixings.
pub type AnyTrade = Arc<dyn Any + Send + Sync>;

/// An ordered book of contracts with a common business identifier.
///
/// Repeated entries represent repeated positions. Use [`Self::new`] for
/// signed business or [`Self::empty`] for a book that will receive future
/// trades. Use [`Portfolio::mixed`] and [`Portfolio::add_trade`] when
/// several instruments belong to the same portfolio.
/// [`PortfolioPricer`](crate::pricers::portfoliopricer::PortfolioPricer)
/// values the book.
#[derive(Clone)]
pub struct Portfolio<T = AnyTrade> {
    identifier: String,
    trades: Vec<T>,
}

impl Portfolio<AnyTrade> {
    /// Start a mixed book of native trades with a common business identifier.
    ///
    /// For example, use the same lending desk for receiving loans and paying
    /// term deposits. The portfolio preserves the order of both products.
    /// Each consumer determines which products it can price or project.
    ///
    /// # Errors
    /// Rejects a blank identifier.
    pub fn mixed(identifier: String) -> Result<Self> {
        Self::empty(identifier)
    }
}

impl<T: Send + Sync + 'static> Portfolio<T> {
    /// Share the original transactions for type-based pricing and projection.
    ///
    /// Use this to add a second product to a previously homogeneous book.
    /// Passing an existing mixed portfolio through this method preserves the
    /// native type and the identity of every shared contract.
    #[must_use]
    pub fn into_mixed(self) -> Portfolio<AnyTrade> {
        let trades = self
            .trades
            .into_iter()
            .map(|trade| -> AnyTrade {
                if let Some(shared_trade) = (&trade as &dyn Any).downcast_ref::<AnyTrade>() {
                    Arc::clone(shared_trade)
                } else {
                    Arc::new(trade)
                }
            })
            .collect();
        Portfolio {
            identifier: self.identifier,
            trades,
        }
    }
}

impl<T> Portfolio<T> {
    /// Creates a nonempty portfolio, preserving order and multiplicity.
    ///
    /// # Errors
    /// Rejects a blank identifier or an empty trade list.
    pub fn new(identifier: String, trades: Vec<T>) -> Result<Self> {
        if identifier.trim().is_empty() {
            return Err(QSError::InvalidValueErr(
                "A portfolio requires an identifier".into(),
            ));
        }
        if trades.is_empty() {
            return Err(QSError::InvalidValueErr(
                "A portfolio requires at least one trade".into(),
            ));
        }
        Ok(Self { identifier, trades })
    }

    /// Start a named portfolio before any business has been signed.
    ///
    /// # Errors
    /// Rejects a blank identifier.
    pub fn empty(identifier: String) -> Result<Self> {
        if identifier.trim().is_empty() {
            return Err(QSError::InvalidValueErr(
                "A portfolio requires an identifier".into(),
            ));
        }
        Ok(Self {
            identifier,
            trades: Vec::new(),
        })
    }

    /// Append a transaction, preserving trade order and multiplicity.
    ///
    /// For a typed book, pass the signed trade directly. For a mixed book,
    /// use `book.add_trade(Arc::new(trade))` to share the native contract.
    /// Two entries in the same instrument count as two separate positions.
    pub fn add_trade(&mut self, trade: T) {
        self.trades.push(trade);
    }

    /// Value a book in entry order with a supplied per-trade pricing function.
    ///
    /// Typed portfolio pricers and the mixed-book evaluator use the same
    /// accumulation rules. The pricing function receives only supported,
    /// distinct requests. A missing measure on one member is absent from
    /// the aggregate. Repeated positions contribute once per entry.
    ///
    /// # Errors
    /// Propagates invalid requests, pricing failures and incompatible member
    /// results. Member errors identify the one-based position in this portfolio.
    pub fn evaluate_members(
        &self,
        evaluation_date: Date,
        requests: &[Request],
        cashflow_aggregator: impl CashflowAggregator,
        mut price_trade: impl FnMut(&T, &[Request]) -> Result<EvaluationResults>,
    ) -> Result<EvaluationResults> {
        let mut accumulator = MakePortfolioAccumulator::default()
            .with_requests(requests)
            .with_cashflow_aggregator(cashflow_aggregator)
            .build()?;
        let member_requests = accumulator.requests().to_vec();
        if member_requests.is_empty() {
            return Ok(EvaluationResults::new(
                evaluation_date,
                self.identifier.clone(),
            ));
        }
        for (position, trade) in self.trades.iter().enumerate() {
            let member_result = price_trade(trade, &member_requests).map_err(|error| {
                error.context(format!("pricing portfolio member {}", position + 1))
            })?;
            accumulator
                .accumulate_trade_result(&member_result)
                .map_err(|error| {
                    error.context(format!(
                        "aggregating portfolio member {} ({})",
                        position + 1,
                        member_result.identifier()
                    ))
                })?;
        }
        accumulator.into_evaluation_results(self.identifier.clone())
    }

    /// Update positions without changing the membership or order of the portfolio.
    pub fn trades_mut(&mut self) -> &mut [T] {
        &mut self.trades
    }

    /// Keep the positions selected by `keep` in their original order.
    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        self.trades.retain(keep);
    }

    /// Returns the caller-supplied portfolio identifier.
    #[must_use]
    pub fn identifier(&self) -> &str {
        &self.identifier
    }

    /// Transfer the collection without cloning the underlying contracts.
    #[must_use]
    pub fn into_parts(self) -> (String, Vec<T>) {
        (self.identifier, self.trades)
    }

    /// Returns the original trade list.
    #[must_use]
    pub fn trades(&self) -> &[T] {
        &self.trades
    }
}

impl<T: Send + Sync> Instrument for Portfolio<T> {
    fn identifier(&self) -> String {
        self.identifier.clone()
    }
}

/// Forecast undiscounted payments grouped by payment date and original currency.
pub struct PortfolioCashflowForecast {
    /// Actual payment date; historical payments are retained.
    payment_date: Date,
    /// Currency of the contractual payments.
    currency: Currency,
    /// Net fixed, floating and option-embedded coupon payments.
    interest: f64,
    /// Net redemptions less disbursements, using native cashflow signs.
    capital: f64,
    /// Payments with a type that does not identify interest or capital.
    other: f64,
}

impl PortfolioCashflowForecast {
    /// Returns the forecast payment date, including retained historical payments.
    #[must_use]
    pub const fn payment_date(&self) -> Date {
        self.payment_date
    }

    /// Returns the original payment currency.
    #[must_use]
    pub const fn currency(&self) -> Currency {
        self.currency
    }

    /// Returns forecast coupon interest.
    #[must_use]
    pub const fn interest(&self) -> f64 {
        self.interest
    }

    /// Returns redemptions less disbursements.
    #[must_use]
    pub const fn capital(&self) -> f64 {
        self.capital
    }

    /// Returns other forecast payments.
    #[must_use]
    pub const fn other(&self) -> f64 {
        self.other
    }

    /// Returns the sum of the three payment categories.
    #[must_use]
    pub fn total(&self) -> f64 {
        self.interest + self.capital + self.other
    }
}

/// Compensated payment-category totals for one date and currency.
struct CashflowSums {
    currency: Currency,
    interest: CompensatedSum,
    capital: CompensatedSum,
    other: CompensatedSum,
}

/// Incrementally combines numeric results using an injected cashflow strategy.
///
/// Use [`MakePortfolioAccumulator`] for stepwise construction.
pub struct PortfolioAccumulator<A = GrossCashflowAggregator> {
    requests: Vec<Request>,
    unavailable: HashSet<Request>,
    evaluation_date: Option<Date>,
    value: CompensatedSum,
    accrued_amount: CompensatedSum,
    sensitivities: BTreeMap<String, CompensatedSum>,
    cashflows: A,
}

impl<A: CashflowAggregator> PortfolioAccumulator<A> {
    /// Creates an empty accumulator with the requested measures and cashflow strategy.
    ///
    /// Unsupported requests and duplicates are removed, preserving request order.
    #[must_use]
    pub fn new(requests: &[Request], cashflow_aggregator: A) -> Self {
        let mut unique = Vec::new();
        for request in requests {
            if matches!(
                request,
                Request::Value
                    | Request::Sensitivities
                    | Request::Cashflows(_)
                    | Request::AccruedAmount(_, _)
            ) && !unique.contains(request)
            {
                unique.push(*request);
            }
        }
        Self {
            requests: unique,
            unavailable: HashSet::new(),
            evaluation_date: None,
            value: CompensatedSum::default(),
            accrued_amount: CompensatedSum::default(),
            sensitivities: BTreeMap::new(),
            cashflows: cashflow_aggregator,
        }
    }

    /// Returns supported, deduplicated aggregate requests in their original order.
    #[must_use]
    pub fn requests(&self) -> &[Request] {
        &self.requests
    }

    /// Adds one completed trade result.
    ///
    /// # Errors
    /// Rejects inconsistent dates and nonfinite values.
    /// Discard the accumulator after an error; no partial result should be published.
    pub fn accumulate_trade_result(&mut self, result: &EvaluationResults) -> Result<()> {
        if self
            .evaluation_date
            .is_some_and(|date| date != result.evaluation_date())
        {
            return Err(QSError::InvalidValueErr(
                "Portfolio members have different evaluation dates".into(),
            ));
        }
        self.evaluation_date = Some(result.evaluation_date());
        for request in &self.requests {
            if self.unavailable.contains(request) {
                continue;
            }
            match request {
                Request::Value => {
                    let Some(value) = result.price() else {
                        self.unavailable.insert(*request);
                        continue;
                    };
                    self.value.add(value)?;
                }
                Request::AccruedAmount(_, _) => {
                    let Some(value) = result.accrued_amount() else {
                        self.unavailable.insert(*request);
                        continue;
                    };
                    self.accrued_amount.add(value)?;
                }
                Request::Sensitivities => {
                    let Some(risk) = result.sensitivities() else {
                        self.unavailable.insert(*request);
                        continue;
                    };
                    if risk.instrument_keys().len() != risk.exposure().len() {
                        return Err(QSError::InvalidValueErr(
                            "Mismatched sensitivity keys and values".into(),
                        ));
                    }
                    for (key, value) in risk.instrument_keys().iter().zip(risk.exposure()) {
                        self.sensitivities
                            .entry(key.clone())
                            .or_default()
                            .add(*value)?;
                    }
                }
                Request::Cashflows(_) => {
                    let Some(flows) = result.cashflows() else {
                        self.unavailable.insert(*request);
                        continue;
                    };
                    self.cashflows.accumulate_cashflows(flows)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Completes the portfolio result, omitting measures unavailable for any member.
    ///
    /// # Errors
    /// Rejects an empty accumulator or failure of the injected cashflow strategy.
    pub fn into_evaluation_results(self, identifier: String) -> Result<EvaluationResults> {
        Request::validate(&self.requests)?;
        let date = self
            .evaluation_date
            .ok_or_else(|| QSError::ValueNotSetErr("Portfolio evaluation date".into()))?;
        let mut result = EvaluationResults::new(date, identifier);
        if self.requests.contains(&Request::Value) && !self.unavailable.contains(&Request::Value) {
            result = result.with_price(self.value.total());
        }
        if self
            .requests
            .iter()
            .any(|r| matches!(r, Request::AccruedAmount(_, _)) && !self.unavailable.contains(r))
        {
            result = result.with_accrued_amount(self.accrued_amount.total());
        }
        if self.requests.contains(&Request::Sensitivities)
            && !self.unavailable.contains(&Request::Sensitivities)
        {
            let (keys, values): (Vec<_>, Vec<_>) = self
                .sensitivities
                .into_iter()
                .map(|(key, sum)| (key, sum.total()))
                .unzip();
            result = result.with_sensitivities(
                SensitivityMap::default()
                    .with_instrument_keys(&keys)
                    .with_exposure(&values),
            );
        }
        if self
            .requests
            .iter()
            .any(|r| matches!(r, Request::Cashflows(_)) && !self.unavailable.contains(r))
        {
            result = result.with_cashflows(self.cashflows.into_cashflows_table()?);
        }
        Ok(result)
    }
}

/// Groups a cashflow table into signed interest, capital and other payments.
///
/// # Errors
/// Rejects nonfinite amounts or aggregation overflow.
pub fn summarize_cashflows(flows: &CashflowsTable) -> Result<Vec<PortfolioCashflowForecast>> {
    let mut rows = BTreeMap::new();
    add_cashflows(&mut rows, flows)?;
    Ok(rows
        .into_iter()
        .map(|((date, _), sums)| PortfolioCashflowForecast {
            payment_date: date,
            currency: sums.currency,
            interest: sums.interest.total(),
            capital: sums.capital.total(),
            other: sums.other.total(),
        })
        .collect())
}

/// Accumulates signed payments by date, original currency and payment category.
fn add_cashflows(
    rows: &mut BTreeMap<(Date, String), CashflowSums>,
    flows: &CashflowsTable,
) -> Result<()> {
    for flow in flows.rows() {
        let currency = flow.currency();
        let sums = rows
            .entry((flow.payment_date(), currency.to_string()))
            .or_insert_with(|| CashflowSums {
                currency,
                interest: CompensatedSum::default(),
                capital: CompensatedSum::default(),
                other: CompensatedSum::default(),
            });
        let sum = match flow.kind() {
            CashflowKind::FixedRateCoupon
            | CashflowKind::FloatingRateCoupon
            | CashflowKind::OptionEmbeddedCoupon => &mut sums.interest,
            CashflowKind::Redemption | CashflowKind::Disbursement => &mut sums.capital,
            CashflowKind::ConstantAmount => &mut sums.other,
        };
        sum.add(flow.amount())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::{
        MakePortfolioAccumulator, MarketDataProvider, MarketDataRequest, PortfolioPricer, Pricer,
        PricingContext,
    };

    struct FixturePricer<F>(F);

    impl<F> Pricer for FixturePricer<F>
    where
        F: Fn(usize, &usize, &[Request]) -> Result<EvaluationResults> + Send + Sync,
    {
        type Item = usize;
        type Policy = ();

        fn evaluate(
            &self,
            trade: &usize,
            requests: &[Request],
            _context: &impl MarketDataProvider,
        ) -> Result<EvaluationResults> {
            (self.0)(*trade, trade, requests)
        }
        fn market_data_request(&self, _trade: &usize) -> Option<MarketDataRequest> {
            None
        }
        fn set_discount_policy(&mut self, _policy: Box<()>) {}
        fn discount_policy(&self) -> Option<&()> {
            None
        }
    }

    /// Evaluates numeric fixtures through the standard portfolio pricer.
    fn evaluate(
        portfolio: &Portfolio<usize>,
        requests: &[Request],
        member: impl Fn(usize, &usize, &[Request]) -> Result<EvaluationResults> + Send + Sync,
    ) -> Result<EvaluationResults> {
        PortfolioPricer::new(FixturePricer(member)).evaluate(
            portfolio,
            requests,
            &PricingContext::new(),
        )
    }

    /// Builds a completed trade result with signed mixed-currency payments and repeated risk labels.
    fn result(index: usize) -> EvaluationResults {
        let date = Date::new(2026, 1, 15);
        let mut flows = CashflowsTable::new();
        for (kind, amount) in [
            (CashflowKind::FixedRateCoupon, 10.0),
            (CashflowKind::FloatingRateCoupon, -4.0),
            (CashflowKind::Redemption, 100.0),
            (CashflowKind::Disbursement, -20.0),
            (CashflowKind::Redemption, 2.0),
        ] {
            flows.add_cashflow(date, kind, amount, None, 0.0, Currency::USD, None, None, 0);
        }
        flows.add_cashflow(
            date,
            CashflowKind::FixedRateCoupon,
            7.0,
            None,
            0.0,
            Currency::EUR,
            None,
            None,
            0,
        );
        EvaluationResults::new(date, index.to_string())
            .with_price(12.0)
            .with_cashflows(flows)
            .with_sensitivities(
                SensitivityMap::default()
                    .with_instrument_keys(&["SOFR_1Y".into(), "SOFR_1Y".into(), "SOFR_2Y".into()])
                    .with_exposure(&[2.0, -0.5, -1.0]),
            )
    }

    #[test]
    fn compresses_results_and_separates_interest_capital_and_currencies() -> Result<()> {
        let portfolio = Portfolio::new("TEST-PORTFOLIO".into(), vec![1, 1, 2])?;
        let results = evaluate(
            &portfolio,
            &[
                Request::Value,
                Request::Cashflows(true),
                Request::Sensitivities,
                Request::Value,
            ],
            |index, _, requests| {
                assert_eq!(requests.len(), 3);
                Ok(result(index))
            },
        )?;
        assert_eq!(results.price(), Some(36.0));
        assert_eq!(
            results.sensitivities().map(SensitivityMap::instrument_keys),
            Some(["SOFR_1Y".into(), "SOFR_2Y".into()].as_slice())
        );
        assert_eq!(
            results.sensitivities().map(SensitivityMap::exposure),
            Some([4.5, -3.0].as_slice())
        );
        let rows = summarize_cashflows(
            results
                .cashflows()
                .ok_or_else(|| QSError::ValueNotSetErr("flows".into()))?,
        )?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].currency, Currency::EUR);
        assert_eq!(rows[0].interest, 21.0);
        assert_eq!(rows[0].capital, 0.0);
        assert_eq!(rows[1].interest, 18.0);
        assert_eq!(rows[1].capital, 246.0);
        assert_eq!(rows[1].other, 0.0);
        assert_eq!(rows[1].total(), 264.0);
        Ok(())
    }

    #[test]
    fn unsupported_and_missing_measures_remain_absent_without_errors_or_partial_totals(
    ) -> Result<()> {
        let portfolio = Portfolio::new("TEST-PORTFOLIO".into(), vec![0, 1])?;
        let results = evaluate(
            &portfolio,
            &[Request::FairRate(0), Request::YieldToMaturity],
            |index, _, requests| {
                assert_eq!(requests, []);
                Ok(result(index))
            },
        )?;
        assert!(
            results.price().is_none() && results.fair_rate().is_none() && results.ytm().is_none()
        );
        let results = evaluate(
            &portfolio,
            &[
                Request::Value,
                Request::Cashflows(true),
                Request::Sensitivities,
            ],
            |index, _, _| {
                Ok(if index == 0 {
                    result(index)
                } else {
                    EvaluationResults::new(Date::new(2026, 1, 15), "missing".into())
                })
            },
        )?;
        assert!(
            results.price().is_none()
                && results.cashflows().is_none()
                && results.sensitivities().is_none()
        );
        Ok(())
    }

    #[test]
    fn rejects_inconsistent_dates_and_nonfinite_values() -> Result<()> {
        let portfolio = Portfolio::new("TEST-PORTFOLIO".into(), vec![0, 1])?;
        assert!(
            evaluate(&portfolio, &[Request::Cashflows(true)], |index, _, _| Ok(
                result(index).with_evaluation_date(Date::new(
                    2026,
                    1,
                    if index == 0 { 15 } else { 16 }
                ))
            ))
            .is_err()
        );
        assert!(
            evaluate(&portfolio, &[Request::Value], |index, _, _| Ok(result(
                index
            )
            .with_price(f64::NAN)))
            .is_err()
        );
        assert!(Portfolio::<()>::new("TEST-PORTFOLIO".into(), vec![]).is_err());
        Ok(())
    }

    #[test]
    fn compensated_sums_preserve_small_exposures_after_large_offsets() -> Result<()> {
        let portfolio = Portfolio::new("TEST-PORTFOLIO".into(), vec![0, 1, 2])?;
        let result = evaluate(&portfolio, &[Request::Value], |_, value, _| {
            Ok(result(0).with_price([1e16, 1.0, -1e16][*value]))
        })?;
        assert_eq!(result.price(), Some(1.0));
        Ok(())
    }
    #[test]
    fn builder_injects_net_aggregation_and_rejects_empty_results() -> Result<()> {
        use crate::prelude::NetCashflowAggregator;
        assert!(matches!(
            MakePortfolioAccumulator::default().build(),
            Err(QSError::ValueNotSetErr(_))
        ));
        assert!(MakePortfolioAccumulator::default()
            .with_requests(&[Request::Value])
            .build()?
            .into_evaluation_results("TEST-PORTFOLIO".into())
            .is_err());
        let mut accumulator = MakePortfolioAccumulator::default()
            .with_requests(&[
                Request::Value,
                Request::Cashflows(true),
                Request::Value,
                Request::FairRate(0),
            ])
            .with_cashflow_aggregator(NetCashflowAggregator::default())
            .build()?;
        assert_eq!(
            accumulator.requests,
            vec![Request::Value, Request::Cashflows(true)]
        );
        accumulator.accumulate_trade_result(&result(0))?;
        let result = accumulator.into_evaluation_results("TEST-PORTFOLIO".into())?;
        let flows = result
            .cashflows()
            .ok_or_else(|| QSError::ValueNotSetErr("net cashflows".into()))?;
        assert_eq!(result.price(), Some(12.0));
        assert!(flows.cashflow_types().contains(&CashflowKind::Redemption));
        assert!(flows.cashflow_types().contains(&CashflowKind::Disbursement));
        Ok(())
    }

    #[test]
    fn injected_strategy_errors_propagate_with_member_context() -> Result<()> {
        /// A custom strategy that fails when consuming a table.
        struct RejectCashflows;
        impl CashflowAggregator for RejectCashflows {
            /// Rejects incoming cashflows to exercise portfolio aggregation error propagation.
            fn accumulate_cashflows(&mut self, _: &CashflowsTable) -> Result<()> {
                Err(QSError::InvalidValueErr("custom cashflow strategy".into()))
            }
            /// Returns an empty cashflow table for the deliberately rejecting test strategy.
            fn into_cashflows_table(self) -> Result<CashflowsTable> {
                Ok(CashflowsTable::new())
            }
        }
        let pricer = PortfolioPricer::new(FixturePricer(|index, _: &usize, _: &[Request]| {
            Ok(result(index))
        }))
        .with_cashflow_aggregator_factory(|| RejectCashflows);
        let error = pricer
            .evaluate(
                &Portfolio::new("TEST-PORTFOLIO".into(), vec![0])?,
                &[Request::Cashflows(true)],
                &PricingContext::new(),
            )
            .err()
            .ok_or_else(|| QSError::ValueNotSetErr("strategy error".into()))?;
        let message = error.to_string();
        assert!(message.contains("custom cashflow strategy"));
        assert!(message.contains("aggregating portfolio member 1"));
        Ok(())
    }
    #[test]
    fn portfolio_filters_unsupported_scalar_targets_before_validation() -> Result<()> {
        let accumulator = MakePortfolioAccumulator::default()
            .with_requests(&[Request::Value, Request::FairRate(0), Request::FairRate(1)])
            .build()?;
        assert_eq!(accumulator.requests(), &[Request::Value]);
        Ok(())
    }

    #[test]
    fn aggregates_accrued_amount_and_propagates_missing_members() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 2, 1);
        let requests = [Request::AccruedAmount(start, end)];
        let mut accumulator = MakePortfolioAccumulator::default()
            .with_requests(&requests)
            .build()?;
        accumulator.accumulate_trade_result(&result(0).with_accrued_amount(12.0))?;
        accumulator.accumulate_trade_result(&result(1).with_accrued_amount(-4.0))?;
        let result = accumulator.into_evaluation_results("INTEREST".into())?;
        assert_eq!(result.accrued_amount(), Some(8.0));
        assert!(result.price().is_none());
        let mut accumulator = MakePortfolioAccumulator::default()
            .with_requests(&requests)
            .build()?;
        accumulator.accumulate_trade_result(&result)?;
        accumulator.accumulate_trade_result(&EvaluationResults::new(
            result.evaluation_date(),
            "MISSING".into(),
        ))?;
        assert!(accumulator
            .into_evaluation_results("PARTIAL".into())?
            .accrued_amount()
            .is_none());
        Ok(())
    }
}
