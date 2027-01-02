use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    indices::marketindex::MarketIndex,
    instruments::cashflows::{
        coupons::{accrual_fraction, NonLinearCoupon},
        payoffops::PayoffOps,
    },
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
};

/// An [`OptionEmbeddedCoupon`] represents a cash flow that includes embedded options.
///
/// The payoff is determined by a specified payoff function. For example, this could
/// represent a floored or capped coupon, where the payoff is determined by the
/// underlying index and the specified floor or cap.
///
/// Amount is `notional * accrual_year_fraction * (payoff(fixing) + spread)`.
/// A directly supplied payoff therefore bounds the fixing before spread is
/// added. [`CashflowType::floating`](crate::instruments::cashflows::cashflowtype::CashflowType::floating)
/// converts bounds on the all-in rate to equivalent strikes on the fixing.
#[derive(Clone)]
pub struct OptionEmbeddedCoupon<T: Scalar> {
    notional: f64,
    fixing: Option<T>,
    fixing_date: Option<Date>,
    spread: T,
    index: MarketIndex,
    accrual_start_date: Date,
    accrual_end_date: Date,
    payment_date: Date,
    payoff: PayoffOps,
    day_counter: Option<DayCounter>,
}

impl<T: Scalar> OptionEmbeddedCoupon<T> {
    /// Creates a new [`OptionEmbeddedCoupon`].
    #[must_use]
    pub const fn new(
        notional: f64,
        index: MarketIndex,
        spread: T,
        accrual_start_date: Date,
        accrual_end_date: Date,
        payment_date: Date,
        payoff: PayoffOps,
    ) -> Self {
        Self {
            notional,
            fixing: None,
            fixing_date: None,
            spread,
            index,
            accrual_start_date,
            accrual_end_date,
            payment_date,
            payoff,
            day_counter: None,
        }
    }

    /// Sets the contractual reset date independently of accrual start.
    #[must_use]
    pub const fn with_fixing_date(mut self, date: Date) -> Self {
        self.fixing_date = Some(date);
        self
    }

    /// Installs the contractual reset date while resolving an existing coupon.
    pub const fn set_fixing_date(&mut self, date: Date) {
        self.fixing_date = Some(date);
    }

    /// Returns the contractual fixing date, defaulting to accrual start.
    #[must_use]
    pub fn fixing_date(&self) -> Date {
        self.fixing_date.unwrap_or(self.accrual_start_date)
    }

    /// Sets the fixing for the coupon, which is used to determine the payoff.
    #[must_use]
    pub const fn with_fixing(mut self, fixing: T) -> Self {
        self.fixing = Some(fixing);
        self
    }

    /// Replaces the fixing used by the coupon payoff.
    ///
    /// This mutable form is used by pricers after they resolve a historical
    /// fixing or a forward projection from market data.
    pub const fn set_fixing(&mut self, fixing: T) {
        self.fixing = Some(fixing);
    }

    /// Returns the spread applied to this coupon.
    pub const fn spread(&self) -> T {
        self.spread
    }

    /// Returns the fixing value if set.
    pub const fn fixing(&self) -> Option<T> {
        self.fixing
    }

    /// Returns the market index associated with this coupon.
    pub const fn market_index(&self) -> &MarketIndex {
        &self.index
    }

    /// Returns the payoff operations.
    pub const fn payoff_ops(&self) -> &PayoffOps {
        &self.payoff
    }

    /// Overrides contractual interest accrual independently of the index quote.
    #[must_use]
    pub const fn with_day_counter(mut self, day_counter: DayCounter) -> Self {
        self.day_counter = Some(day_counter);
        self
    }

    /// Returns the explicit accrual basis or the index's default basis.
    ///
    /// # Errors
    /// Propagates unavailable index conventions when no override was supplied.
    pub fn day_counter(&self) -> Result<DayCounter> {
        self.day_counter.map_or_else(
            || {
                Ok(self
                    .index
                    .rate_index_details()?
                    .rate_definition()
                    .day_counter())
            },
            Ok,
        )
    }

    /// Returns the contractual principal used by this coupon.
    #[must_use]
    pub const fn notional(&self) -> f64 {
        self.notional
    }

    /// Returns the contractual accrual start date.
    #[must_use]
    pub const fn accrual_start_date(&self) -> Date {
        self.accrual_start_date
    }

    /// Returns the contractual accrual end date.
    #[must_use]
    pub const fn accrual_end_date(&self) -> Date {
        self.accrual_end_date
    }

