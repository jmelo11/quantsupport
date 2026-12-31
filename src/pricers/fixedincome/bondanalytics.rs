//! Numerical clean/dirty quote conversion, yield solving and duration analytics.
use super::bondpricer::{BondState, ResolvedCashflow};
use crate::{
    ad::recorded::Recorded,
    instruments::{
        cashflows::{
            cashflowtype::CashflowType,
            coupons::{LinearCoupon, NonLinearCoupon},
            leg::Leg,
        },
        fixedincome::bondpricinganchor::BondPricingAnchor,
    },
    rates::{compounding::Compounding, interestrate::RateDefinition},
    time::{date::Date, enums::Frequency},
    utils::errors::{QSError, Result},
};

/// Calculates coupon accrual from the active coupon's accrual start through
/// settlement.
fn accrued_interest(leg: &Leg<Recorded>, settlement_date: Date) -> Result<f64> {
    let leg: Leg<f64> = leg.clone().into();
    for cashflow in leg.cashflows() {
        let amount = match cashflow {
            CashflowType::FixedRateCoupon(coupon)
                if coupon.accrual_start_date() < settlement_date
                    && settlement_date < coupon.accrual_end_date() =>
            {
                Some(coupon.accrued_amount(coupon.accrual_start_date(), settlement_date)?)
            }
            CashflowType::FloatingRateCoupon(coupon)
                if coupon.accrual_start_date() < settlement_date
                    && settlement_date < coupon.accrual_end_date() =>
            {
                Some(coupon.accrued_amount(coupon.accrual_start_date(), settlement_date)?)
            }
            CashflowType::OptionEmbeddedCoupon(coupon)
                if coupon.accrual_start_date() < settlement_date
                    && settlement_date < coupon.accrual_end_date() =>
            {
                Some(coupon.accrued_amount(coupon.accrual_start_date(), settlement_date)?)
            }
            _ => None,
        };
        if let Some(amount) = amount {
            return Ok(amount);
        }
    }
    Ok(0.0)
}

impl BondState {
    /// Returns the dirty price per quoted amount of principal for price anchors.
    /// A spread anchor has no target price. Use the outstanding principal at
    /// settlement and the face amount `units` to which the quote applies.
    ///
    /// # Errors
    /// Returns an error if accrued interest cannot be calculated for a clean price.
    pub fn quoted_dirty_price(
        anchor: BondPricingAnchor,
        leg: &Leg<Recorded>,
        units: f64,
        settlement_date: Date,
        principal: f64,
    ) -> Result<Option<f64>> {
        match anchor {
            BondPricingAnchor::CleanPrice(clean) => {
                let accrued_per_unit = accrued_interest(leg, settlement_date)? * units / principal;
                Ok(Some(clean + accrued_per_unit))
            }
            BondPricingAnchor::DirtyPrice(dirty) => Ok(Some(dirty)),
            BondPricingAnchor::ZSpread(_) | BondPricingAnchor::OAS(_) => Ok(None),
        }
    }
}

/// Selects the search interval for the bond price equation.
#[derive(Clone, Copy)]
pub(super) enum BondRoot {
    /// Continuously compounded Z-spread or option-adjusted spread.
    Spread,
    /// Yield to maturity with a lower limit set by the cashflows and compounding.
    Yield { lower_bound: f64 },
}

