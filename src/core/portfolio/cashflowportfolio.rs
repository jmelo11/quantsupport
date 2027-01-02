//! Portfolio of contractual cashflow legs, with compression and netting across positions.

use std::{any::Any, collections::HashMap};

use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    core::{
        collateral::Discountable,
        instrument::Instrument,
        request::LegsProvider,
        trade::{Side, Trade},
    },
    instruments::cashflows::{
        cashflow::{Cashflow, SimpleCashflow},
        cashflowtype::CashflowType,
        coupons::CouponKey,
        fixedratecoupon::FixedRateCoupon,
        floatingratecoupon::FloatingRateCoupon,
        leg::Leg,
        optionembeddedcoupon::OptionEmbeddedCoupon,
    },
    math::compensatedsum::CompensatedSum,
    rates::interestrate::InterestRate,
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// A position with contractual legs. Its concrete type remains available to
/// the evaluator when a product model is needed for individual valuation.
pub trait PortfolioMember<T: Scalar>: LegsProvider<T> + Any + Send + Sync {}

impl<T: Scalar, P: LegsProvider<T> + Any + Send + Sync> PortfolioMember<T> for P {}

/// An ordered collection of positions with a common coupon scalar.
///
/// A portfolio is a long trade with its own execution date. Each leg carries
/// its member's effective direction. Use `Portfolio<Recorded>` to price linear
/// legs directly with the discounted cashflow pricer. Prepayment, credit and
/// other product-specific projections require valuing the original trades.
pub struct Portfolio<T: Scalar = Recorded> {
    identifier: String,
    trade_date: Date,
    trades: Vec<Box<dyn PortfolioMember<T>>>,
    legs: Vec<Leg<T>>,
}

impl<T: Scalar> Portfolio<T> {
    /// Starts an empty portfolio on its execution date.
    ///
    /// # Errors
    /// Returns an error for a blank identifier.
    pub fn new(identifier: String, trade_date: Date) -> Result<Self> {
        if identifier.trim().is_empty() {
            return Err(QSError::InvalidValueErr(
                "A portfolio requires an identifier".into(),
            ));
        }
        Ok(Self {
            identifier,
            trade_date,
            trades: Vec::new(),
            legs: Vec::new(),
        })
    }

    /// Retains a position and appends its contractual legs in order.
    /// Each addition counts as a separate position. New legs are available
    /// immediately. Call [`Self::compress`] to merge them with earlier legs.
    ///
    /// # Errors
    /// Rejects a member without contractual legs before changing the portfolio.
    pub fn add(&mut self, trade: impl PortfolioMember<T>) -> Result<()> {
        if trade.legs().is_empty() {
            return Err(QSError::ValueNotSetErr(format!(
                "Portfolio member {} has no contractual legs",
                self.trades.len() + 1
            )));
        }
        for leg in trade.legs() {
            self.legs.push(leg.clone().with_side(trade.leg_side(leg)));
        }
        self.trades.push(Box::new(trade));
        Ok(())
    }

    /// Returns the original positions in admission order, including duplicates.
    #[must_use]
    pub fn trades(&self) -> &[Box<dyn PortfolioMember<T>>] {
        &self.trades
    }

    /// Returns the identifier assigned to the portfolio.
    #[must_use]
    pub fn identifier(&self) -> &str {
        &self.identifier
    }
}

impl<T: Scalar + Into<Recorded>> Portfolio<T> {
    /// Combines payments in each direction using the original positions.
    ///
    /// Fixed rates and additive spreads are weighted by contractual notional.
    /// Each option payoff and each spread compounded daily remains distinct.
    ///
    /// # Errors
    /// Invalid terms, undated payments or overflow leave the prior legs intact.
    pub fn compress(&mut self) -> Result<()> {
        self.legs = self.combined_legs(false)?;
        Ok(())
    }

    /// Offsets compatible receipts and payments from the original positions.
    ///
    /// The resulting receiving legs carry signed notionals. If principal cancels
    /// while interest can remain, the two coupon directions are kept separately.
    ///
    /// # Errors
    /// Invalid terms, undated payments or overflow leave the prior legs intact.
    pub fn net(&mut self) -> Result<()> {
        self.legs = self.combined_legs(true)?;
        Ok(())
    }

