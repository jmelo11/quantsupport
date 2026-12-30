use std::any::{Any, TypeId};
use std::collections::HashMap;

use crate::utils::errors::QSError;
use crate::{
    core::{
        cashflowaggregation::GrossCashflowAggregator, evaluationresults::EvaluationResults,
        marketdatahandling::marketdata::MarketDataProvider, portfolio::Portfolio,
        pricer::ErasedPricer, request::Request,
    },
    utils::errors::Result,
};

/// Dispatches pricing requests to registered [`ErasedPricer`] implementations.
#[derive(Default)]
pub struct Evaluator {
    pricers: HashMap<TypeId, Box<dyn ErasedPricer>>,
}

impl Evaluator {
    /// Creates a dispatcher keyed by each accepted position's [`TypeId`].
    ///
    /// Register the position type, not the instrument or pricer type.
    /// Models and market inputs are supplied separately through the provider.
    #[must_use]
    pub fn new(pricers: HashMap<TypeId, Box<dyn ErasedPricer>>) -> Self {
        Self { pricers }
    }

    /// Dispatch a signed trade or mixed portfolio to the registered pricers.
    ///
    /// A registered portfolio pricer takes precedence. Otherwise a
    /// [`Portfolio::mixed`] is valued one native transaction at a time,
    /// using the same aggregation rules as a typed portfolio. Register
    /// each product's pricer for its original Rust trade type.
    ///
    /// # Errors
    /// Returns an error if no pricer is registered for the trade type or if evaluation fails.
    pub fn evaluate(
        &self,
        trade: &dyn Any,
        requests: &[Request],
        context: &dyn MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let trade_type_id = trade.type_id();
        let registered_pricer = self.pricers.get(&trade_type_id).or_else(|| {
            self.pricers
                .values()
                .find(|pricer| pricer.accepts_trade(trade))
        });
        if let Some(pricer) = registered_pricer {
            return pricer.evaluate_erased(trade, requests, context);
        }
        if let Some(portfolio) = trade.downcast_ref::<Portfolio>() {
            return portfolio.evaluate_members(
                context.evaluation_date(),
                requests,
                GrossCashflowAggregator::default(),
                |member, member_requests| self.evaluate(member.as_ref(), member_requests, context),
            );
        }
        Err(QSError::NotFoundErr(format!(
            "No pricer registered for trade type: {trade_type_id:?}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;
    use std::collections::HashMap;

    use super::Evaluator;
    use crate::{
        core::{
            evaluationresults::EvaluationResults,
            marketdatahandling::marketdata::{MarketDataProvider, MarketDataRequest},
            pricer::{ErasedPricer, Pricer},
            pricingcontext::PricingContext,
            request::Request,
        },
        utils::errors::Result,
    };

    struct DummyTrade;
    struct UnregisteredTrade;

    struct DummyPricer;

    impl Pricer for DummyPricer {
        type Item = DummyTrade;
        type Policy = ();

        fn evaluate(
            &self,
            _trade: &DummyTrade,
            _requests: &[Request],
            ctx: &impl MarketDataProvider,
        ) -> Result<EvaluationResults> {
            Ok(EvaluationResults::new(ctx.evaluation_date(), "dummy".to_string()).with_price(42.0))
        }

        fn market_data_request(&self, _trade: &DummyTrade) -> Option<MarketDataRequest> {
            None
        }

        fn set_discount_policy(&mut self, _policy: Box<Self::Policy>) {}

        fn discount_policy(&self) -> Option<&Self::Policy> {
            None
        }
    }

    #[test]
    fn unsupported_request_parameters_are_left_to_the_registered_pricer() -> Result<()> {
        use crate::time::date::Date;
        let mut pricers: HashMap<TypeId, Box<dyn ErasedPricer>> = HashMap::new();
        pricers.insert(TypeId::of::<DummyTrade>(), Box::new(DummyPricer));
        let result = Evaluator::new(pricers).evaluate(
            &DummyTrade,
            &[
                Request::FairRate(0),
                Request::FairRate(1),
                Request::AccruedAmount(Date::new(2026, 4, 1), Date::new(2026, 3, 1)),
            ],
            &PricingContext::new(),
        )?;
        assert!(result.accrued_amount().is_none() && result.fair_rate().is_none());
        Ok(())
    }

    #[test]
    fn dispatches_to_registered_pricer_by_trade_type() -> Result<()> {
        let mut pricers: HashMap<TypeId, Box<dyn ErasedPricer>> = HashMap::new();
        pricers.insert(TypeId::of::<DummyTrade>(), Box::new(DummyPricer));
        let evaluator = Evaluator::new(pricers);

        let ctx = PricingContext::new();
        let results = evaluator.evaluate(&DummyTrade, &[Request::Value], &ctx)?;
        assert_eq!(results.price(), Some(42.0));
        Ok(())
    }

    #[test]
    fn unregistered_trade_type_is_an_error() {
        let evaluator = Evaluator::new(HashMap::new());
        let ctx = PricingContext::new();
        let result = evaluator.evaluate(&UnregisteredTrade, &[Request::Value], &ctx);
        assert!(
            result.is_err(),
            "expected error for unregistered trade type"
        );
    }

    #[test]
    fn mismatched_registration_surfaces_downcast_error() {
        // Register the pricer under the wrong trade type id: dispatch succeeds
        // but the blanket ErasedPricer downcast must fail with a clear error.
        let mut pricers: HashMap<TypeId, Box<dyn ErasedPricer>> = HashMap::new();
        pricers.insert(TypeId::of::<UnregisteredTrade>(), Box::new(DummyPricer));
        let evaluator = Evaluator::new(pricers);

        let ctx = PricingContext::new();
        let result = evaluator.evaluate(&UnregisteredTrade, &[Request::Value], &ctx);
        let Err(err) = result else {
            panic!("expected downcast failure");
        };
        assert!(
            err.to_string().contains("DummyTrade"),
            "error should name the expected trade type, got: {err}"
        );
    }
}

#[cfg(test)]
mod resolution_tests {
    use crate::{
        core::makeinstrument::test_support::{loan, market, reference},
        prelude::*,
    };

    #[test]
    fn mixed_portfolio_dispatches_each_original_trade_and_preserves_repeated_positions(
    ) -> Result<()> {
        use crate::core::{evaluator::Evaluator, pricer::ErasedPricer};
        use std::{any::TypeId, collections::HashMap, sync::Arc};

        let mut loan_pricer = LoanPricer::default();
        loan_pricer.set_discount_policy(Box::new(
            FixedIncomeDiscountPolicy::new(false)
                .with_discount_curve_index(Currency::EUR, MarketIndex::ESTR),
        ));
        let mut deposit_pricer = DiscountedCashflowPricer::<
            FixedRateDeposit<Recorded>,
            FixedRateDepositTrade<Recorded>,
        >::new();
        deposit_pricer.set_discount_policy(Box::new(FixedIncomeDiscountPolicy::new(true)));
        let mut registrations: HashMap<TypeId, Box<dyn ErasedPricer>> = HashMap::new();
        registrations.insert(TypeId::of::<LoanTrade<Recorded>>(), Box::new(loan_pricer));
        registrations.insert(
            TypeId::of::<FixedRateDepositTrade<Recorded>>(),
            Box::new(deposit_pricer),
        );
        let evaluator = Evaluator::new(registrations);
        let valuation_date = reference();
        let pricing_context = market(valuation_date, 0.02, FixingStore::default());
        let signed_loan = LoanTrade::new(
            loan()?.build_using(&pricing_context)?,
            valuation_date,
            Side::LongReceive,
        );
        let deposit = MakeFixedRateDeposit::<Recorded>::default()
            .with_identifier("Deposit".into())
            .with_start_date(valuation_date)
            .with_maturity_date(valuation_date + 180)
            .with_notional(40_000.0)
            .with_rate(0.04)
            .with_side(Side::ShortPay)
            .with_currency(Currency::EUR)
            .with_discount_index(Some(MarketIndex::ESTR))
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Simple,
                Frequency::Annual,
            ))
            .build()?;
        let signed_deposit =
            FixedRateDepositTrade::new(deposit, valuation_date, 40_000.0, Side::ShortPay);
        let price = |trade: &dyn std::any::Any| -> Result<f64> {
            evaluator
                .evaluate(trade, &[Request::Value], &pricing_context)?
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("Missing trade price".into()))
        };
        let repeated_loan_value = 2.0 * price(&signed_loan)?;
        let expected_value = repeated_loan_value + price(&signed_deposit)?;
        let mut portfolio = Portfolio::new("Bank".into(), vec![signed_loan])?.into_mixed();
        portfolio.add_trade(Arc::new(signed_deposit));
        portfolio.add_trade(Arc::clone(&portfolio.trades()[0]));
        let snapshot = portfolio.clone().into_mixed();
        assert!(Arc::ptr_eq(&portfolio.trades()[0], &snapshot.trades()[2]));
        assert!(snapshot.trades()[0].is::<LoanTrade<Recorded>>());
        assert!(snapshot.trades()[1].is::<FixedRateDepositTrade<Recorded>>());
        assert!((price(&snapshot)? - expected_value).abs() < 1e-9);
        portfolio.add_trade(Arc::new("unsupported"));
        assert!(
            price(&portfolio).is_err_and(|error| error.to_string().contains("portfolio member 4"))
        );
        Ok(())
    }

    #[test]
    fn explicitly_built_trade_is_valued_without_rebuilding_contract_terms() -> Result<()> {
        use crate::core::{evaluator::Evaluator, pricer::ErasedPricer};
        use std::{any::TypeId, collections::HashMap};
        let mut pricer = LoanPricer::default();
        pricer.set_discount_policy(Box::new(
            FixedIncomeDiscountPolicy::new(false)
                .with_discount_curve_index(Currency::EUR, MarketIndex::ESTR),
        ));
        let mut registrations: HashMap<TypeId, Box<dyn ErasedPricer>> = HashMap::new();
        registrations.insert(TypeId::of::<LoanTrade<Recorded>>(), Box::new(pricer));
        let evaluator = Evaluator::new(registrations);
        let low = market(reference(), 0.02, FixingStore::default());
        let high = market(reference(), 0.08, FixingStore::default());
        let concrete = LoanTrade::new(loan()?.build_using(&low)?, reference(), Side::LongReceive);
        let principal = concrete.instrument().notional();
        let first = evaluator.evaluate(&concrete, &[Request::Value], &low)?;
        let changed = evaluator.evaluate(&concrete, &[Request::Value], &high)?;
        let repeated = evaluator.evaluate(&concrete, &[Request::Value], &low)?;
        assert_ne!(first.price(), changed.price());
        assert_eq!(first.price(), repeated.price());
        assert_eq!(concrete.instrument().notional(), principal);
        Ok(())
    }
}