impl BondRoot {
    /// Finds the yield or spread that reprices a bond at the target settlement value.
    /// The price must decrease as the trial rate increases.
    pub fn solve(self, target: f64, mut price: impl FnMut(f64) -> Result<f64>) -> Result<f64> {
        let (mut upper, hard_lower) = match self {
            Self::Spread => (0.05, -10.0),
            Self::Yield { lower_bound } => (0.10, lower_bound),
        };
        let mut lower = (-0.05_f64).max(hard_lower);
        let mut objective = |rate| -> Result<f64> { Ok(price(rate)? - target) };
        let mut f_lower = objective(lower)?;
        let mut f_upper = objective(upper)?;

        for _ in 0..64 {
            if f_lower >= 0.0 && f_upper <= 0.0 {
                break;
            }
            if f_lower < 0.0 {
                let candidate = 2.0f64.mul_add(lower, -0.01).max(hard_lower);
                if (candidate - lower).abs() < f64::EPSILON {
                    break;
                }
                lower = candidate;
                f_lower = objective(lower)?;
            }
            if f_upper > 0.0 {
                upper = 2.0f64.mul_add(upper, 0.01);
                f_upper = objective(upper)?;
            }
        }

        if f_lower.abs() < 1e-12 {
            return Ok(lower);
        }
        if f_upper.abs() < 1e-12 {
            return Ok(upper);
        }
        if !(f_lower >= 0.0 && f_upper <= 0.0) {
            return Err(QSError::SolverErr(format!(
                "Could not bracket bond root: f({lower})={f_lower}, f({upper})={f_upper}"
            )));
        }

        for _ in 0..256 {
            let midpoint = f64::midpoint(lower, upper);
            let f_midpoint = objective(midpoint)?;
            if f_midpoint.abs() < 1e-12 || (upper - lower).abs() < 1e-14 {
                return Ok(midpoint);
            }
            if f_midpoint > 0.0 {
                lower = midpoint;
            } else {
                upper = midpoint;
            }
        }
        Err(QSError::SolverErr(
            "Bond root solve did not converge after 256 iterations".into(),
        ))
    }
}

/// Hybrid conventions switch at a single compounding period.
fn uses_simple_interest(compounding: Compounding, time: f64, frequency: f64) -> bool {
    match compounding {
        Compounding::Simple => true,
        Compounding::Compounded | Compounding::Continuous => false,
        Compounding::SimpleThenCompounded => time <= 1.0 / frequency,
        Compounding::CompoundedThenSimple => time > 1.0 / frequency,
    }
}

/// Returns a yield discount factor and its analytic first derivative for one
/// time under the requested compounding convention.
fn yield_discount_and_derivative(
    rate: f64,
    time: f64,
    compounding: Compounding,
    frequency: Frequency,
) -> Result<(f64, f64)> {
    let frequency_value = f64::from(frequency as i32);
    if uses_simple_interest(compounding, time, frequency_value) {
        let compound = rate.mul_add(time, 1.0);
        if compound <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Yield produces a non-positive compound factor".into(),
            ));
        }
        Ok((1.0 / compound, -time / (compound * compound)))
    } else if compounding == Compounding::Continuous {
        let discount = (-rate * time).exp();
        Ok((discount, -time * discount))
    } else {
        let base = rate / frequency_value + 1.0;
        if base <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Yield is outside the compounded-rate domain".into(),
            ));
        }
        let discount = base.powf(-frequency_value * time);
        Ok((discount, -time * discount / base))
    }
}

impl ResolvedCashflow<f64> {
    /// Returns dirty yield price and `dP/dy` for all remaining cashflows.
    /// Supply payments after settlement and the annual yield as a decimal.
    ///
    /// # Errors
    /// Returns an error if the yield gives a nonpositive compound factor.
    pub fn yield_price_and_derivative(
        cashflows: &[Self],
        settlement_date: Date,
        rate_definition: RateDefinition,
        yield_rate: f64,
    ) -> Result<(f64, f64)> {
        cashflows
            .iter()
            .try_fold((0.0, 0.0), |(price, derivative), cashflow| {
                let time = rate_definition
                    .day_counter()
                    .year_fraction(settlement_date, cashflow.payment_date());
                let (discount, discount_derivative) = yield_discount_and_derivative(
                    yield_rate,
                    time,
                    rate_definition.compounding(),
                    rate_definition.frequency(),
                )?;
                let price = f64::mul_add(cashflow.amount(), discount, price);
                let derivative = f64::mul_add(cashflow.amount(), discount_derivative, derivative);
                Ok((price, derivative))
            })
    }