    /// Rebuilds the portfolio legs from the original trades so repeated calls
    /// always start from the contractual cashflows.
    ///
    /// [`Self::compress`] keeps receipts and payments on separate legs.
    /// [`Self::net`] sets `net` to apply each leg's direction to its amounts
    /// before combining compatible receipts and payments on a receiving leg.
    /// Both callers replace the current legs only after every group succeeds.
    fn combined_legs(&self, net: bool) -> Result<Vec<Leg<T>>> {
        let mut indices = HashMap::new();
        let mut groups = Vec::new();
        for (member, trade) in self.trades.iter().enumerate() {
            for leg in trade.legs() {
                let side = trade.leg_side(leg);
                let direction = if net { Side::LongReceive } else { side };
                // A local leg number carries no meaning across products.
                // DCF distinguishes legs containing floating payments when
                // selecting a discount curve, even if a forward index is set.
                let floating = leg
                    .cashflows()
                    .iter()
                    .any(|flow| matches!(flow, CashflowType::FloatingRateCoupon(_)));
                let key = (
                    leg.currency(),
                    leg.asset_class(),
                    leg.discount_index(),
                    leg.forward_index(),
                    leg.is_linear(),
                    floating,
                    direction == Side::ShortPay,
                );
                let index = *indices.entry(key).or_insert_with(|| {
                    groups.push((
                        leg,
                        direction,
                        leg.first_payment_date(),
                        leg.last_payment_date(),
                        Payments::default(),
                    ));
                    groups.len() - 1
                });
                let (_, _, start, end, payments) = &mut groups[index];
                *start = (*start).min(leg.first_payment_date());
                *end = (*end).max(leg.last_payment_date());
                let sign = if net { side.sign() } else { 1.0 };
                for flow in leg.cashflows() {
                    payments.add(flow, sign, net).map_err(|error| {
                        error.context(format!(
                            "compressing member {} leg {}",
                            member + 1,
                            leg.id()
                        ))
                    })?;
                }
            }
        }

        let mut legs = Vec::with_capacity(groups.len());
        for (first, side, start, end, payments) in groups {
            // Each period owns its rate. A leg-wide quote could misstate a
            // schedule with different outstanding balances across periods.
            legs.push(Leg::new(
                legs.len(),
                payments.into_cashflows()?,
                first.currency(),
                first.discount_index(),
                first.forward_index().cloned(),
                None,
                None,
                side,
                first.is_linear(),
                first.asset_class(),
                start,
                end,
            ));
        }
        Ok(legs)
    }
}

impl<T: Scalar> LegsProvider<T> for Portfolio<T> {
    fn legs(&self) -> &[Leg<T>] {
        &self.legs
    }
}

impl<T: Scalar> Instrument for Portfolio<T> {
    fn identifier(&self) -> String {
        self.identifier.clone()
    }
}

impl<T: Scalar> Trade<Self> for Portfolio<T> {
    fn instrument(&self) -> &Self {
        self
    }

    fn trade_date(&self) -> Date {
        self.trade_date
    }

    fn side(&self) -> Side {
        Side::LongReceive
    }
}

/// Principal exchanges and fees remain distinct on a common payment date.
#[derive(PartialEq, Eq, Hash)]
enum Payment<'a> {
    Coupon(CouponKey<'a>),
    Redemption(Date),
    Disbursement(Date),
    Fee(Date),
}

/// The first occurrence of a payment determines its position in the output.
#[derive(Default)]
struct Payments<'a, T: Scalar> {
    indices: HashMap<(Payment<'a>, bool), usize>,
    groups: Vec<PaymentGroup<'a, T>>,
}

