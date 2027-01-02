use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    core::{
        collateral::Discountable,
        evaluation::{
            cashflowstable::{CashflowKind, CashflowsTable},
            coupondetails::CouponDetails,
            sensitivitymap::SensitivityMap,
        },
        marketdatahandling::marketdata::MarketData,
        trade::Side,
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

/// Selects a measure to calculate for each position.
///
/// The pricer calculates each distinct request once. If the pricer does
/// not support a measure, its field in
/// [`EvaluationResults`](crate::core::evaluation::evaluationresults::EvaluationResults)
/// remains absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(clippy::upper_case_acronyms)]
pub enum Request {
    /// Monetary present value in the pricer's currency and normalization.
    Value,
    /// Decimal annual yield under the position's yield convention.
    YieldToMaturity,
    /// Modified duration with respect to the position's decimal yield.
    ModifiedDuration,
    /// Continuously compounded zero-volatility spread over the discount curve.
    ZSpread,
    /// Option-adjusted spread produced by an issuer-call bond model.
    OAS,
    /// Raw first-order value derivatives keyed by market-pillar labels.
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
    /// Returns each distinct request once, in the order of its first occurrence.
    pub fn distinct(requests: &[Self]) -> impl Iterator<Item = &Self> {
        requests.iter().enumerate().filter_map(|(index, request)| {
            (!requests[..index].contains(request)).then_some(request)
        })
    }

    /// Validates parameters of the requests supported by a selected pricer.
    ///
    /// The caller filters unsupported measures before invoking this check.
    ///
    /// A swap can have several legs, but the result has room for only one
    /// fair rate. Repeating the same leg is valid. Price different legs
    /// in separate evaluations.
    ///
    /// ```
    /// use quantsupport::prelude::*;
    ///
    /// let first_leg = Request::FairRate(0);
    /// let second_leg = Request::FairRate(1);
    /// assert!(Request::validate(&[first_leg, first_leg]).is_ok());
    /// assert!(Request::validate(&[first_leg, second_leg]).is_err());
    /// ```
    ///
    /// # Errors
    /// Rejects reversed accrual dates, multiple fair-rate targets or multiple
    /// accrual windows in one evaluation.
    pub fn validate(requests: &[Self]) -> Result<()> {
        if Self::distinct(requests)
            .filter(|request| matches!(request, Self::FairRate(_)))
            .count()
            > 1
        {
            return Err(QSError::InvalidValueErr(
                "Request one fair-rate target per evaluation".into(),
            ));
        }
        if Self::distinct(requests)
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
                .ok_or_else(|| QSError::NotFoundErr("FX spot rates unavailable".into()))?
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

/// Contractual cashflow legs and their direction for a given position.
pub trait LegsProvider<T>
where
    T: Scalar,
{
    /// Provides the cashflows of the instrument.
    fn legs(&self) -> &[Leg<T>];

    /// Returns the payment direction of a leg supplied by [`Self::legs`].
    ///
    /// Swaps carry a direction on each leg. Positions whose contracts always
    /// store a receiving leg supply the trade direction here instead.
    fn leg_side(&self, leg: &Leg<T>) -> Side {
        leg.side()
    }
}

/// Default cashflow reporting from resolved legs supplied by pricing state.
///
/// `T` is the position and `S` supplies its legs. Floating fixings must already
/// have been resolved by the pricer. The report preserves leg/cashflow order,
/// applies leg-side signs and reverses disbursements. Positive amounts are
/// receipts and negative amounts are payments. It does not filter payment dates
/// or apply discounting.
pub trait HandleCashflows<T, S>
where
    S: LegsProvider<Recorded>,
{
    /// Returns parallel cashflow columns with signed amounts in each leg's currency.
    ///
    /// ## Errors
    /// Propagates calculation errors and rejects unsupported option-embedded payments.
    fn handle_cashflows(&self, _trade: &T, state: &mut S) -> Result<CashflowsTable> {
        let mut cashflows_table = CashflowsTable::new();

        for (leg_index, leg) in state.legs().iter().enumerate() {
            for cashflow in leg.cashflows() {
                match cashflow {
                    CashflowType::FixedRateCoupon(coupon) => {
                        report_fixed_coupon(&mut cashflows_table, leg_index, leg, coupon)?;
                    }
                    CashflowType::FloatingRateCoupon(coupon) => {
                        report_floating_coupon(&mut cashflows_table, leg_index, leg, coupon)?;
                    }
                    CashflowType::OptionEmbeddedCoupon(coupon) => {
                        report_option_coupon(&mut cashflows_table, leg_index, leg, coupon)?;
                    }
                    CashflowType::Redemption(payment)
                    | CashflowType::ConstantAmount(payment)
                    | CashflowType::Disbursement(payment) => {
                        let (kind, direction) = match cashflow {
                            CashflowType::Disbursement(_) => (CashflowKind::Disbursement, -1.0),
                            CashflowType::ConstantAmount(_) => (CashflowKind::ConstantAmount, 1.0),
                            _ => (CashflowKind::Redemption, 1.0),
                        };
                        cashflows_table.add_cashflow(
                            payment.payment_date(),
                            kind,
                            payment.amount()? * leg.side().sign() * direction,
                            None,
                            0.0,
                            leg.currency(),
                            None,
                            None,
                            leg_index,
                        );
                    }
                    CashflowType::OptionEmbeddedCashflow(_) => {
                        return Err(QSError::NotImplementedErr(format!(
                            "Unsupported option-embedded payment in leg {leg_index}"
                        )))
                    }
                }
            }
        }
        Ok(cashflows_table)
    }
}

fn report_fixed_coupon(
    cashflows_table: &mut CashflowsTable,
    leg_index: usize,
    leg: &Leg<Recorded>,
    coupon: &crate::instruments::cashflows::fixedratecoupon::FixedRateCoupon<Recorded>,
) -> Result<()> {
    let currency = leg.currency();
    let side = leg.side().sign();

    let amount = coupon.amount()?.value() * side;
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
            coupon.notional() * side,
            coupon.rate().day_counter(),
        )
        .with_fixed_rate(coupon.rate().rate().value()),
    );
    Ok(())
}

fn report_floating_coupon(
    cashflows_table: &mut CashflowsTable,
    leg_index: usize,
    leg: &Leg<Recorded>,
    coupon: &crate::instruments::cashflows::floatingratecoupon::FloatingRateCoupon<Recorded>,
) -> Result<()> {
    let currency = leg.currency();
    let side = leg.side().sign();

    let amount = coupon.amount()?.value() * side;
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
            coupon.notional() * side,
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
    Ok(())
}

fn report_option_coupon(
    cashflows_table: &mut CashflowsTable,
    leg_index: usize,
    leg: &Leg<Recorded>,
    coupon: &crate::instruments::cashflows::optionembeddedcoupon::OptionEmbeddedCoupon<Recorded>,
) -> Result<()> {
    let currency = leg.currency();
    let side = leg.side().sign();

    let amount = coupon.amount()?.value() * side;
    let payment_date = coupon.payment_date();
    let accrual_start = coupon.accrual_start_date();
    let accrual_end = coupon.accrual_end_date();
    let day_counter = coupon.day_counter()?;
    let accrual_period = day_counter.year_fraction(accrual_start, accrual_end);
    let fixing = coupon.fixing().map(|f| f.value());

    cashflows_table.add_cashflow(
        payment_date,
        CashflowKind::OptionEmbeddedCoupon,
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
            coupon.notional() * side,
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{accrued_amount, HandleCashflows, LegsProvider, Request};
    use crate::{
        ad::recorded::Recorded,
        core::{
            evaluation::cashflowstable::{CashflowKind, CashflowsTable},
            instrument::AssetClass,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::cashflows::{
            cashflow::SimpleCashflow, cashflowtype::CashflowType, fixedratecoupon::FixedRateCoupon,
            floatingratecoupon::FloatingRateCoupon, leg::Leg,
            optionembeddedcashflow::OptionEmbeddedCashflow,
            optionembeddedcoupon::OptionEmbeddedCoupon, payoffops::PayoffOps,
        },
        rates::{
            compounding::Compounding,
            interestrate::{InterestRate, RateDefinition},
        },
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    /// Mock trade type for testing
    struct MockTrade;

    /// Mock state that implements `LegsProvider` for testing
    struct MockState {
        legs: Vec<Leg<Recorded>>,
    }

    impl LegsProvider<Recorded> for MockState {
        fn legs(&self) -> &[Leg<Recorded>] {
            &self.legs
        }
    }

    /// Mock handler that implements `HandleCashflows` trait
    struct MockHandler;

    impl HandleCashflows<MockTrade, MockState> for MockHandler {}

    fn fixed_five_percent_actual_360() -> InterestRate<Recorded> {
        InterestRate::from_rate_definition(
            Recorded::new(0.05),
            RateDefinition::new(
                DayCounter::Actual360,
                Compounding::Simple,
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
        )?;
        floating.set_fixing(Recorded::new(0.04));
        let negative_coupon = FloatingRateCoupon::new(
            100_000.0,
            Recorded::new(0.0),
            MarketIndex::SOFR,
            start,
            end,
            end,
        )?;
        negative_coupon.set_fixing(Recorded::new(-0.02));
        let cashflows = vec![
            CashflowType::FixedRateCoupon(FixedRateCoupon::new(
                100_000.0,
                Box::new(fixed_five_percent_actual_360()),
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
        for side in [Side::LongReceive, Side::ShortPay] {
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
            assert_eq!(table.cashflow_types()[5], CashflowKind::ConstantAmount);
            assert_eq!(table.cashflow_types()[7], CashflowKind::ConstantAmount);
            for (amount, receipt) in table.amounts().iter().zip(expected_receipts) {
                assert!((amount - receipt * side.sign()).abs() < 1e-10);
            }
            assert_eq!(table.fixing()[1], Some(0.04));
            assert_eq!(table.fixing()[2], Some(0.05));
            assert_eq!(table.fixing()[6], Some(-0.02));
        }
        Ok(())
    }

    fn report_leg(
        id: usize,
        side: Side,
        currency: Currency,
        flows: Vec<CashflowType<Recorded>>,
    ) -> Leg<Recorded> {
        Leg::new(
            id,
            flows,
            currency,
            None,
            None,
            None,
            None,
            side,
            true,
            AssetClass::InterestRate,
            Date::new(2024, 1, 1),
            Date::new(2025, 1, 1),
        )
    }

    fn cashflow_report(legs: Vec<Leg<Recorded>>) -> Result<CashflowsTable> {
        MockHandler.handle_cashflows(&MockTrade, &mut MockState { legs })
    }

    #[test]
    fn fixed_coupon_accrues_actual_days_and_carries_the_payment_sign() -> Result<()> {
        let start = Date::new(2024, 1, 1);
        for (end, days) in [
            (Date::new(2024, 1, 31), 30.0),
            (Date::new(2024, 4, 1), 91.0),
        ] {
            let coupon = FixedRateCoupon::new(
                100_000.0,
                Box::new(fixed_five_percent_actual_360()),
                start,
                end,
                end,
            );
            let leg = report_leg(
                0,
                Side::ShortPay,
                Currency::USD,
                vec![CashflowType::FixedRateCoupon(coupon)],
            );
            let report = cashflow_report(vec![leg])?;
            let accrual = days / 360.0;
            assert_eq!(report.payment_dates(), &[end]);
            assert_eq!(report.cashflow_types(), &[CashflowKind::FixedRateCoupon]);
            assert_eq!(report.accrual_periods(), &[accrual]);
            assert!(f64::mul_add(100_000.0 * 0.05, accrual, report.amounts()[0]).abs() < 1e-9);
        }
        Ok(())
    }

    #[test]
    fn disbursement_and_redemption_have_opposite_signs_and_zero_accrual() -> Result<()> {
        let advance = Date::new(2024, 1, 1);
        let interest = Date::new(2024, 4, 1);
        let maturity = Date::new(2025, 1, 1);
        let principal = 100_000.0;
        let coupon = FixedRateCoupon::new(
            principal,
            Box::new(fixed_five_percent_actual_360()),
            advance,
            interest,
            interest,
        );
        let flows = vec![
            CashflowType::Disbursement(SimpleCashflow::new(principal, advance)),
            CashflowType::FixedRateCoupon(coupon),
            CashflowType::Redemption(SimpleCashflow::new(principal, maturity)),
        ];
        let borrower = report_leg(0, Side::ShortPay, Currency::USD, flows);
        let report = cashflow_report(vec![borrower])?;

        assert_eq!(report.payment_dates(), &[advance, interest, maturity]);
        assert_eq!(
            report.cashflow_types(),
            &[
                CashflowKind::Disbursement,
                CashflowKind::FixedRateCoupon,
                CashflowKind::Redemption,
            ]
        );
        assert_eq!(report.accrual_periods(), &[0.0, 91.0 / 360.0, 0.0]);
        assert_eq!(report.amounts()[0], principal);
        assert!(report.amounts()[1] < 0.0);
        assert_eq!(report.amounts()[2], -principal);
        Ok(())
    }

    #[test]
    fn legs_keep_their_own_direction_currency_and_payment_date() -> Result<()> {
        let first = Date::new(2024, 1, 1);
        let later = Date::new(2024, 7, 1);
        let redemption = |date| CashflowType::Redemption(SimpleCashflow::new(50_000.0, date));
        let report = cashflow_report(vec![
            report_leg(0, Side::ShortPay, Currency::USD, vec![redemption(first)]),
            report_leg(1, Side::LongReceive, Currency::EUR, vec![redemption(later)]),
            report_leg(2, Side::ShortPay, Currency::GBP, vec![redemption(first)]),
        ])?;
        assert_eq!(report.leg_indices(), &[0, 1, 2]);
        assert_eq!(report.payment_dates(), &[first, later, first]);
        assert_eq!(
            report.currencies(),
            &[Currency::USD, Currency::EUR, Currency::GBP]
        );
        assert_eq!(report.amounts(), &[-50_000.0, 50_000.0, -50_000.0]);
        Ok(())
    }

    #[test]
    fn no_legs_produce_an_empty_report() -> Result<()> {
        let report = cashflow_report(Vec::new())?;
        assert_eq!(report.payment_dates(), []);
        assert_eq!(report.rows().len(), 0);
        Ok(())
    }

    #[test]
    fn unsupported_payment_returns_a_reporting_error() {
        let payment =
            OptionEmbeddedCashflow::new(PayoffOps::Index, MarketIndex::SOFR, Recorded::one());
        let leg = Leg::new(
            0,
            vec![CashflowType::OptionEmbeddedCashflow(payment)],
            Currency::USD,
            None,
            None,
            None,
            None,
            Side::LongReceive,
            false,
            AssetClass::InterestRate,
            Date::new(2026, 1, 1),
            Date::new(2027, 1, 1),
        );
        let mut state = MockState { legs: vec![leg] };
        assert!(matches!(
            MockHandler.handle_cashflows(&MockTrade, &mut state),
            Err(QSError::NotImplementedErr(_))
        ));
    }

    #[test]
    fn accrual_request_applies_side_once_and_excludes_principal() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 2, 1);
        let coupon = FixedRateCoupon::new(
            1_000.0,
            Box::new(fixed_five_percent_actual_360()),
            start,
            end,
            end,
        );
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
            Side::ShortPay,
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
    fn dispatch_preserves_order_and_target_identity() {
        let requests = [
            Request::Sensitivities,
            Request::FairRate(1),
            Request::Value,
            Request::Sensitivities,
            Request::FairRate(1),
            Request::FairRate(0),
        ];
        assert_eq!(
            Request::distinct(&requests).copied().collect::<Vec<_>>(),
            [
                Request::Sensitivities,
                Request::FairRate(1),
                Request::Value,
                Request::FairRate(0)
            ]
        );
        assert!(Request::validate(&requests[..5]).is_ok());
        assert!(Request::validate(&requests).is_err());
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