    /// Keeps every trial yield inside the domain of every remaining discount
    /// factor. Simple interest requires `1 + y t > 0` and periodic compounding
    /// requires `1 + y / f > 0`, even when a bond uses both conventions.
    fn yield_lower_bound(
        cashflows: &[Self],
        settlement_date: Date,
        rate_definition: RateDefinition,
    ) -> Result<f64> {
        let compounding = rate_definition.compounding();
        if compounding == Compounding::Continuous {
            return Ok(-10.0);
        }
        let frequency = rate_definition.frequency();
        if compounding != Compounding::Simple
            && matches!(
                frequency,
                Frequency::Once | Frequency::NoFrequency | Frequency::OtherFrequency
            )
        {
            return Err(QSError::InvalidValueErr(
                "Periodic compounding requires a periodic frequency".into(),
            ));
        }
        let frequency_value = f64::from(frequency as i32);
        let mut lower = f64::NEG_INFINITY;
        for cashflow in cashflows {
            let time = rate_definition
                .day_counter()
                .year_fraction(settlement_date, cashflow.payment_date());
            if time <= 0.0 {
                continue;
            }
            let limit = if uses_simple_interest(compounding, time, frequency_value) {
                -1.0 / time
            } else {
                -frequency_value
            };
            lower = lower.max(limit);
        }
        // Move just inside the open boundary to keep roundoff from reaching a pole.
        Ok(lower.next_up())
    }