impl<'a, T: Scalar + Into<Recorded>> Payments<'a, T> {
    /// Assigns a cashflow to its group within a leg. Coupons must share
    /// contractual terms. Principal exchanges and fees must match by kind
    /// and payment date.
    ///
    /// [`Portfolio::combined_legs`] calls this for each cashflow in a compatible
    /// leg. It passes a `sign` of +1 for compression and the leg's direction
    /// for netting. When netting, separate totals for each direction preserve
    /// interest if the coupon notionals cancel.
    fn add(&mut self, flow: &'a CashflowType<T>, sign: f64, net: bool) -> Result<()> {
        let (payment, amount, rate) = match flow {
            CashflowType::FixedRateCoupon(coupon) => (
                Payment::Coupon(coupon.compression_key()?),
                coupon.notional(),
                Some(coupon.rate().rate()),
            ),
            CashflowType::FloatingRateCoupon(coupon) => {
                let key = coupon.compression_key()?;
                let spread = key.weights_rate().then_some(coupon.spread());
                (Payment::Coupon(key), coupon.notional(), spread)
            }
            CashflowType::OptionEmbeddedCoupon(coupon) => (
                Payment::Coupon(coupon.compression_key()?),
                coupon.notional(),
                None,
            ),
            CashflowType::Redemption(p) => {
                (Payment::Redemption(p.payment_date()), p.amount()?, None)
            }
            CashflowType::Disbursement(p) => {
                (Payment::Disbursement(p.payment_date()), p.amount()?, None)
            }
            CashflowType::ConstantAmount(p) => (Payment::Fee(p.payment_date()), p.amount()?, None),
            CashflowType::OptionEmbeddedCashflow(_) => {
                return Err(QSError::NotImplementedErr(
                    "An undated option payment cannot be compressed".into(),
                ))
            }
        };
        let principal = amount * sign;
        let key = (payment, !net && principal.is_sign_negative());
        let index = *self.indices.entry(key).or_insert_with(|| {
            self.groups.push(PaymentGroup {
                original: flow,
                total: Amount::default(),
                directions: None,
            });
            self.groups.len() - 1
        });
        let group = &mut self.groups[index];
        group.total.add(principal, rate)?;
        // A net position can have zero principal and nonzero interest.
        // Preserve both sides only for coupons requiring a weighted rate.
        if net && rate.is_some() && principal != 0.0 {
            let sides = group.directions.get_or_insert_default();
            sides[usize::from(principal < 0.0)].add(principal, rate)?;
        }
        Ok(())
    }

    /// Converts the payment groups into cashflows in order of first occurrence.
    /// [`Portfolio::combined_legs`] calls this once per output leg after
    /// processing all member trades.
    ///
    /// When net notional is zero, a single weighted rate cannot represent
    /// residual interest. In that case the two directional totals produce
    /// separate coupons.
    fn into_cashflows(self) -> Result<Vec<CashflowType<T>>> {
        let mut flows = Vec::with_capacity(self.groups.len());
        for group in self.groups {
            if group.total.principal.total() == 0.0 {
                if let Some(sides) = group.directions {
                    for side in sides {
                        flows.push(side.payment(group.original)?);
                    }
                    continue;
                }
            }
            flows.push(group.total.payment(group.original)?);
        }
        Ok(flows)
    }
}

/// The first contract supplies all unchanged terms. Only netting additive
/// coupons can require a second payment when the principal cancels.
struct PaymentGroup<'a, T: Scalar> {
    original: &'a CashflowType<T>,
    total: Amount<T>,
    directions: Option<[Amount<T>; 2]>,
}

/// Sum signed principal and annual interest in the original order, so a small
/// position survives large offsetting trades. Keep active rates on their tape.
#[derive(Default)]
struct Amount<T: Scalar> {
    principal: CompensatedSum,
    weighted: Option<CompensatedSum>,
    recorded: T,
}

impl<T: Scalar + Into<Recorded>> Amount<T> {
    /// Accumulates a payment amount or coupon notional and, when supplied,
    /// the notional times the annual fixed rate or additive spread.
    ///
    /// [`Payments::add`] uses this for the group total and for each direction
    /// when netting coupons. Recorded quotes retain their derivatives, while
    /// constant contributions use compensated summation to limit rounding loss.
    fn add(&mut self, principal: f64, rate: Option<T>) -> Result<()> {
        self.principal.add(principal)?;
        if let Some(rate) = rate {
            let weighted = self.weighted.get_or_insert_default();
            if rate.into().is_recorded() {
                let contribution = rate.mul_val(T::scalar(principal));
                if !(contribution > f64::NEG_INFINITY && contribution < f64::INFINITY) {
                    return Err(QSError::InvalidValueErr("Nonfinite annual interest".into()));
                }
                self.recorded = self.recorded.add_val(contribution);
            } else {
                weighted.add(principal * rate.value())?;
            }
        }
        Ok(())
    }

    /// Returns the fixed rate or additive spread that preserves the group's
    /// interest over the common accrual period.
    ///
    /// [`Self::payment`] uses this weighted average when rebuilding fixed
    /// and floating coupons. The weights are each signed notional divided by
    /// the total notional. A zero total or a spread compounded daily leaves
    /// `original` unchanged.
    fn rate(&self, original: T) -> Result<T> {
        let principal = self.principal.total();
        let Some(weighted) = &self.weighted else {
            // A daily compounded spread is a contractual term.
            return Ok(original);
        };
        if principal == 0.0 {
            return Ok(original);
        }
        let rate = self
            .recorded
            .add_val(T::scalar(weighted.total()))
            .div_val(T::scalar(principal));
        if !(rate > f64::NEG_INFINITY && rate < f64::INFINITY) {
            return Err(QSError::InvalidValueErr(
                "Nonfinite weighted coupon rate".into(),
            ));
        }
        Ok(rate)
    }

