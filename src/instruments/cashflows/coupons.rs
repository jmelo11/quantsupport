//! Coupon accrual and the contractual terms shared by compressible coupons.

use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    indices::marketindex::MarketIndex,
    instruments::{
        cashflows::{
            cashflow::Cashflow, fixedratecoupon::FixedRateCoupon,
            floatingratecoupon::FloatingRateCoupon, optionembeddedcoupon::OptionEmbeddedCoupon,
            payoffops::PayoffOps,
        },
        rates::oisconventions::OvernightCouponConventions,
    },
    rates::interestrate::RateDefinition,
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
};

/// A [`LinearCoupon`] is a type of [`Cashflow`] that represents a periodic payment.
///
/// In addition to the amount and payment date, a coupon also has an accrual period defined by a start and end date,
/// and can calculate the accrued amount for a given period.
pub trait LinearCoupon<T>: Cashflow<T>
where
    T: Scalar,
{
    /// Returns earned interest in the overlap of `[start_date, end_date)` and
    /// the contractual coupon period. Empty overlaps return zero.
    ///
    /// Accrual is the difference of cumulative amounts measured from the coupon
    /// start, so adjacent windows reconcile even for non-additive day counts.
    /// Floating observations must be resolved for nonzero accrual.
    ///
    /// ## Errors
    /// Returns an error if the accrued amount cannot be calculated.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<T>;

    /// Returns the accrual start date.
    fn accrual_start_date(&self) -> Date;

    /// Returns the accrual end date.
    fn accrual_end_date(&self) -> Date;

    /// Returns the notional amount associated with this coupon.
    fn notional(&self) -> f64;
}

/// A [`NonLinearCoupon`] is a coupon that contains some optionality.
pub trait NonLinearCoupon<T> {
    /// Returns the payoff computation tree.
    fn payoff_description(&self) -> PayoffOps;

    /// Returns earned interest in the overlap of `[start_date, end_date)` and
    /// the contractual coupon period. Empty overlaps return zero.
    ///
    /// Accrual is the difference of cumulative amounts measured from the coupon
    /// start, so adjacent windows reconcile even for non-additive day counts.
    /// Floating observations must be resolved for nonzero accrual.
    ///
    /// # Errors
    /// Returns an error if the accrued amount cannot be calculated.
    fn accrued_amount(&self, start_date: Date, end_date: Date) -> Result<T>;

    /// Returns the accrual start date.
    fn accrual_start_date(&self) -> Date;

    /// Returns the accrual end date.
    fn accrual_end_date(&self) -> Date;

    /// Returns the notional amount associated with this coupon.
    fn notional(&self) -> f64;

    /// Returns the payment date of the coupon.
    fn payment_date(&self) -> Date;
}

/// Terms that must agree to combine coupons within one payment leg.
///
/// The key excludes notional and any rate or spread that can be weighted by
/// notional. It snapshots supplied fixings so a later reset leaves the key
/// unchanged. Keys containing recorded observations belong to that recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CouponKey<'a> {
    accrual_start: Date,
    accrual_end: Date,
    payment_date: Date,
    terms: CouponTerms<'a>,
}

/// Rate conventions and observations that determine the coupon payoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CouponTerms<'a> {
    Fixed(RateDefinition),
    Floating {
        index: &'a MarketIndex,
        day_counter: DayCounter,
        fixing_date: Date,
        fixing: Option<CouponQuote>,
        overnight: Option<&'a OvernightCouponConventions>,
        compounded_spread: Option<CouponQuote>,
    },
    OptionEmbedded {
        index: &'a MarketIndex,
        day_counter: DayCounter,
        fixing_date: Date,
        fixing: Option<CouponQuote>,
        payoff: &'a PayoffOps,
        spread: CouponQuote,
    },
}

/// Independent observations may have equal values and different sensitivities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CouponQuote {
    Constant(u64),
    Recorded(u64, usize),
}

impl CouponQuote {
    fn new(quote: impl Into<Recorded>) -> Result<Self> {
        let quote = quote.into();
        // Comparisons preserve replay guards for active observations.
        if !(quote > f64::NEG_INFINITY && quote < f64::INFINITY) {
            return Err(QSError::InvalidValueErr(
                "Nonfinite contractual quote".into(),
            ));
        }
        match quote.identity() {
            Some((recording, observation)) => Ok(Self::Recorded(recording, observation)),
            None => Ok(Self::Constant(quote.value().to_bits())),
        }
    }
}

impl<'a> CouponKey<'a> {
    fn new(
        accrual_start: Date,
        accrual_end: Date,
        payment_date: Date,
        terms: CouponTerms<'a>,
    ) -> Result<Self> {
        if accrual_start >= accrual_end {
            return Err(QSError::InvalidValueErr(
                "Invalid coupon accrual period".into(),
            ));
        }
        Ok(Self {
            accrual_start,
            accrual_end,
            payment_date,
            terms,
        })
    }