    /// Solves yield to maturity from the model dirty value under the bond's rate
    /// definition. Supply payments after settlement and a target value in the
    /// same currency and units. The returned yield is an annual decimal rate.
    ///
    /// # Errors
    /// Returns an error for an invalid compounding frequency or if the solver
    /// cannot bracket or recover the target value.
    pub fn solve_yield(
        cashflows: &[Self],
        settlement_date: Date,
        rate_definition: RateDefinition,
        target_value: f64,
    ) -> Result<f64> {
        let lower_bound = Self::yield_lower_bound(cashflows, settlement_date, rate_definition)?;
        BondRoot::Yield { lower_bound }.solve(target_value, |yield_rate| {
            let (price, _) = Self::yield_price_and_derivative(
                cashflows,
                settlement_date,
                rate_definition,
                yield_rate,
            )?;
            Ok(price)
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        ad::recorded::Recorded,
        core::makeinstrument::MakeInstrument,
        currencies::currency::Currency,
        instruments::fixedincome::{
            bondpricinganchor::BondPricingAnchor, makefixedratebond::MakeFixedRateBond,
        },
        pricers::fixedincome::bondpricer::{BondState, ResolvedCashflow},
        rates::{compounding::Compounding, interestrate::RateDefinition},
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::Result,
    };

    /// A 6% coupon accrues 90 days of ACT/360 interest by 1 April.
    /// The seller receives 1,500 on 100,000 face, or 1.50 per 100 quoted.
    #[test]
    fn clean_price_adds_accrued_interest_per_hundred_at_settlement() -> Result<()> {
        let principal = 100_000.0;
        let bond = MakeFixedRateBond::<Recorded>::default()
            .with_identifier("USD-6PCT".into())
            .with_start_date(Date::new(2026, 1, 1))
            .with_maturity_date(Date::new(2027, 1, 1))
            .with_currency(Currency::USD)
            .with_notional(principal)
            .with_units(100.0)
            .with_rate(0.06)
            .with_payment_frequency(Frequency::Semiannual)
            .with_rate_definition(RateDefinition::new(
                DayCounter::Actual360,
                Compounding::Simple,
                Frequency::Semiannual,
            ))
            .build()?;
        let dirty = BondState::quoted_dirty_price(
            BondPricingAnchor::CleanPrice(98.25),
            bond.leg(),
            bond.units(),
            Date::new(2026, 4, 1),
            principal,
        )?;
        assert!(
            dirty.is_some_and(|price| (price - 99.75).abs() < 1e-12),
            "{dirty:?}"
        );
        Ok(())
    }

    /// Reprice a two-year zero-coupon bond around a 6% yield. Simple interest
    /// accrues once over two years, while semiannual compounding spans four periods.
    #[test]
    fn nonzero_yield_derivative_matches_repricing_under_both_conventions() -> Result<()> {
        let settlement = Date::new(2025, 1, 2);
        let redemption = [ResolvedCashflow::new(Date::new(2027, 1, 2), 100.0)];
        let yield_rate = 0.06;
        let bump = 1e-5;
        for convention in [Compounding::Simple, Compounding::Compounded] {
            let definition =
                RateDefinition::new(DayCounter::Actual365, convention, Frequency::Semiannual);
            let reprice = |rate: f64| {
                if convention == Compounding::Simple {
                    100.0 / rate.mul_add(2.0, 1.0)
                } else {
                    100.0 / (1.0 + rate / 2.0).powi(4)
                }
            };
            let slope = (reprice(yield_rate + bump) - reprice(yield_rate - bump)) / (2.0 * bump);
            let (price, derivative) = ResolvedCashflow::yield_price_and_derivative(
                &redemption,
                settlement,
                definition,
                yield_rate,
            )?;
            assert!(
                (price - reprice(yield_rate)).abs() < 1e-12,
                "{convention:?}: {price}"
            );
            assert!(
                (derivative - slope).abs() < 1e-7,
                "{convention:?}: {derivative} vs {slope}"
            );
        }
        Ok(())
    }

    /// A 20-year annual coupon bond under ACT/360 extends past the pole at
    /// -5% simple yield. At zero yield, its price equals all cashflows paid.
    #[test]
    fn long_simple_bond_recovers_zero_yield_and_modified_duration() -> Result<()> {
        let settlement = Date::new(2026, 2, 24);
        let definition = RateDefinition::new(
            DayCounter::Actual360,
            Compounding::Simple,
            Frequency::Annual,
        );
        let mut cashflows = Vec::new();
        let mut previous = settlement;
        for year in 2027..=2046 {
            let payment_date = Date::new(year, 2, 24);
            let accrual = definition
                .day_counter()
                .year_fraction(previous, payment_date);
            cashflows.push(ResolvedCashflow::new(payment_date, 50_000.0 * accrual));
            previous = payment_date;
        }
        cashflows.push(ResolvedCashflow::new(previous, 1_000_000.0));
        let value = 1_000_000.0 + 50_000.0 * 7305.0 / 360.0;
        let rate = ResolvedCashflow::solve_yield(&cashflows, settlement, definition, value)?;
        assert!(rate.abs() < 1e-12);
        let (price, derivative) =
            ResolvedCashflow::yield_price_and_derivative(&cashflows, settlement, definition, rate)?;
        assert!((price - value).abs() < 1e-6);
        assert!((-derivative / value - 15.437_510_054_004_37).abs() < 1e-10);
        Ok(())
    }

    /// The 10-year redemption constrains the lower bound even when a short
    /// coupon comes last in the input and the first bracket misses the root.
    #[test]
    fn negative_yield_expansion_respects_each_payments_domain() -> Result<()> {
        let settlement = Date::new(2026, 2, 24);
        let redemption = Date::new(2036, 2, 24);
        let coupon = Date::new(2026, 8, 24);
        let cashflows = [
            ResolvedCashflow::new(redemption, 100.0),
            ResolvedCashflow::new(coupon, 5.0),
        ];
        let day_count = DayCounter::Actual365;
        let expected = -0.08_f64;
        let redemption_value =
            100.0 / expected.mul_add(day_count.year_fraction(settlement, redemption), 1.0);
        let coupon_time = day_count.year_fraction(settlement, coupon);
        for (convention, coupon_value) in [
            (
                Compounding::Simple,
                5.0 / expected.mul_add(coupon_time, 1.0),
            ),
            (
                Compounding::CompoundedThenSimple,
                5.0 / (1.0 + expected).powf(coupon_time),
            ),
        ] {
            let definition = RateDefinition::new(day_count, convention, Frequency::Annual);
            let rate = ResolvedCashflow::solve_yield(
                &cashflows,
                settlement,
                definition,
                redemption_value + coupon_value,
            )?;
            assert!((rate - expected).abs() < 1e-12, "{convention:?}: {rate}");
        }
        Ok(())
    }
}