    /// Builds a cashflow from the accumulated amount and the first payment's
    /// contractual dates, conventions, payoff and known fixing.
    ///
    /// [`Payments::into_cashflows`] calls this once per group or once per
    /// direction when notionals cancel. Constructing the coupon directly
    /// preserves known fixings and permits signed principal after netting.
    fn payment(&self, original: &CashflowType<T>) -> Result<CashflowType<T>> {
        let principal = self.principal.total();
        Ok(match original {
            CashflowType::FixedRateCoupon(coupon) => {
                let quote = InterestRate::from_rate_definition(
                    self.rate(coupon.rate().rate())?,
                    coupon.rate().rate_definition(),
                );
                CashflowType::FixedRateCoupon(FixedRateCoupon::new(
                    principal,
                    Box::new(quote),
                    coupon.accrual_start_date(),
                    coupon.accrual_end_date(),
                    coupon.payment_date(),
                ))
            }
            CashflowType::FloatingRateCoupon(coupon) => {
                let mut combined = FloatingRateCoupon::new(
                    principal,
                    self.rate(coupon.spread())?,
                    coupon.market_index().clone(),
                    coupon.accrual_start_date(),
                    coupon.accrual_end_date(),
                    coupon.payment_date(),
                )?
                .with_day_counter(coupon.day_counter())
                .with_fixing_date(coupon.fixing_date());
                if let Some(conventions) = coupon.overnight_conventions() {
                    combined.set_overnight_conventions(conventions.clone())?;
                }
                if let Some(fixing) = coupon.fixing() {
                    combined.set_fixing(fixing);
                }
                CashflowType::FloatingRateCoupon(combined)
            }
            CashflowType::OptionEmbeddedCoupon(coupon) => {
                let mut combined = OptionEmbeddedCoupon::new(
                    principal,
                    coupon.market_index().clone(),
                    coupon.spread(),
                    coupon.accrual_start_date(),
                    coupon.accrual_end_date(),
                    coupon.payment_date(),
                    coupon.payoff_ops().clone(),
                )
                .with_day_counter(coupon.day_counter()?)
                .with_fixing_date(coupon.fixing_date());
                if let Some(fixing) = coupon.fixing() {
                    combined.set_fixing(fixing);
                }
                CashflowType::OptionEmbeddedCoupon(combined)
            }
            CashflowType::Redemption(p) => {
                CashflowType::Redemption(SimpleCashflow::new(principal, p.payment_date()))
            }
            CashflowType::Disbursement(p) => {
                CashflowType::Disbursement(SimpleCashflow::new(principal, p.payment_date()))
            }
            CashflowType::ConstantAmount(p) => {
                CashflowType::ConstantAmount(SimpleCashflow::new(principal, p.payment_date()))
            }
            CashflowType::OptionEmbeddedCashflow(_) => {
                return Err(QSError::NotImplementedErr(
                    "An undated option payment cannot be compressed".into(),
                ))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{any::TypeId, cell::RefCell, collections::HashMap, error::Error, rc::Rc};

    use super::Portfolio;
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
            scalar::Scalar,
        },
        core::{
            collateral::{Discountable, FixedIncomeDiscountPolicy},
            elements::curveelement::DiscountCurveElement,
            evaluator::Evaluator,
            instrument::AssetClass,
            makeinstrument::MakeInstrument,
            marketdatahandling::constructedelementstore::ConstructedElementStore,
            portfolio::portfolioaccumulator::PortfolioAccumulator,
            pricer::{ErasedPricer, Pricer},
            pricingcontext::PricingContext,
            request::{LegsProvider, Request},
            trade::{Side, Trade},
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::{
            cashflows::{
                cashflow::Cashflow, cashflowtype::CashflowType, fixedratecoupon::FixedRateCoupon,
                floatingratecoupon::FloatingRateCoupon, leg::Leg,
            },
            fixedincome::{
                fixedratedeposit::FixedRateDepositTrade, loan::LoanTrade,
                loanrepaymentstructure::LoanRepaymentStructure,
                makefixedratedeposit::MakeFixedRateDeposit, makeloan::MakeLoan,
            },
            rates::{
                makeswap::MakeSwap,
                swap::{Swap, SwapTrade},
            },
        },
        pricers::cashflows::discountedcashflowpricer::DiscountedCashflowPricer,
        quotes::quotestore::QuoteStore,
        rates::{
            interestrate::{InterestRate, RateDefinition},
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    type TestResult = std::result::Result<(), Box<dyn Error>>;

    /// Supplies a flat SOFR curve for comparing portfolio values and curve
    /// sensitivities before and after compression or netting.
    fn usd_market(date: Date, rate: f64) -> PricingContext {
        let curve =
            FlatForwardTermStructure::new(date, Recorded::new(rate), RateDefinition::default())
                .with_pillar_label("SOFR".into());
        let mut elements = ConstructedElementStore::default();
        elements.discount_curves_mut().insert(
            MarketIndex::SOFR,
            DiscountCurveElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(curve))),
        );
        PricingContext::new()
            .with_quote_store(QuoteStore::new(date))
            .with_constructed_elements(elements)
            .with_base_currency(Currency::USD)
    }

    /// Builds a USD deposit for the mixed loan and deposit compression test
    /// and the test of net interest on offsetting deposits.
    fn deposit(
        start: Date,
        maturity: Date,
        principal: f64,
        rate: f64,
        side: Side,
    ) -> Result<FixedRateDepositTrade<Recorded>> {
        let instrument = MakeFixedRateDeposit::<Recorded>::default()
            .with_identifier(format!("Deposit {rate}"))
            .with_currency(Currency::USD)
            .with_start_date(start)
            .with_maturity_date(maturity)
            .with_notional(principal)
            .with_rate(rate)
            .with_rate_definition(RateDefinition::default())
            .with_side(side)
            .build()?;
        Ok(FixedRateDepositTrade::new(
            instrument, start, principal, side,
        ))
    }

    /// Discounts the USD loan and deposit test portfolios on the SOFR curve
    /// supplied by `usd_market`.
    fn fixed_income_pricer() -> DiscountedCashflowPricer<Portfolio, Portfolio> {
        let policy = FixedIncomeDiscountPolicy::new(false)
            .with_discount_curve_index(Currency::USD, MarketIndex::SOFR);
        let mut pricer = DiscountedCashflowPricer::new();
        pricer.set_discount_policy(Box::new(policy));
        pricer
    }

    /// A contractual schedule for tests that supply individual coupon quotes.
    struct Position<T: Scalar>(Vec<Leg<T>>);

    impl<T: Scalar> LegsProvider<T> for Position<T> {
        fn legs(&self) -> &[Leg<T>] {
            &self.0
        }
    }

    /// Creates a single fixed coupon for the rate sensitivity, cancellation
    /// and overflow tests so each position contributes one known exposure.
    fn fixed<T: Scalar>(principal: f64, rate: T, side: Side) -> Position<T> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let rate = InterestRate::from_rate_definition(rate, RateDefinition::default());
        let coupon = FixedRateCoupon::new(principal, Box::new(rate), start, end, end);
        Position(vec![Leg::new(
            0,
            vec![CashflowType::FixedRateCoupon(coupon)],
            Currency::EUR,
            None,
            None,
            None,
            Some(rate),
            side,
            true,
            AssetClass::FixedIncome,
            end,
            end,
        )])
    }

    #[test]
    fn weighted_quotes_retain_independent_rate_derivatives() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let first = Recorded::new(0.04);
        let second = Recorded::new(0.04);
        let mut portfolio = Portfolio::new("Fixed".into(), Date::new(2025, 12, 30))?;
        portfolio.add(fixed(100.0, first, Side::LongReceive))?;
        portfolio.add(fixed(300.0, second, Side::LongReceive))?;
        portfolio.compress()?;
        let [CashflowType::FixedRateCoupon(coupon)] = portfolio.legs()[0].cashflows() else {
            return Err(QSError::ValueNotSetErr("Combined fixed coupon".into()));
        };
        coupon.amount()?.differentiate_accumulating()?;
        // Each separate input earns its principal times the 90/360 accrual.
        assert!((first.derivative()?.value() - 25.0).abs() < 1e-12);
        assert!((second.derivative()?.value() - 75.0).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn large_offsets_preserve_small_principal_and_interest() -> Result<()> {
        let date = Date::new(2025, 12, 30);
        let mut portfolio = Portfolio::new("Offset".into(), date)?;
        portfolio.add(fixed(1e16, 0.04, Side::LongReceive))?;
        portfolio.add(fixed(1.0, 0.04, Side::LongReceive))?;
        portfolio.add(fixed(1e16, 0.04, Side::ShortPay))?;
        for _ in 0..2 {
            portfolio.net()?;
            let [CashflowType::FixedRateCoupon(coupon)] = portfolio.legs()[0].cashflows() else {
                return Err(QSError::ValueNotSetErr("Net fixed coupon".into()));
            };
            assert_eq!(coupon.notional(), 1.0);
            assert!((coupon.amount()? - 0.01).abs() < 1e-15);
            portfolio.compress()?;
            assert_eq!(portfolio.legs().len(), 2);
            assert_eq!(portfolio.legs()[1].side(), Side::ShortPay);
        }
        assert_eq!(portfolio.trade_date(), date);
        assert_eq!(portfolio.trades().len(), 3);
        Ok(())
    }

    #[test]
    fn invalid_members_and_overflow_leave_existing_legs_intact() -> Result<()> {
        let date = Date::new(2025, 12, 30);
        assert!(Portfolio::<f64>::new(" ".into(), date).is_err());
        let mut portfolio = Portfolio::new("Overflow".into(), date)?;
        portfolio.add(fixed(f64::MAX, 0.04, Side::LongReceive))?;
        assert!(matches!(
            portfolio.add(Position(Vec::new())),
            Err(QSError::ValueNotSetErr(_))
        ));
        assert_eq!(portfolio.trades().len(), 1);
        portfolio.add(fixed(f64::MAX, 0.06, Side::LongReceive))?;
        let Err(error) = portfolio.compress() else {
            return Err(QSError::UnexpectedErr(
                "Principal overflow was accepted".into(),
            ));
        };
        assert!(matches!(error.root_cause(), QSError::InvalidValueErr(_)));
        assert_eq!(error.contexts(), ["compressing member 2 leg 0"]);
        assert_eq!(portfolio.legs().len(), 2);
        Ok(())
    }

    #[test]
    fn floating_spreads_combine_only_for_the_same_observation_and_curve() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let reset = Date::new(2025, 12, 30);
        let mut portfolio = Portfolio::new("Euribor".into(), reset)?;
        for (id, notional, spread, observation, discount) in [
            (0, 100.0, 0.001, reset, None),
            (1, 300.0, 0.003, reset, None),
            (1, 100.0, 0.001, start, None),
            (0, 100.0, 0.001, reset, Some(MarketIndex::ESTR)),
        ] {
            let coupon =
                FloatingRateCoupon::new(notional, spread, MarketIndex::EURIBOR3m, start, end, end)?
                    .with_fixing_date(observation);
            portfolio.add(Position(vec![Leg::new(
                id,
                vec![CashflowType::FloatingRateCoupon(coupon)],
                Currency::EUR,
                discount,
                Some(MarketIndex::EURIBOR3m),
                None,
                None,
                Side::LongReceive,
                true,
                AssetClass::FixedIncome,
                end,
                end,
            )]))?;
        }
        portfolio.compress()?;
        assert_eq!(portfolio.legs().len(), 2);
        assert_eq!(portfolio.legs()[0].cashflows().len(), 2);
        let CashflowType::FloatingRateCoupon(coupon) = &portfolio.legs()[0].cashflows()[0] else {
            return Err(QSError::ValueNotSetErr("Combined Euribor coupon".into()));
        };
        assert_eq!(coupon.fixing_date(), reset);
        assert!(coupon.fixing().is_none());
        assert_eq!(coupon.notional(), 400.0);
        assert!((coupon.spread() - 0.0025_f64).abs() < 1e-15);
        for fixing in [-0.01, 0.0, 0.05] {
            coupon.set_fixing(fixing);
            // The two spreads contribute 0.25 EUR over the quarter.
            assert!((coupon.amount()? - (100.0 * fixing + 0.25)).abs() < 1e-14);
        }
        Ok(())
    }

    #[test]
    fn loan_and_deposit_share_one_coupon_and_keep_the_original_contracts() -> TestResult {
        let start = Date::new(2026, 1, 1);
        let maturity = Date::new(2026, 4, 1);
        let loan = MakeLoan::<Recorded>::default()
            .with_identifier("Bullet loan".into())
            .with_currency(Currency::USD)
            .with_start_date(start)
            .with_maturity_date(maturity)
            .with_payment_frequency(Frequency::Quarterly)
            .with_repayment_structure(LoanRepaymentStructure::Bullet)
            .with_notional(100.0)
            .with_coupons(vec![CashflowType::fixed(0.04, DayCounter::Actual360)])
            .build()?;
        let mut portfolio = Portfolio::new("USD lending".into(), start)?;
        portfolio.add(LoanTrade::new(loan, start, Side::LongReceive))?;
        portfolio.add(deposit(start, maturity, 300.0, 0.06, Side::LongReceive)?)?;
        assert_eq!(portfolio.legs().len(), 2);
        assert!(portfolio
            .legs()
            .iter()
            .all(|leg| leg.discount_index().is_none()));

        let market = usd_market(start, 0.03);
        let pricer = fixed_income_pricer();
        let requests = [
            Request::Value,
            Request::Cashflows(false),
            Request::AccruedAmount(start, maturity),
            Request::Sensitivities,
        ];
        let separate = pricer.evaluate(&portfolio, &requests, &market)?;
        portfolio.compress()?;
        assert_eq!(portfolio.legs().len(), 1);
        let fixed_terms = |leg: &Leg<Recorded>| {
            leg.cashflows().iter().find_map(|flow| match flow {
                CashflowType::FixedRateCoupon(coupon) => {
                    Some((coupon.notional(), coupon.rate().rate().value()))
                }
                _ => None,
            })
        };
        let members = portfolio.trades();
        assert_eq!(members.len(), 2);
        assert_eq!(fixed_terms(&members[0].legs()[0]), Some((100.0, 0.04)));
        assert_eq!(fixed_terms(&members[1].legs()[0]), Some((300.0, 0.06)));
        let (principal, rate) = fixed_terms(&portfolio.legs()[0]).ok_or("missing fixed coupon")?;
        assert!((principal - 400.0).abs() < f64::EPSILON);
        assert!((rate - 0.055).abs() < 1e-14);

        let combined = pricer.evaluate(&portfolio, &requests, &market)?;
        assert_eq!(
            separate.cashflows().ok_or("member payments")?.rows().len(),
            6
        );
        assert_eq!(
            combined
                .cashflows()
                .ok_or("combined payments")?
                .rows()
                .len(),
            3
        );
        // Over 90/360, the loan earns USD 1 and the deposit USD 4.50.
        // Both advance principal today and return it at the end of the quarter.
        let growth = 1.0 + 0.03 / 4.0;
        for result in [&separate, &combined] {
            assert!((result.price().ok_or("PV")? - (405.5 / growth - 400.0)).abs() < 1e-12);
            assert!((result.accrued_amount().ok_or("interest")? - 5.5).abs() < 1e-14);
            let risk = result.sensitivities().ok_or("discount risk")?;
            assert_eq!(risk.instrument_keys(), ["SOFR"]);
            assert!((risk.exposure()[0] + 405.5 * 0.25 / (growth * growth)).abs() < 1e-12);
        }
        // A single-period par coupon equals the curve quote on the same day count.
        let par = pricer.evaluate(&portfolio, &[Request::FairRate(0)], &market)?;
        assert!((par.fair_rate().ok_or("fair rate")? - 0.03).abs() < 1e-14);
        assert!(par.price().is_none());
        Ok(())
    }

    #[test]
    fn net_deposits_with_zero_principal_preserve_interest_and_discount_risk() -> TestResult {
        let start = Date::new(2026, 1, 1);
        let maturity = Date::new(2026, 4, 1);
        let mut portfolio = Portfolio::new("Opposing deposits".into(), start)?;
        portfolio.add(deposit(start, maturity, 100.0, 0.04, Side::LongReceive)?)?;
        portfolio.add(deposit(start, maturity, 100.0, 0.06, Side::ShortPay)?)?;
        assert_eq!(portfolio.legs()[0].side(), Side::LongReceive);
        assert_eq!(portfolio.legs()[1].side(), Side::ShortPay);

        let market = usd_market(start, 0.03);
        let pricer = fixed_income_pricer();
        let requests = [
            Request::Value,
            Request::Sensitivities,
            Request::Cashflows(false),
        ];
        let before = pricer.evaluate(&portfolio, &requests, &market)?;
        portfolio.net()?;
        assert_eq!(portfolio.side(), Side::LongReceive);
        assert_eq!(portfolio.legs().len(), 1);
        let after = pricer.evaluate(&portfolio, &requests, &market)?;

        // The two advances and repayments cancel. Interest is USD 1 received less USD 1.50 paid.
        let growth = 1.0 + 0.03 / 4.0;
        for result in [&before, &after] {
            let payments = result.cashflows().ok_or("deposit payments")?;
            assert!((payments.amounts().iter().sum::<f64>() + 0.5).abs() < 1e-14);
            assert!((result.price().ok_or("PV")? + 0.5 / growth).abs() < 1e-12);
            let risk = result.sensitivities().ok_or("discount risk")?;
            assert_eq!(risk.instrument_keys(), ["SOFR"]);
            assert!((risk.exposure()[0] - 0.125 / (growth * growth)).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn swap_schedule_matches_independent_member_prices_in_two_markets() -> TestResult {
        let start = Date::new(2024, 1, 1);
        let mut portfolio = Portfolio::new("Receive fixed".into(), start)?;
        for (principal, rate) in [(1_000_000.0, 0.02), (2_000_000.0, 0.05)] {
            let swap = MakeSwap::<Recorded>::default()
                .with_identifier(format!("Swap {principal}"))
                .with_currency(Currency::USD)
                .with_market_index(MarketIndex::SOFR)
                .with_start_date(start)
                .with_maturity_date(Date::new(2025, 1, 1))
                .with_side(Side::LongReceive)
                .with_notional(principal)
                .with_fixed_rate(rate)
                .with_fixed_leg_frequency(Frequency::Semiannual)
                .with_floating_leg_frequency(Frequency::Quarterly)
                .with_rate_definition(RateDefinition::default())
                .build()?;
            portfolio.add(SwapTrade::new(swap, start, principal, Side::LongReceive))?;
        }
        let swap_pricer = DiscountedCashflowPricer::<Swap<Recorded>, SwapTrade<Recorded>>::new();
        let evaluator = Evaluator::new(HashMap::from([(
            TypeId::of::<SwapTrade<Recorded>>(),
            Box::new(swap_pricer) as Box<dyn ErasedPricer>,
        )]));
        let pricer = DiscountedCashflowPricer::<Portfolio, Portfolio>::new();
        let requests = [
            Request::Value,
            Request::Sensitivities,
            Request::AccruedAmount(Date::new(2024, 2, 1), Date::new(2024, 3, 1)),
            Request::Cashflows(true),
        ];
        assert_eq!(portfolio.legs().len(), 4);
        let mut valuations = Vec::new();
        for rate in [0.025, 0.055] {
            let market = usd_market(start, rate);
            let mut totals = PortfolioAccumulator::new(&requests)?;
            for trade in portfolio.trades() {
                let result = evaluator.evaluate(trade.as_ref(), totals.requests(), &market)?;
                totals.accumulate_trade_result(&result)?;
            }
            let members = totals.into_evaluation_results("Swaps".into())?;
            let uncompressed = pricer.evaluate(&portfolio, &requests, &market)?;
            valuations.push((market, members, uncompressed));
        }
        portfolio.compress()?;
        assert_eq!(portfolio.trades().len(), 2);
        assert_eq!(portfolio.legs().len(), 2);
        assert_eq!(portfolio.legs()[0].side(), Side::LongReceive);
        assert_eq!(portfolio.legs()[1].side(), Side::ShortPay);
        for flow in portfolio.legs()[0].cashflows() {
            if let CashflowType::FixedRateCoupon(coupon) = flow {
                assert!((coupon.notional() - 3_000_000.0).abs() < f64::EPSILON);
                assert!((coupon.rate().rate().value() - 0.04).abs() < 1e-14);
            }
        }

        for (market, members, uncompressed) in valuations {
            let compressed = pricer.evaluate(&portfolio, &requests, &market)?;
            let original = members.cashflows().ok_or("member payments")?;
            let before = uncompressed.cashflows().ok_or("separate payments")?;
            let after = compressed.cashflows().ok_or("combined payments")?;
            assert_eq!(original.amounts(), before.amounts());
            assert_eq!(original.rows().len(), 2 * after.rows().len());
            assert_eq!(after.coupon_details().iter().flatten().count(), 6);
            let expected = members.sensitivities().ok_or("member risk")?;
            assert_eq!(expected.instrument_keys(), ["SOFR"]);
            // Allow for changes in summation order on USD 3 million of principal.
            for result in [&uncompressed, &compressed] {
                assert!(
                    (result.price().ok_or("PV")? - members.price().ok_or("member PV")?).abs()
                        < 1e-8
                );
                let accrual = result.accrued_amount().ok_or("accrued interest")?;
                assert!((accrual - members.accrued_amount().ok_or("member accrual")?).abs() < 1e-8);
                let risk = result.sensitivities().ok_or("risk")?;
                assert_eq!(risk.instrument_keys(), expected.instrument_keys());
                assert!((risk.exposure()[0] - expected.exposure()[0]).abs() < 1e-7);
            }
            let member_legs = portfolio.trades().iter().flat_map(|trade| trade.legs());
            for leg in member_legs.chain(portfolio.legs()) {
                for flow in leg.cashflows() {
                    if let CashflowType::FloatingRateCoupon(coupon) = flow {
                        assert!(coupon.fixing().is_none());
                    }
                }
            }
        }
        Ok(())
    }
}