    /// Returns whether compression weights the fixed rate or additive floating
    /// spread by notional. Other spreads must agree across the entire group.
    #[must_use]
    pub const fn weights_rate(&self) -> bool {
        matches!(
            self.terms,
            CouponTerms::Fixed(_)
                | CouponTerms::Floating {
                    compounded_spread: None,
                    ..
                }
        )
    }
}

impl<T: Scalar> FixedRateCoupon<T> {
    /// Groups fixed coupons with the same dates and rate conventions.
    ///
    /// # Errors
    /// Rejects an empty or reversed accrual period.
    pub fn compression_key(&self) -> Result<CouponKey<'_>> {
        CouponKey::new(
            self.accrual_start_date(),
            self.accrual_end_date(),
            self.payment_date(),
            CouponTerms::Fixed(self.rate().rate_definition()),
        )
    }
}

impl<T: Scalar + Into<Recorded>> FloatingRateCoupon<T> {
    /// Matches the contractual reset, supplied fixing and overnight observations.
    /// A spread compounded inside the daily factors must agree exactly.
    ///
    /// # Errors
    /// Rejects invalid accrual periods and nonfinite fixings or compounded spreads.
    ///
    /// # Panics
    /// Panics if a writer has poisoned the fixing lock.
    pub fn compression_key(&self) -> Result<CouponKey<'_>> {
        let overnight = self.overnight_conventions();
        let compounded_spread =
            if overnight.is_some_and(OvernightCouponConventions::compound_spread_daily) {
                Some(CouponQuote::new(self.spread())?)
            } else {
                None
            };
        CouponKey::new(
            self.accrual_start_date(),
            self.accrual_end_date(),
            self.payment_date(),
            CouponTerms::Floating {
                index: self.market_index(),
                day_counter: self.day_counter(),
                fixing_date: self.fixing_date(),
                fixing: self.fixing().map(CouponQuote::new).transpose()?,
                overnight,
                compounded_spread,
            },
        )
    }
}

impl<T: Scalar + Into<Recorded>> OptionEmbeddedCoupon<T> {
    /// Matches the complete payoff expression, supplied fixing and contractual
    /// spread so that each cap and floor keeps its own strike.
    ///
    /// # Errors
    /// Rejects invalid periods, payoff bounds, nonfinite fixings or spreads and
    /// unavailable accrual conventions.
    pub fn compression_key(&self) -> Result<CouponKey<'_>> {
        self.payoff_ops().validate_coupon_bounds()?;
        CouponKey::new(
            self.accrual_start_date(),
            self.accrual_end_date(),
            self.payment_date(),
            CouponTerms::OptionEmbedded {
                index: self.market_index(),
                day_counter: self.day_counter()?,
                fixing_date: self.fixing_date(),
                fixing: self.fixing().map(CouponQuote::new).transpose()?,
                payoff: self.payoff_ops(),
                spread: CouponQuote::new(self.spread())?,
            },
        )
    }
}

