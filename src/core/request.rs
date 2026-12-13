use crate::{
    ad::{scalar::Scalar, Recorded},
    core::{
        cashflowaggregation::CouponDetails,
        collateral::Discountable,
        evaluationresults::{CashflowKind, CashflowsTable, SensitivityMap},
        marketdatahandling::marketdata::MarketData,
    },
    instruments::cashflows::{
        cashflow::Cashflow,
        cashflowtype::CashflowType,
        coupons::{LinearCoupon, NonLinearCoupon},
        leg::Leg,
    },
    math::compensatedsum::CompensatedSum,
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// A requested instrument result.
///
/// Each variant selects an output measure, not a market-data dependency.
/// Availability is specific to the pricer. Unsupported variants leave the
/// corresponding [`EvaluationResults`](crate::core::evaluationresults::EvaluationResults)
/// field absent; requesting a variant does not guarantee support.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(clippy::upper_case_acronyms)]
pub enum Request {
    /// Monetary present value in the pricer's currency and normalization.
    Value,
    /// Exposure cubes and collateralized netting-set adjustments.
    XVA,
    /// Decimal annual yield under the position's yield convention.
    YieldToMaturity,
    /// Modified duration with respect to the position's decimal yield.
    ModifiedDuration,
    /// Continuously compounded zero-volatility spread over the discount curve.
    ZSpread,
    /// Option-adjusted spread produced by an issuer-call bond model.
    OAS,
    /// Raw first-order derivatives keyed by market input. For a netting portfolio,
    /// these are the derivatives of its combined valuation adjustments.
    Sensitivities,
    /// Signed, undiscounted cashflows. `true` selects payments strictly after
    /// evaluation; `false` includes the complete schedule from origination.
    Cashflows(bool),
    /// Breakeven quote for the zero-based contractual target.
    ///
    /// For swaps the target selects a leg (fixed coupon or floating spread).
    /// For loans it selects a contiguous coupon/spread segment. Earlier loan
    /// segments are solved first, repaying remaining capital at each prefix end.
    /// Products with a single quote accept only target zero.
    FairRate(usize),
    /// Signed, undiscounted coupon interest earned in `[start, end)`.
    ///
    /// Coupon periods clip the requested window; principal is excluded. Resolved
    /// fixings and projected expected notionals come from the selected pricer.
    /// Monetary amounts use the context base currency when one is configured.
    /// Loan forecasts require start at or after the evaluation date.
    /// The pricer can reuse an existing cashflow projection or compute accrual
    /// independently; the completed amount is stored in the evaluation result.
    AccruedAmount(Date, Date),
}

impl Request {
    /// Validates parameters of the requests supported by a selected pricer.
    ///
    /// The caller filters unsupported measures before invoking this check.
    ///
    /// # Errors
    /// Rejects reversed accrual dates or multiple fair-rate/accrual requests;
    /// evaluate each target or window separately.
    pub fn validate(requests: &[Self]) -> Result<()> {
        if requests
            .iter()
            .filter(|request| matches!(request, Self::FairRate(_)))
            .count()
            > 1
        {
            return Err(QSError::InvalidValueErr(
                "Request one fair-rate target per evaluation".into(),
            ));
        }
        if requests
            .iter()
            .filter(|r| matches!(r, Self::AccruedAmount(_, _)))
            .count()
            > 1
        {
            return Err(QSError::InvalidValueErr(
                "Request one accrual window per evaluation".into(),
            ));
        }
        if requests.contains(&Self::Cashflows(true)) && requests.contains(&Self::Cashflows(false)) {
            return Err(QSError::InvalidValueErr(
                "Request one cashflow reporting window per evaluation".into(),
            ));
        }
        for request in requests {
            if let Self::AccruedAmount(start, end) = request {
                if end < start {
                    return Err(QSError::InvalidValueErr(
                        "Accrual end must not precede start".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Returns the rank of the request, which can be used for ordering or prioritization.
    #[must_use]
    pub const fn rank(&self) -> u8 {
        match self {
            Self::Value => 0,
            Self::Sensitivities => 1,
            Self::YieldToMaturity => 2,
            Self::ModifiedDuration => 3,
            Self::ZSpread => 4,
            Self::OAS => 5,
            Self::Cashflows(_) => 6,
            Self::FairRate(_) => 7,
            Self::AccruedAmount(_, _) => 8,
            Self::XVA => 9,
        }
    }
}

/// The [`HandleValue`] trait defines a method for handling price-related operations.
pub trait HandleValue<T, S> {
    /// Handles price-related operations and returns a floating-point result.
    ///
    /// ## Errors
    /// Returns an error if the evaluation fails.
    fn handle_value(&self, trade: &T, state: &mut S) -> Result<f64>;
}

/// The [`HandleYieldToMaturity`] trait defines a method for handling yield-related operations.
pub trait HandleYieldToMaturity<T, S> {
    /// Handles yield-related operations and returns a floating-point result.
    ///
    /// ## Errors
    /// Returns an error if the evaluation fails.
    fn handle_yield_to_maturity(&self, trade: &T, state: &mut S) -> Result<f64>;
}

/// The [`HandleModifiedDuration`] trait defines a method for handling modified duration operations.
pub trait HandleModifiedDuration<T, S> {
    /// Handles modified duration operations and returns a floating-point result.
    ///
    /// ## Errors
    /// Returns an error if the evaluation fails.
    fn handle_modified_duration(&self, trade: &T, state: &mut S) -> Result<f64>;
}

/// The [`HandleSensitivities`] trait defines a method for handling sensitivities-related operations.
pub trait HandleSensitivities<T, S> {
    /// Handles sensitivities-related operations and returns a sensitivy map result.
    ///
    /// ## Errors
    /// Returns an error if the evaluation fails.
    fn handle_sensitivities(&self, trade: &T, state: &mut S) -> Result<SensitivityMap>;
}

/// Computes undiscounted coupon accrual using plain numeric observations.
pub trait HandleAccruedAmount<T, S> {
    /// Returns signed earned coupon interest in the requested window.
    ///
    /// # Errors
    /// Rejects reversed dates, unresolved in-window fixings, unsupported partial
    /// overnight accrual, nonfinite amounts and ambiguous currency aggregation.
    fn handle_accrued_amount(
        &self,
        trade: &T,
        state: &mut S,
        start: Date,
        end: Date,
    ) -> Result<f64>;
}

/// Sums resolved numeric coupons, applying leg direction and spot conversion once.
///
/// # Errors
/// Rejects invalid windows, unresolved coupons, nonfinite amounts or missing FX.
pub fn accrued_amount(
    legs: &[Leg<f64>],
    market_data: Option<&MarketData>,
    start: Date,
    end: Date,
) -> Result<f64> {
    Request::validate(&[Request::AccruedAmount(start, end)])?;
    let base = market_data.and_then(MarketData::base_currency);
    let mut currency = None;
    let mut total = CompensatedSum::default();
    for leg in legs {
        let mut interest = CompensatedSum::default();
        for cashflow in leg.cashflows() {
            let amount = match cashflow {
                CashflowType::FixedRateCoupon(c) => c.accrued_amount(start, end)?,
                CashflowType::FloatingRateCoupon(c) => c.accrued_amount(start, end)?,
                CashflowType::OptionEmbeddedCoupon(c) => c.accrued_amount(start, end)?,
                _ => continue,
            };
            interest.add(amount)?;
        }
        let amount = interest.total() * leg.side().sign();
        if amount == 0.0 {
            continue;
        }
        let fx = if let Some(target) = base.filter(|target| *target != leg.currency()) {
            market_data
                .and_then(MarketData::fx_store)
                .ok_or_else(|| QSError::NotFoundErr("FxStore not available".into()))?
                .get_fx_rate(leg.currency(), target)?
                .value()
        } else {
            if base.is_none() && currency.is_some_and(|value| value != leg.currency()) {
                return Err(QSError::InvalidValueErr(
                    "Set a base currency to aggregate cross-currency accrual".into(),
                ));
            }
            1.0
        };
        currency = Some(leg.currency());
        total.add(amount * fx)?;
    }
    Ok(total.total())
}

/// The [`HandleFairRate`] trait defines a method for computing the fair (par / breakeven) rate
/// of an instrument — for example, the fixed coupon rate that makes a swap's NPV equal to zero.
pub trait HandleFairRate<T, S> {
    /// Computes the fair rate and returns a floating-point result.
    ///
    /// ## Errors
    /// Returns an error if the evaluation fails.
    fn handle_fair_rate(&self, trade: &T, state: &mut S, target: usize) -> Result<f64>;
}

/// The [`LegsProvider`] trait defines a method for providing the cashflows of an instrument.
pub trait LegsProvider<T>
where
    T: Scalar,
{
    /// Provides the cashflows of the instrument.
    fn legs(&self) -> &[Leg<T>];
}

/// Default cashflow reporting from resolved legs supplied by pricing state.
///
/// `T` is the position and `S` supplies its legs. Floating fixings must already
/// have been resolved by the pricer. Each row gives the holder's contractual
/// payment side and signed, undiscounted amount in leg and cashflow order.
/// Disbursements use the opposite side to repayments. Positive reported amounts
/// are receipts and negative amounts are payments.
pub trait HandleCashflows<T, S>
where
    S: LegsProvider<Recorded>,
{
    /// Returns parallel cashflow columns with signed amounts in each leg's currency.
    ///
    /// ## Errors
    /// Returns an error if the evaluation fails.
    ///
    /// # Panics
    /// Panics for [`CashflowType::OptionEmbeddedCashflow`], which the default
    /// reporting implementation does not support.
    #[allow(clippy::too_many_lines)]
    fn handle_cashflows(&self, _trade: &T, state: &mut S) -> Result<CashflowsTable> {
        let mut cashflows_table = CashflowsTable::new();

        for (leg_index, leg) in state.legs().iter().enumerate() {
            let currency = leg.currency();
            for cashflow in leg.cashflows() {
                let side = cashflow.payment_side(leg.side());
                match cashflow {
                    CashflowType::FixedRateCoupon(coupon) => {
                        let amount = coupon.amount()?.value();
                        let payment_date = coupon.payment_date();
                        let accrual_start = coupon.accrual_start_date();
                        let accrual_end = coupon.accrual_end_date();
                        let accrual_period = coupon
                            .rate()
                            .day_counter()
                            .year_fraction(accrual_start, accrual_end);

                        cashflows_table.add_cashflow(
                            payment_date,
                            CashflowKind::FixedRateCoupon,
                            side,
                            amount,
                            None,
                            accrual_period,
                            currency,
                            None,
                            None,
                            leg_index,
                        );
                        cashflows_table.set_last_coupon_details(
                            CouponDetails::new(
                                accrual_start,
                                accrual_end,
                                coupon.notional(),
                                coupon.rate().day_counter(),
                            )
                            .with_fixed_rate(coupon.rate().rate().value()),
                        );
                    }
                    CashflowType::FloatingRateCoupon(coupon) => {
                        let amount = coupon.amount()?.value();
                        let payment_date = coupon.payment_date();
                        let accrual_start = coupon.accrual_start_date();
                        let accrual_end = coupon.accrual_end_date();
                        let accrual_period = coupon
                            .day_counter()
                            .year_fraction(accrual_start, accrual_end);
                        let fixing = coupon.fixing().map(|f| f.value());

                        cashflows_table.add_cashflow(
                            payment_date,
                            CashflowKind::FloatingRateCoupon,
                            side,
                            amount,
                            fixing,
                            accrual_period,
                            currency,
                            None,
                            None,
                            leg_index,
                        );
                        cashflows_table.set_last_coupon_details(
                            CouponDetails::new(
                                accrual_start,
                                accrual_end,
                                coupon.notional(),
                                coupon.day_counter(),
                            )
                            .with_floating_rate(
                                leg.forward_index()
                                    .unwrap_or_else(|| coupon.market_index())
                                    .clone(),
                                coupon.spread().value(),
                            )
                            .with_fixing_date(
                                coupon
                                    .overnight_conventions()
                                    .is_none()
                                    .then(|| coupon.fixing_date()),
                            )
                            .with_overnight_conventions(coupon.overnight_conventions().cloned()),
                        );
                    }
                    CashflowType::OptionEmbeddedCoupon(coupon) => {
                        let amount = coupon.amount()?.value();
                        let payment_date = coupon.payment_date();
                        let accrual_start = coupon.accrual_start_date();
                        let accrual_end = coupon.accrual_end_date();
                        let day_counter = coupon.day_counter()?;
                        let accrual_period = day_counter.year_fraction(accrual_start, accrual_end);
                        let fixing = coupon.fixing().map(|f| f.value());

                        cashflows_table.add_cashflow(
                            payment_date,
                            CashflowKind::OptionEmbeddedCoupon,
                            side,
                            amount,
                            fixing,
                            accrual_period,
                            currency,
                            None,
                            None,
                            leg_index,
                        );
                        cashflows_table.set_last_coupon_details(
                            CouponDetails::new(
                                accrual_start,
                                accrual_end,
                                coupon.notional(),
                                day_counter,
                            )
                            .with_floating_rate(
                                leg.forward_index()
                                    .unwrap_or_else(|| coupon.market_index())
                                    .clone(),
                                coupon.spread().value(),
                            )
                            .with_fixing_date(Some(coupon.fixing_date()))
                            .with_payoff(coupon.payoff_ops().clone()),
                        );
                    }
                    CashflowType::Redemption(cashflow) | CashflowType::ConstantAmount(cashflow) => {
                        let amount = cashflow.amount()?.value();
                        let payment_date = cashflow.payment_date();

                        cashflows_table.add_cashflow(
                            payment_date,
                            CashflowKind::Redemption,
                            side,
                            amount,
                            None,
                            0.0,
                            currency,
                            None,
                            None,
                            leg_index,
                        );
                    }
                    CashflowType::Disbursement(cashflow) => {
                        let amount = cashflow.amount()?.value();
                        let payment_date = cashflow.payment_date();

                        cashflows_table.add_cashflow(
                            payment_date,
                            CashflowKind::Disbursement,
                            side,
                            amount,
                            None,
                            0.0,
                            currency,
                            None,
                            None,
                            leg_index,
                        );
                    }
                    CashflowType::OptionEmbeddedCashflow(_) => {
                        unimplemented!(
                            "Cashflow type not supported in cashflows table generation yet"
                        );
                    }
                }
            }
        }

        Ok(cashflows_table)
    }
}

#[cfg(test)]
mod tests {
    use super::{accrued_amount, HandleCashflows, LegsProvider, Request};
    use crate::{
        ad::Recorded,
        core::{evaluationresults::CashflowKind, instrument::AssetClass, trade::Side},
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::cashflows::{
            cashflow::SimpleCashflow, cashflowtype::CashflowType, fixedratecoupon::FixedRateCoupon,
            floatingratecoupon::FloatingRateCoupon, leg::Leg,
            optionembeddedcoupon::OptionEmbeddedCoupon, payoffops::PayoffOps,
        },
        rates::interestrate::InterestRate,
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::Result,
    };

    /// Mock trade type for testing
    struct MockTrade;

    /// Mock state that implements LegsProvider for testing
    struct MockState {
        legs: Vec<Leg<Recorded>>,
    }

    impl LegsProvider<Recorded> for MockState {
        fn legs(&self) -> &[Leg<Recorded>] {
            &self.legs
        }
    }

    /// Mock handler that implements HandleCashflows trait
    struct MockHandler;

    impl HandleCashflows<MockTrade, MockState> for MockHandler {}

    fn create_test_rate() -> InterestRate<Recorded> {
        InterestRate::from_rate_definition(
            Recorded::new(0.05),
            crate::rates::interestrate::RateDefinition::new(
                DayCounter::Actual360,
                crate::rates::compounding::Compounding::Simple,
                Frequency::Annual,
            ),
        )
    }

    #[test]
    fn cashflow_amounts_follow_leg_direction_and_reverse_disbursements() -> Result<()> {
        let start = Date::new(2024, 1, 1);
        let end = Date::new(2024, 4, 1);
        let floating = FloatingRateCoupon::new(
            100_000.0,
            Recorded::new(0.01),
            MarketIndex::SOFR,
            start,
            end,
            end,
        );
        floating.set_fixing(Recorded::new(0.04));
        let negative_coupon = FloatingRateCoupon::new(
            100_000.0,
            Recorded::new(0.0),
            MarketIndex::SOFR,
            start,
            end,
            end,
        );
        negative_coupon.set_fixing(Recorded::new(-0.02));
        let cashflows = vec![
            CashflowType::FixedRateCoupon(FixedRateCoupon::new(
                100_000.0,
                Box::new(create_test_rate()),
                start,
                end,
                end,
            )),
            CashflowType::FloatingRateCoupon(floating),
            CashflowType::OptionEmbeddedCoupon(
                OptionEmbeddedCoupon::new(
                    100_000.0,
                    MarketIndex::SOFR,
                    Recorded::new(0.0),
                    start,
                    end,
                    end,
                    PayoffOps::Index,
                )
                .with_fixing(Recorded::new(0.05)),
            ),
            CashflowType::Redemption(SimpleCashflow::new(100_000.0, end)),
            CashflowType::Disbursement(SimpleCashflow::new(100_000.0, start)),
            CashflowType::ConstantAmount(SimpleCashflow::new(100_000.0, end)),
            CashflowType::FloatingRateCoupon(negative_coupon),
            CashflowType::ConstantAmount(SimpleCashflow::new(-25.0, end)),
            CashflowType::ConstantAmount(SimpleCashflow::new(0.0, end)),
        ];
        let accrual = DayCounter::Actual360.year_fraction(start, end);
        let interest = 100_000.0 * 0.05 * accrual;
        let expected_receipts = [
            interest,
            interest,
            interest,
            100_000.0,
            -100_000.0,
            100_000.0,
            -100_000.0 * 0.02 * accrual,
            -25.0,
            0.0,
        ];
        for side in [Side::LongReceive, Side::PayShort] {
            let leg = Leg::new(
                0,
                cashflows.clone(),
                Currency::USD,
                None,
                None,
                None,
                None,
                side,
                true,
                AssetClass::InterestRate,
                start,
                end,
            );
            let mut state = MockState { legs: vec![leg] };
            let table = MockHandler.handle_cashflows(&MockTrade, &mut state)?;
            assert_eq!(table.amounts().len(), expected_receipts.len());
            for (amount, receipt) in table.amounts().iter().zip(expected_receipts) {
                assert!((amount - receipt * side.sign()).abs() < 1e-10);
            }
            assert_eq!(
                table.sides(),
                &[
                    side,
                    side,
                    side,
                    side,
                    side.opposite(),
                    side,
                    side,
                    side,
                    side
                ]
            );
            assert_eq!(table.fixing()[1], Some(0.04));
            assert_eq!(table.fixing()[2], Some(0.05));
            assert_eq!(table.fixing()[6], Some(-0.02));
        }
        Ok(())
    }

    #[test]
    fn test_handle_cashflows_with_fixed_rate_coupon() {
        let start_date = Date::new(2024, 1, 1);
        let end_date = Date::new(2024, 4, 1);
        let payment_date = Date::new(2024, 4, 1);

        let rate = create_test_rate();
        let coupon = FixedRateCoupon::new(
            100_000.0,
            Box::new(rate),
            start_date,
            end_date,
            payment_date,
        );
        let cashflow = CashflowType::FixedRateCoupon(coupon);

        let leg = Leg::new(
            0,
            vec![cashflow],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let mut state = MockState { legs: vec![leg] };

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok(), "handle_cashflows should succeed");

        let table = result.unwrap();
        assert_eq!(
            table.payment_dates().len(),
            1,
            "Table should have exactly one cashflow"
        );
        assert_eq!(
            table.cashflow_types()[0],
            CashflowKind::FixedRateCoupon,
            "Cashflow type should be FixedRateCoupon"
        );
        assert!(
            table.amounts()[0] < 0.0,
            "A positive-rate coupon on a pay leg should be negative"
        );
    }

    #[test]
    fn test_handle_cashflows_with_redemption() {
        let payment_date = Date::new(2025, 1, 1);
        let redemption = SimpleCashflow::new(100_000.0, payment_date);
        let cashflow = CashflowType::Redemption(redemption);

        let leg = Leg::new(
            0,
            vec![cashflow],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let mut state = MockState { legs: vec![leg] };

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok());

        let table = result.unwrap();
        assert_eq!(table.payment_dates().len(), 1);
        assert_eq!(table.cashflow_types()[0], CashflowKind::Redemption);
        assert_eq!(table.amounts()[0], -100_000.0);
    }

    #[test]
    fn test_handle_cashflows_with_disbursement() {
        let payment_date = Date::new(2024, 1, 1);
        let disbursement = SimpleCashflow::new(100_000.0, payment_date);
        let cashflow = CashflowType::Disbursement(disbursement);

        let leg = Leg::new(
            0,
            vec![cashflow],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let mut state = MockState { legs: vec![leg] };

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok());

        let table = result.unwrap();
        assert_eq!(table.payment_dates().len(), 1);
        assert_eq!(table.cashflow_types()[0], CashflowKind::Disbursement);
        assert_eq!(table.amounts()[0], 100_000.0);
    }

    #[test]
    fn test_handle_cashflows_with_multiple_cashflows() {
        let start_date = Date::new(2024, 1, 1);
        let coupon_date = Date::new(2024, 4, 1);
        let redemption_date = Date::new(2025, 1, 1);

        let rate = create_test_rate();
        let coupon = FixedRateCoupon::new(
            100_000.0,
            Box::new(rate),
            start_date,
            coupon_date,
            coupon_date,
        );
        let coupon_cf = CashflowType::FixedRateCoupon(coupon);

        let redemption = SimpleCashflow::new(100_000.0, redemption_date);
        let redemption_cf = CashflowType::Redemption(redemption);

        let disbursement = SimpleCashflow::new(100_000.0, start_date);
        let disbursement_cf = CashflowType::Disbursement(disbursement);

        let leg = Leg::new(
            0,
            vec![disbursement_cf, coupon_cf, redemption_cf],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let mut state = MockState { legs: vec![leg] };

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok());

        let table = result.unwrap();
        assert_eq!(
            table.payment_dates().len(),
            3,
            "Table should have three cashflows"
        );
        assert_eq!(table.cashflow_types()[0], CashflowKind::Disbursement);
        assert_eq!(table.cashflow_types()[1], CashflowKind::FixedRateCoupon);
        assert_eq!(table.cashflow_types()[2], CashflowKind::Redemption);
    }

    #[test]
    fn test_handle_cashflows_with_multiple_legs() {
        let date1 = Date::new(2024, 1, 1);
        let date2 = Date::new(2024, 7, 1);

        // First leg
        let redemption1 = SimpleCashflow::new(50_000.0, date1);
        let leg1 = Leg::new(
            0,
            vec![CashflowType::Redemption(redemption1)],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        // Second leg
        let redemption2 = SimpleCashflow::new(50_000.0, date2);
        let leg2 = Leg::new(
            1,
            vec![CashflowType::Redemption(redemption2)],
            Currency::EUR,
            None,
            None,
            None,
            None,
            Side::LongReceive,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let mut state = MockState {
            legs: vec![leg1, leg2],
        };

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok());

        let table = result.unwrap();
        assert_eq!(
            table.payment_dates().len(),
            2,
            "Table should have cashflows from both legs"
        );
        assert_eq!(table.amounts()[0], -50_000.0);
        assert_eq!(table.amounts()[1], 50_000.0);
        assert_eq!(table.currencies()[0], Currency::USD);
        assert_eq!(table.currencies()[1], Currency::EUR);
    }

    #[test]
    fn test_handle_cashflows_accrual_period_calculation() {
        let start_date = Date::new(2024, 1, 1);
        let end_date = Date::new(2024, 1, 31); // 30 days
        let payment_date = Date::new(2024, 1, 31);

        let rate = create_test_rate();
        let coupon = FixedRateCoupon::new(
            100_000.0,
            Box::new(rate),
            start_date,
            end_date,
            payment_date,
        );
        let cashflow = CashflowType::FixedRateCoupon(coupon);

        let leg = Leg::new(
            0,
            vec![cashflow],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let mut state = MockState { legs: vec![leg] };

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok());

        let table = result.unwrap();
        assert!(
            table.accrual_periods()[0] > 0.0 && table.accrual_periods()[0] < 1.0,
            "Accrual period should be a fraction of a year"
        );
    }

    #[test]
    fn test_handle_cashflows_simple_cashflow_has_zero_accrual() {
        let payment_date = Date::new(2025, 1, 1);
        let redemption = SimpleCashflow::new(100_000.0, payment_date);
        let cashflow = CashflowType::Redemption(redemption);

        let leg = Leg::new(
            0,
            vec![cashflow],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let mut state = MockState { legs: vec![leg] };

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok());

        let table = result.unwrap();
        assert_eq!(
            table.accrual_periods()[0],
            0.0,
            "Redemptions should have zero accrual period"
        );
    }

    #[test]
    fn test_handle_cashflows_empty_legs() {
        let state = MockState { legs: vec![] };

        let mut state = state;

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok());

        let table = result.unwrap();
        assert_eq!(table.payment_dates().len(), 0);
    }

    #[test]
    fn test_handle_cashflows_currency_preservation() {
        let date = Date::new(2024, 1, 1);
        let redemption = SimpleCashflow::new(100_000.0, date);

        let leg1 = Leg::new(
            0,
            vec![CashflowType::Redemption(redemption.clone())],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let leg2 = Leg::new(
            1,
            vec![CashflowType::Redemption(redemption)],
            Currency::GBP,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2024, 4, 1),
        );

        let mut state = MockState {
            legs: vec![leg1, leg2],
        };

        let handler = MockHandler;
        let result = handler.handle_cashflows(&MockTrade, &mut state);

        assert!(result.is_ok());

        let table = result.unwrap();
        assert_eq!(table.currencies()[0], Currency::USD);
        assert_eq!(table.currencies()[1], Currency::GBP);
    }
    #[test]
    fn accrual_request_applies_side_once_and_excludes_principal() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 2, 1);
        let coupon = FixedRateCoupon::new(1_000.0, Box::new(create_test_rate()), start, end, end);
        let leg = Leg::new(
            0,
            vec![
                CashflowType::FixedRateCoupon(coupon),
                CashflowType::Redemption(SimpleCashflow::new(1_000.0, end)),
                CashflowType::Disbursement(SimpleCashflow::new(1_000.0, start)),
            ],
            Currency::EUR,
            None,
            None,
            None,
            None,
            Side::PayShort,
            true,
            AssetClass::InterestRate,
            start,
            end,
        );
        let state = MockState { legs: vec![leg] };
        let legs = state
            .legs
            .iter()
            .cloned()
            .map(Into::into)
            .collect::<Vec<_>>();
        let value = accrued_amount(&legs, None, start, end)?;
        assert!((value + 1_000.0 * 0.05 * 31.0 / 360.0).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn validates_one_ordered_accrual_window_per_result() {
        let a = Date::new(2026, 1, 1);
        let b = Date::new(2026, 2, 1);
        assert!(Request::validate(&[Request::AccruedAmount(a, b)]).is_ok());
        assert!(Request::validate(&[Request::AccruedAmount(b, a)]).is_err());
        assert!(
            Request::validate(&[Request::AccruedAmount(a, b), Request::AccruedAmount(a, a)])
                .is_err()
        );
    }
}
