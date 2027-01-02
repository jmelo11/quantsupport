//! Contractual cashflow variants and coupon terms for payment schedules.

use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    indices::marketindex::MarketIndex,
    instruments::cashflows::{
        cashflow::SimpleCashflow, fixedratecoupon::FixedRateCoupon,
        floatingratecoupon::FloatingRateCoupon, optionembeddedcashflow::OptionEmbeddedCashflow,
        optionembeddedcoupon::OptionEmbeddedCoupon, payoffops::PayoffOps,
    },
    rates::{
        compounding::Compounding,
        interestrate::{InterestRate, RateDefinition},
    },
    time::{date::Date, daycounter::DayCounter, enums::Frequency},
    utils::errors::{QSError, Result},
};

/// An enumeration representing different types of cash flows that can occur in financial instruments.
#[derive(Clone)]
pub enum CashflowType<T: Scalar> {
    /// A fixed rate coupon, where the cash flow is determined by a fixed interest rate applied to the notional amount.
    FixedRateCoupon(FixedRateCoupon<T>),
    /// A floating rate coupon, where the cash flow is determined by a variable interest rate (often linked to an index) applied to the notional amount.
    FloatingRateCoupon(FloatingRateCoupon<T>),
    /// An option-embedded coupon, where the cash flow is determined by a payoff function that may include optionality features (e.g., caps, floors).
    OptionEmbeddedCoupon(OptionEmbeddedCoupon<T>),
    /// A simple cash flow representing a redemption of the notional amount at a given time.
    Redemption(SimpleCashflow<f64>),
    /// A simple cash flow representing a disbursement of the notional amount at the start of the instrument.
    Disbursement(SimpleCashflow<f64>),
    /// Constant amount
    ConstantAmount(SimpleCashflow<f64>),
    /// An option-embedded cash flow, where the cash flow is determined by a payoff function that may include optionality features (e.g., caps, floors).
    OptionEmbeddedCashflow(OptionEmbeddedCashflow<T>),
}

impl<T: Scalar> CashflowType<T> {
    /// Creates a fixed coupon template for a schedule-generating builder.
    ///
    /// The annual decimal rate accrues as simple interest on the contractual
    /// day count. A recorded rate keeps its sensitivities. Use [`Self::for_period`]
    /// to supply the notional, accrual dates and payment date.
    #[must_use]
    pub fn fixed(rate: impl Into<T>, day_counter: DayCounter) -> Self {
        let date = Date::new(1970, 1, 1);
        Self::FixedRateCoupon(FixedRateCoupon::new(
            1.0,
            Box::new(InterestRate::from_rate_definition(
                rate.into(),
                RateDefinition::new(day_counter, Compounding::Simple, Frequency::Annual),
            )),
            date,
            date,
            date,
        ))
    }

    /// Creates a floating coupon template, with optional all-in rate bounds.
    ///
    /// Spread, floor and cap are annual decimal rates. Bounds apply to the sum
    /// of the index fixing and the spread. The index supplies the initial day
    /// count. [`Self::for_period`] supplies the notional and dates.
    ///
    /// The contractual strikes on the fixing are set at construction using
    /// the supplied spread. A recorded spread remains additive to the payoff,
    /// so its sensitivity holds these strikes fixed.
    ///
    /// # Errors
    /// Returns the index error when the market index lacks interest rate conventions.
    pub fn floating(
        index: MarketIndex,
        spread: impl Into<T>,
        floor: Option<f64>,
        cap: Option<f64>,
    ) -> Result<Self> {
        let date = Date::new(1970, 1, 1);
        let spread = spread.into();
        if floor.is_none() && cap.is_none() {
            return Ok(Self::FloatingRateCoupon(FloatingRateCoupon::new(
                1.0, spread, index, date, date, date,
            )?));
        }
        let day_counter = index.rate_index_details()?.rate_definition().day_counter();
        // The embedded payoff operates on the fixing before the spread is added.
        let initial_spread = spread.value();
        let capped = cap.map_or(PayoffOps::Index, |upper| {
            PayoffOps::Min(
                Box::new(PayoffOps::Index),
                Box::new(PayoffOps::Const(upper - initial_spread)),
            )
        });
        let payoff = if let Some(lower) = floor {
            PayoffOps::Max(
                Box::new(capped),
                Box::new(PayoffOps::Const(lower - initial_spread)),
            )
        } else {
            capped
        };
        Ok(Self::OptionEmbeddedCoupon(
            OptionEmbeddedCoupon::new(1.0, index, spread, date, date, date, payoff)
                .with_day_counter(day_counter),
        ))
    }