    /// Returns the contractual payment date.
    #[must_use]
    pub const fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl OptionEmbeddedCoupon<f64> {
    /// Returns the amount of the coupon (calculated from accrued amount).
    ///
    /// # Errors
    ///
    /// Returns an error if the accrued amount calculation fails.
    pub fn amount(&self) -> Result<f64> {
        self.accrued_amount(self.accrual_start_date, self.accrual_end_date)
    }
}

impl OptionEmbeddedCoupon<Recorded> {
    /// Returns the amount of the coupon (calculated from accrued amount).
    ///
    /// # Errors
    ///
    /// Returns an error if the accrued amount calculation fails.
    pub fn amount(&self) -> Result<Recorded> {
        self.accrued_amount(self.accrual_start_date, self.accrual_end_date)
    }
}

impl NonLinearCoupon<f64> for OptionEmbeddedCoupon<f64> {
    fn accrual_end_date(&self) -> Date {
        self.accrual_end_date
    }

    fn accrual_start_date(&self) -> Date {
        self.accrual_start_date
    }

    /// Calculates the coupon accrual at the requested date.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<f64> {
        let year_fraction = accrual_fraction(
            self.day_counter()?,
            self.accrual_start_date,
            self.accrual_end_date,
            start_date,
            end_date,
        )?;
        if year_fraction == 0.0 {
            return Ok(0.0);
        }
        let fixing = self
            .fixing
            .ok_or_else(|| QSError::NotFoundErr("Fixing not set".into()))?;

        let resuling_rate = self.payoff.eval(fixing)?;
        let coupon_rate = self.spread + resuling_rate;
        Ok(coupon_rate * (year_fraction * self.notional))
    }

    fn notional(&self) -> f64 {
        self.notional
    }

    fn payoff_description(&self) -> PayoffOps {
        self.payoff.clone()
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl NonLinearCoupon<Recorded> for OptionEmbeddedCoupon<Recorded> {
    fn accrual_end_date(&self) -> Date {
        self.accrual_end_date
    }

    fn accrual_start_date(&self) -> Date {
        self.accrual_start_date
    }

    /// Calculates the coupon accrual at the requested date.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<Recorded> {
        let year_fraction = accrual_fraction(
            self.day_counter()?,
            self.accrual_start_date,
            self.accrual_end_date,
            start_date,
            end_date,
        )?;
        if year_fraction == 0.0 {
            return Ok(Recorded::zero());
        }
        let fixing = self
            .fixing
            .ok_or_else(|| QSError::NotFoundErr("Fixing not set".into()))?;

        let resuling_rate = self.payoff.eval(fixing)?;
        let coupon_rate: Recorded = self.spread + resuling_rate;
        Ok(coupon_rate * Recorded::new(year_fraction * self.notional))
    }

    fn notional(&self) -> f64 {
        self.notional
    }

    fn payoff_description(&self) -> PayoffOps {
        self.payoff.clone()
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl From<OptionEmbeddedCoupon<f64>> for OptionEmbeddedCoupon<Recorded> {
    /// Records the optional fixing and the decimal spread added after
    /// evaluating the payoff. The payoff, index, notional, accrual basis
    /// and fixing, accrual and payment dates remain unchanged.
    fn from(value: OptionEmbeddedCoupon<f64>) -> Self {
        Self {
            notional: value.notional,
            fixing: value.fixing.map(Recorded::new),
            spread: Recorded::new(value.spread.value()),
            index: value.index,
            accrual_start_date: value.accrual_start_date,
            accrual_end_date: value.accrual_end_date,
            payment_date: value.payment_date,
            payoff: value.payoff,
            day_counter: value.day_counter,
            fixing_date: value.fixing_date,
        }
    }
}

impl From<OptionEmbeddedCoupon<Recorded>> for OptionEmbeddedCoupon<f64> {
    /// Extracts the optional fixing and spread without their derivatives.
    /// The coupon still applies the payoff to the fixing before adding the
    /// spread. The index, notional, day count and all contractual dates stay fixed.
    fn from(value: OptionEmbeddedCoupon<Recorded>) -> Self {
        Self {
            notional: value.notional,
            fixing: value.fixing.map(|fixing| fixing.value()),
            spread: value.spread.value(),
            index: value.index,
            accrual_start_date: value.accrual_start_date,
            accrual_end_date: value.accrual_end_date,
            payment_date: value.payment_date,
            payoff: value.payoff,
            day_counter: value.day_counter,
            fixing_date: value.fixing_date,
        }
    }
}
