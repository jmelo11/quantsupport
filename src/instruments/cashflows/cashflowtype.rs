use crate::{
    ad::{scalar::Scalar, Recorded},
    indices::marketindex::MarketIndex,
    instruments::cashflows::{
        cashflow::SimpleCashflow, coupons::LinearCoupon, fixedratecoupon::FixedRateCoupon,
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
#[derive(Clone, serde::Serialize, serde::Deserialize)]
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
    /// Borrow the native fixed or floating coupon for rate and accrual calculations.
    ///
    /// Principal exchanges, fees and option payoffs have different economics
    /// and return `None`. Borrowing keeps the original dates and fixings intact.
    #[must_use]
    pub fn linear_coupon(&self) -> Option<&dyn LinearCoupon<T>> {
        match self {
            Self::FixedRateCoupon(coupon) => Some(coupon),
            Self::FloatingRateCoupon(coupon) => Some(coupon),
            _ => None,
        }
    }

    /// Creates a fixed coupon template for a schedule-generating builder.
    ///
    /// The annual decimal rate accrues as simple interest on the contractual
    /// day count. The schedule supplies the notional and accrual dates.
    #[must_use]
    pub fn fixed(rate: f64, day_counter: DayCounter) -> Self {
        let date = Date::new(1970, 1, 1);
        Self::FixedRateCoupon(FixedRateCoupon::new(
            1.0,
            Box::new(InterestRate::from_rate_definition(
                T::scalar(rate),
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
    /// count and the schedule builder supplies notional and dates.
    ///
    /// # Errors
    /// Returns the index error when the market index lacks interest rate conventions.
    pub fn floating(
        index: MarketIndex,
        spread: f64,
        floor: Option<f64>,
        cap: Option<f64>,
    ) -> Result<Self> {
        let date = Date::new(1970, 1, 1);
        if floor.is_none() && cap.is_none() {
            return Ok(Self::FloatingRateCoupon(FloatingRateCoupon::new(
                1.0,
                T::scalar(spread),
                index,
                date,
                date,
                date,
            )?));
        }
        let day_counter = index.rate_index_details()?.rate_definition().day_counter();
        // The embedded payoff operates on the fixing before the spread is added.
        let capped = cap.map_or(PayoffOps::Index, |upper| {
            PayoffOps::Min(
                Box::new(PayoffOps::Index),
                Box::new(PayoffOps::Const(upper - spread)),
            )
        });
        let payoff = if let Some(lower) = floor {
            PayoffOps::Max(Box::new(capped), Box::new(PayoffOps::Const(lower - spread)))
        } else {
            capped
        };
        Ok(Self::OptionEmbeddedCoupon(
            OptionEmbeddedCoupon::new(1.0, index, T::scalar(spread), date, date, date, payoff)
                .with_day_counter(day_counter),
        ))
    }

    /// Validates that this cashflow can serve as a coupon template.
    ///
    /// # Errors
    /// Rejects non-coupon variants, non-finite rates, and invalid payoff bounds.
    pub fn validate_coupon(&self) -> Result<()> {
        let rate_or_spread = if let Some(coupon) = self.linear_coupon() {
            coupon.fixed_rate_or_spread()
        } else if let Self::OptionEmbeddedCoupon(coupon) = self {
            validate_coupon_payoff(coupon.payoff_ops())?;
            coupon.spread()
        } else {
            return Err(QSError::InvalidValueErr(
                "Coupon schedules require coupon cashflows".into(),
            ));
        };
        if !rate_or_spread.value().is_finite() {
            return Err(QSError::InvalidValueErr(
                "Coupon rates and spreads must be finite".into(),
            ));
        }
        Ok(())
    }

    /// Rebinds a coupon template to a generated accrual period and notional.
    ///
    /// Fixed rate conventions are preserved unless explicitly overridden.
    /// Fixings are deliberately cleared for the new accrual period.
    ///
    /// # Errors
    /// Rejects invalid coupon templates, notionals, or accrual dates.
    pub fn for_period(
        &self,
        notional: f64,
        start: Date,
        end: Date,
        payment: Date,
        fixed_definition: Option<RateDefinition>,
    ) -> Result<Self> {
        self.validate_coupon()?;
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

/// Builds a fixed-rate coupon and validates its terms.
///
/// # Errors
/// Returns an error when the coupon terms fail validation.
pub fn fixed_cashflow<T: Scalar>(
    notional: f64,
    rate: InterestRate<T>,
    start: Date,
    end: Date,
    payment: Date,
) -> Result<CashflowType<T>> {
    let coupon = CashflowType::FixedRateCoupon(FixedRateCoupon::new(
        notional,
        Box::new(rate),
        start,
        end,
        payment,
    ));
    coupon.validate_coupon()?;
    Ok(coupon)
}

/// Builds a floating-rate coupon with optional floor and cap and validates its terms.
///
/// # Errors
/// Returns an error for missing interest rate conventions, invalid coupon
/// terms or an unexpected template variant.
#[allow(clippy::too_many_arguments)]
pub fn floating_cashflow<T: Scalar>(
    notional: f64,
    index: MarketIndex,
    spread: T,
    floor: Option<f64>,
    cap: Option<f64>,
    start: Date,
    end: Date,
    payment: Date,
) -> Result<CashflowType<T>> {
    let template = CashflowType::<T>::floating(index.clone(), spread.value(), floor, cap)?;
    template.validate_coupon()?;
    Ok(match template {
        CashflowType::FloatingRateCoupon(_) => CashflowType::FloatingRateCoupon(
            FloatingRateCoupon::new(notional, spread, index, start, end, payment)?,
        ),
        CashflowType::OptionEmbeddedCoupon(coupon) => {
            CashflowType::OptionEmbeddedCoupon(OptionEmbeddedCoupon::new(
                notional,
                index,
                spread,
                start,
                end,
                payment,
                coupon.payoff_ops().clone(),
            ))
        }
        _ => {
            return Err(QSError::UnexpectedErr(
                "Floating template is not a coupon".into(),
            ))
        }
    })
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
        indices::marketindex::MarketIndex,
        instruments::cashflows::cashflow::SimpleCashflow,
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
    fn coupon_templates_use_existing_cashflow_variants() -> Result<()> {
        let coupon =
            CashflowType::<f64>::floating(MarketIndex::SOFR, 0.01, Some(0.02), Some(0.05))?;
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2027, 1, 1);
        let CashflowType::OptionEmbeddedCoupon(mut rebound) =
            coupon.for_period(100.0, start, end, end, None)?
        else {
            panic!("Expected the existing option-embedded coupon");
        };
        rebound.set_fixing(0.08);
        assert!((rebound.amount()? - 100.0 * 0.05 * 365.0 / 360.0).abs() < 1.0e-12);
        assert!(CashflowType::<f64>::fixed(f64::NAN, DayCounter::Actual365)
            .validate_coupon()
            .is_err());
        assert!(
            CashflowType::<f64>::floating(MarketIndex::SOFR, 0.0, Some(0.06), Some(0.02))?
                .validate_coupon()
                .is_err()
        );
        assert!(
            CashflowType::<f64>::Redemption(SimpleCashflow::new(100.0, end))
                .validate_coupon()
                .is_err()
        );
        Ok(())
    }
}