    /// Returns the index required to project a coupon, or `None` for a fixed rate.
    ///
    /// # Errors
    /// Rejects principal payments, nonfinite rates or spreads, and invalid payoff bounds.
    pub fn coupon_projection_index(&self) -> Result<Option<&MarketIndex>> {
        validate_coupon(self)?;
        Ok(match self {
            Self::FloatingRateCoupon(coupon) => Some(coupon.market_index()),
            Self::OptionEmbeddedCoupon(coupon) => Some(coupon.market_index()),
            _ => None,
        })
    }

    /// Builds a coupon for one accrual period on the outstanding principal.
    ///
    /// The new coupon starts without a fixing. The optional rate definition
    /// overrides the fixed coupon's conventions and leaves floating terms unchanged.
    ///
    /// # Errors
    /// Rejects invalid coupon terms, nonpositive or nonfinite principal,
    /// an end date on or before the start date, or payment before accrual ends.
    pub fn for_period(
        &self,
        notional: f64,
        start: Date,
        end: Date,
        payment: Date,
        fixed_definition: Option<RateDefinition>,
    ) -> Result<Self> {
        validate_coupon(self)?;
        if !notional.is_finite() || notional <= 0.0 || end <= start || payment < end {
            return Err(QSError::InvalidValueErr(
                "Invalid coupon notional or accrual period".into(),
            ));
        }
        Ok(match self {
            Self::FixedRateCoupon(coupon) => Self::FixedRateCoupon(FixedRateCoupon::new(
                notional,
                Box::new(fixed_definition.map_or_else(
                    || *coupon.rate(),
                    |definition| {
                        InterestRate::from_rate_definition(coupon.rate().rate(), definition)
                    },
                )),
                start,
                end,
                payment,
            )),
            Self::FloatingRateCoupon(coupon) => {
                let mut result = FloatingRateCoupon::new(
                    notional,
                    coupon.spread(),
                    coupon.market_index().clone(),
                    start,
                    end,
                    payment,
                )?
                .with_day_counter(coupon.day_counter());
                if let Some(conventions) = coupon.overnight_conventions() {
                    result.set_overnight_conventions(conventions.clone())?;
                }
                Self::FloatingRateCoupon(result)
            }
            Self::OptionEmbeddedCoupon(coupon) => Self::OptionEmbeddedCoupon(
                OptionEmbeddedCoupon::new(
                    notional,
                    coupon.market_index().clone(),
                    coupon.spread(),
                    start,
                    end,
                    payment,
                    coupon.payoff_ops().clone(),
                )
                .with_day_counter(coupon.day_counter()?),
            ),
            _ => {
                return Err(QSError::InvalidValueErr(
                    "Expected a coupon cashflow".into(),
                ))
            }
        })
    }
}

/// Validates that this cashflow can serve as a coupon template.
///
/// # Errors
/// Rejects non-coupon variants, non-finite rates, and invalid payoff bounds.
fn validate_coupon<T: Scalar>(cashflow: &CashflowType<T>) -> Result<()> {
    let rate = match cashflow {
        CashflowType::FixedRateCoupon(coupon) => coupon.rate().rate().value(),
        CashflowType::FloatingRateCoupon(coupon) => coupon.spread().value(),
        CashflowType::OptionEmbeddedCoupon(coupon) => {
            validate_coupon_payoff(coupon.payoff_ops())?;
            coupon.spread().value()
        }
        _ => {
            return Err(QSError::InvalidValueErr(
                "Coupon schedules require coupon cashflows".into(),
            ))
        }
    };
    if !rate.is_finite() {
        return Err(QSError::InvalidValueErr(
            "Coupon rates and spreads must be finite".into(),
        ));
    }
    Ok(())
}

/// Validates finite payoff constants and consistent nested coupon bounds.
fn validate_coupon_payoff(payoff: &PayoffOps) -> Result<()> {
    match payoff {
        PayoffOps::Const(value) if !value.is_finite() => Err(QSError::InvalidValueErr(
            "Coupon payoff bounds must be finite".into(),
        )),
        PayoffOps::Max(inner, lower) => {
            if let (PayoffOps::Min(_, upper), PayoffOps::Const(floor)) = (&**inner, &**lower) {
                if let PayoffOps::Const(cap) = &**upper {
                    if floor > cap {
                        return Err(QSError::InvalidValueErr(
                            "Coupon floor cannot exceed cap".into(),
                        ));
                    }
                }
            }
            validate_coupon_payoff(inner)?;
            validate_coupon_payoff(lower)
        }
        PayoffOps::Min(left, right)
        | PayoffOps::Times(left, right)
        | PayoffOps::Plus(left, right)
        | PayoffOps::Minus(left, right) => {
            validate_coupon_payoff(left)?;
            validate_coupon_payoff(right)
        }
        _ => Ok(()),
    }
}