/// Returns the year fraction earned during the overlap of `[start, end)`
/// with the coupon period.
///
/// Measuring both cumulative fractions from `coupon_start` ensures adjacent
/// windows reconcile even for non-additive day counts.
///
/// # Errors
/// Rejects reversed request/contract dates and invalid day-count increments.
pub fn accrual_fraction(
    day_counter: DayCounter,
    coupon_start: Date,
    coupon_end: Date,
    start: Date,
    end: Date,
) -> Result<f64> {
    if end < start || coupon_end < coupon_start {
        return Err(QSError::InvalidValueErr(
            "Accrual end must not precede start".into(),
        ));
    }
    let left = start.max(coupon_start);
    let right = end.min(coupon_end);
    if right <= left {
        return Ok(0.0);
    }
    let fraction = day_counter.year_fraction(coupon_start, right)
        - day_counter.year_fraction(coupon_start, left);
    if !fraction.is_finite() || fraction < 0.0 {
        return Err(QSError::InvalidValueErr(
            "Invalid contractual accrual fraction".into(),
        ));
    }
    Ok(fraction)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{LinearCoupon, NonLinearCoupon};
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
        },
        indices::marketindex::MarketIndex,
        instruments::{
            cashflows::{
                cashflow::Cashflow, fixedratecoupon::FixedRateCoupon,
                floatingratecoupon::FloatingRateCoupon, optionembeddedcoupon::OptionEmbeddedCoupon,
                payoffops::PayoffOps,
            },
            rates::oisconventions::OvernightCouponConventions,
        },
        rates::{compounding::Compounding, interestrate::InterestRate},
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    fn fixed(basis: DayCounter) -> FixedRateCoupon<f64> {
        FixedRateCoupon::new(
            1_000.0,
            Box::new(InterestRate::new(
                0.06,
                Compounding::Simple,
                Frequency::Annual,
                basis,
            )),
            Date::new(2026, 1, 31),
            Date::new(2026, 3, 31),
            Date::new(2026, 4, 5),
        )
    }

    #[test]
    fn fixed_keys_preserve_conventions_and_exclude_notional_and_rate() -> Result<()> {
        let original = fixed(DayCounter::Actual365);
        let other = |frequency, end| {
            FixedRateCoupon::new(
                300.0,
                Box::new(InterestRate::new(
                    0.03,
                    Compounding::Simple,
                    frequency,
                    DayCounter::Actual365,
                )),
                original.accrual_start_date(),
                end,
                original.payment_date(),
            )
        };
        let key = original.compression_key()?;
        let keys = HashSet::from([key]);
        let end = original.accrual_end_date();
        assert!(key.weights_rate());
        assert!(keys.contains(&other(Frequency::Annual, end).compression_key()?));
        assert!(!keys.contains(&other(Frequency::Monthly, end).compression_key()?));
        assert!(!keys.contains(&fixed(DayCounter::Thirty360).compression_key()?));
        assert!(matches!(
            other(Frequency::Annual, original.accrual_start_date()).compression_key(),
            Err(QSError::InvalidValueErr(_))
        ));
        Ok(())
    }

    #[test]
    fn fixing_keys_preserve_each_recorded_observation() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let coupon = FloatingRateCoupon::new(
            100.0,
            Recorded::constant(0.01),
            MarketIndex::EURIBOR3m,
            start,
            end,
            end,
        )?;
        let unfixed = coupon.compression_key()?;
        coupon.set_fixing(Recorded::new(0.03));
        let known = coupon.compression_key()?;
        assert_ne!(unfixed, known);
        assert_eq!(known, coupon.clone().compression_key()?);
        coupon.set_fixing(Recorded::new(0.03));
        assert_ne!(known, coupon.compression_key()?);
        coupon.set_fixing(Recorded::constant(f64::NAN));
        assert!(matches!(
            coupon.compression_key(),
            Err(QSError::InvalidValueErr(_))
        ));
        Ok(())
    }

    #[test]
    fn overnight_spread_only_enters_the_key_when_compounded_daily() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let overnight = |spread, daily| -> Result<_> {
            let mut coupon =
                FloatingRateCoupon::new(100.0, spread, MarketIndex::SOFR, start, end, end)?;
            coupon.set_overnight_conventions(
                OvernightCouponConventions::default().with_compound_spread_daily(daily),
            )?;
            Ok(coupon)
        };
        let additive = overnight(0.01, false)?;
        let daily = overnight(0.01, true)?;
        assert!(additive.compression_key()?.weights_rate());
        assert!(!daily.compression_key()?.weights_rate());
        assert_eq!(
            additive.compression_key()?,
            overnight(0.02, false)?.compression_key()?
        );
        assert_ne!(
            daily.compression_key()?,
            overnight(0.02, true)?.compression_key()?
        );
        Ok(())
    }

    #[test]
    fn capped_coupons_keep_their_strike_and_spread() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let cap = |spread, strike| {
            OptionEmbeddedCoupon::new(
                100.0,
                MarketIndex::EURIBOR3m,
                spread,
                start,
                end,
                end,
                PayoffOps::Min(
                    Box::new(PayoffOps::Index),
                    Box::new(PayoffOps::Const(strike)),
                ),
            )
        };
        let original = cap(0.01, 0.04);
        let key = original.compression_key()?;
        assert!(!key.weights_rate());
        assert_ne!(key, cap(0.01, 0.05).compression_key()?);
        assert_ne!(key, cap(0.02, 0.04).compression_key()?);
        assert!(matches!(
            cap(0.01, f64::INFINITY).compression_key(),
            Err(QSError::InvalidValueErr(_))
        ));
        Ok(())
    }

    #[test]
    fn clips_range_and_rejects_reversed_dates() -> Result<()> {
        let coupon = fixed(DayCounter::Actual365);
        assert!(
            (coupon.accrued_amount(Date::new(2025, 1, 1), Date::new(2027, 1, 1))?
                - coupon.amount()?)
            .abs()
                < 1e-12
        );
        assert_eq!(
            coupon.accrued_amount(Date::new(2026, 1, 1), Date::new(2026, 1, 31))?,
            0.0
        );
        assert_eq!(
            coupon.accrued_amount(Date::new(2026, 3, 31), Date::new(2026, 5, 1))?,
            0.0
        );
        assert_eq!(
            coupon.accrued_amount(Date::new(2026, 2, 10), Date::new(2026, 2, 10))?,
            0.0
        );
        assert!(coupon
            .accrued_amount(Date::new(2026, 3, 1), Date::new(2026, 2, 1))
            .is_err());
        Ok(())
    }

    #[test]
    fn monthly_windows_reconcile_for_thirty_360_and_ad_values() -> Result<()> {
        let coupon = fixed(DayCounter::Thirty360);
        let split = [
            Date::new(2026, 1, 31),
            Date::new(2026, 2, 1),
            Date::new(2026, 3, 1),
            Date::new(2026, 3, 31),
        ];
        let mut sum = 0.0;
        let dual: FixedRateCoupon<Recorded> = coupon.clone().into();
        for dates in split.windows(2) {
            let value = coupon.accrued_amount(dates[0], dates[1])?;
            assert!((value - dual.accrued_amount(dates[0], dates[1])?.value()).abs() < 1e-12);
            sum += value;
        }
        assert!((sum - 10.0).abs() < 1e-12);
        assert!((sum - coupon.amount()?).abs() < 1e-12);
        // Direct day-count fractions for these subperiods would total 61/360, not 60/360.
        let direct: f64 = split
            .windows(2)
            .map(|d| DayCounter::Thirty360.year_fraction(d[0], d[1]))
            .sum();
        assert!((direct - 61.0 / 360.0).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn missing_fixing_is_needed_only_for_nonempty_floating_overlap() -> Result<()> {
        let coupon = FloatingRateCoupon::<f64>::new(
            1_000.0,
            0.01,
            MarketIndex::EURIBOR3m,
            Date::new(2026, 1, 1),
            Date::new(2026, 4, 1),
            Date::new(2026, 4, 1),
        )?;
        assert_eq!(
            coupon.accrued_amount(Date::new(2025, 1, 1), Date::new(2026, 1, 1))?,
            0.0
        );
        assert!(coupon
            .accrued_amount(Date::new(2026, 2, 1), Date::new(2026, 3, 1))
            .is_err());
        coupon.set_fixing(0.04);
        assert!(
            (coupon.accrued_amount(Date::new(2026, 2, 1), Date::new(2026, 3, 1))?
                - 1_000.0 * 0.05 * 28.0 / 360.0)
                .abs()
                < 1e-12
        );
        Ok(())
    }

    #[test]
    fn resolved_option_coupon_accrues_its_effective_payoff() -> Result<()> {
        let mut coupon = OptionEmbeddedCoupon::new(
            1_000.0,
            MarketIndex::EURIBOR3m,
            0.01,
            Date::new(2026, 1, 1),
            Date::new(2026, 4, 1),
            Date::new(2026, 4, 1),
            PayoffOps::Min(Box::new(PayoffOps::Index), Box::new(PayoffOps::Const(0.04))),
        );
        assert_eq!(
            coupon.accrued_amount(Date::new(2027, 1, 1), Date::new(2027, 2, 1))?,
            0.0
        );
        coupon.set_fixing(0.08);
        assert!(
            (coupon.accrued_amount(Date::new(2026, 2, 1), Date::new(2026, 3, 1))?
                - 1_000.0 * 0.05 * 28.0 / 360.0)
                .abs()
                < 1e-12
        );
        Ok(())
    }

    #[test]
    fn long_actual_actual_coupon_includes_every_calendar_year() -> Result<()> {
        let coupon = FixedRateCoupon::new(
            1_000.0,
            Box::new(InterestRate::new(
                0.06,
                Compounding::Simple,
                Frequency::Annual,
                DayCounter::ActualActual,
            )),
            Date::new(2023, 1, 1),
            Date::new(2026, 1, 1),
            Date::new(2026, 1, 1),
        );
        assert!((coupon.amount()? - 180.0).abs() < 1e-12);
        assert!(
            (coupon.accrued_amount(Date::new(2024, 1, 1), Date::new(2025, 1, 1))? - 60.0).abs()
                < 1e-12
        );
        assert!(
            (DayCounter::ActualActual.year_fraction(Date::new(2026, 1, 1), Date::new(2023, 1, 1))
                + 3.0)
                .abs()
                < 1e-12
        );
        Ok(())
    }
    #[test]
    fn partial_overnight_accrual_is_rejected_instead_of_linearized() -> Result<()> {
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        let mut coupon =
            FloatingRateCoupon::<f64>::new(1_000.0, 0.0, MarketIndex::SOFR, start, end, end)?;
        coupon.set_overnight_conventions(OvernightCouponConventions::default())?;
        coupon.set_fixing(0.04);
        assert!(coupon.accrued_amount(start, Date::new(2026, 2, 1)).is_err());
        assert!((coupon.accrued_amount(start, end)? - coupon.amount()?).abs() < 1e-12);
        assert_eq!(coupon.accrued_amount(end, end)?, 0.0);
        Ok(())
    }
}