impl From<CashflowType<f64>> for CashflowType<Recorded> {
    fn from(value: CashflowType<f64>) -> Self {
        match value {
            CashflowType::FixedRateCoupon(coupon) => Self::FixedRateCoupon(coupon.into()),
            CashflowType::FloatingRateCoupon(coupon) => Self::FloatingRateCoupon(coupon.into()),
            CashflowType::OptionEmbeddedCoupon(coupon) => Self::OptionEmbeddedCoupon(coupon.into()),
            CashflowType::Redemption(cashflow) => Self::Redemption(cashflow),
            CashflowType::Disbursement(cashflow) => Self::Disbursement(cashflow),
            CashflowType::ConstantAmount(cashflow) => Self::ConstantAmount(cashflow),
            CashflowType::OptionEmbeddedCashflow(cashflow) => {
                Self::OptionEmbeddedCashflow(cashflow.into())
            }
        }
    }
}

impl From<CashflowType<Recorded>> for CashflowType<f64> {
    fn from(value: CashflowType<Recorded>) -> Self {
        match value {
            CashflowType::FixedRateCoupon(coupon) => Self::FixedRateCoupon(coupon.into()),
            CashflowType::FloatingRateCoupon(coupon) => Self::FloatingRateCoupon(coupon.into()),
            CashflowType::OptionEmbeddedCoupon(coupon) => Self::OptionEmbeddedCoupon(coupon.into()),
            CashflowType::Redemption(cashflow) => Self::Redemption(cashflow),
            CashflowType::Disbursement(cashflow) => Self::Disbursement(cashflow),
            CashflowType::ConstantAmount(cashflow) => Self::ConstantAmount(cashflow),
            CashflowType::OptionEmbeddedCashflow(cashflow) => {
                Self::OptionEmbeddedCashflow(cashflow.into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CashflowType;
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
        },
        indices::marketindex::MarketIndex,
        instruments::cashflows::cashflow::{Cashflow, SimpleCashflow},
        time::{date::Date, daycounter::DayCounter},
        utils::errors::{QSError, Result},
    };

    #[test]
    fn floating_templates_require_a_rate_index_with_or_without_bounds() {
        for cap in [None, Some(0.05)] {
            let index = MarketIndex::Equity("SPX".into());
            assert!(matches!(
                CashflowType::<f64>::floating(index, 0.01, None, cap),
                Err(QSError::InvalidValueErr(_))
            ));
        }
    }

    #[test]
    fn floating_coupon_retains_spread_sensitivity_and_payment_date() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let spread = Recorded::new(0.01);
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let payment = Date::new(2026, 4, 3);
        let template =
            CashflowType::<Recorded>::floating(MarketIndex::EURIBOR3m, spread, None, None)?;
        let CashflowType::FloatingRateCoupon(coupon) =
            template.for_period(100.0, start, end, payment, None)?
        else {
            return Err(QSError::InvalidValueErr(
                "Expected a floating coupon".into(),
            ));
        };
        assert_eq!(coupon.payment_date(), payment);
        coupon.set_fixing(Recorded::from(0.03));
        coupon.amount()?.differentiate()?;
        // A unit spread change earns the principal times 90/360, excluding the payment lag.
        assert!((spread.derivative()?.value() - 25.0).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn bounded_coupons_only_respond_to_fixings_inside_the_collar() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let template =
            CashflowType::<Recorded>::floating(MarketIndex::SOFR, 0.01, Some(0.02), Some(0.05))?;
        let CashflowType::OptionEmbeddedCoupon(mut coupon) =
            template.for_period(100.0, start, end, end, None)?
        else {
            return Err(QSError::InvalidValueErr(
                "Expected a collared coupon".into(),
            ));
        };
        // Below the floor and above the cap the interest is independent of the fixing.
        for (rate, interest, sensitivity) in
            [(0.00, 0.50, 0.0), (0.02, 0.75, 25.0), (0.08, 1.25, 0.0)]
        {
            let fixing = Recorded::new(rate);
            coupon.set_fixing(fixing);
            let amount = coupon.amount()?;
            assert!((amount.value() - interest).abs() < 1e-12);
            amount.differentiate()?;
            assert!((fixing.derivative()?.value() - sensitivity).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn coupon_periods_reject_invalid_contractual_terms() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        for template in [
            CashflowType::<f64>::fixed(f64::NAN, DayCounter::Actual365),
            CashflowType::floating(MarketIndex::SOFR, f64::INFINITY, None, None)?,
            CashflowType::floating(MarketIndex::SOFR, 0.0, Some(0.06), Some(0.02))?,
            CashflowType::floating(MarketIndex::SOFR, 0.0, Some(f64::NAN), None)?,
            CashflowType::Redemption(SimpleCashflow::new(100.0, end)),
        ] {
            assert!(matches!(
                template.for_period(100.0, start, end, end, None),
                Err(QSError::InvalidValueErr(_))
            ));
        }
        Ok(())
    }
}
