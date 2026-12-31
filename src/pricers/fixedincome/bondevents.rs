//! Contractual cashflows and issuer-call obstacles on an evolution time grid.
use super::bondpricer::ResolvedCashflow;
use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    core::pricerconfiguration::TimeGridConfiguration,
    instruments::{
        cashflows::{cashflow::Cashflow, cashflowtype::CashflowType, leg::Leg},
        fixedincome::callschedule::CallScheduleEntry,
    },
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// Issuer exercise payoff on a single date of the pricing grid.
#[derive(Clone, Copy)]
pub(super) struct CallStep<T> {
    /// Total exercise payoff including contractual payments through exercise.
    call_price: Option<T>,
}

impl<T: Scalar> CallStep<T> {
    /// Creates a grid point without an issuer-call obstacle.
    const fn new() -> Self {
        Self { call_price: None }
    }

    /// Compares the complete continuation and exercise payments at this step.
    #[must_use]
    pub fn apply(self, continuation: T, cashflow: T) -> T {
        let hold = continuation.add_val(cashflow);
        self.call_price
            .map_or(hold, |exercise| hold.min_val(exercise))
    }
}

/// Dated bond payments and exercise rights on a uniform pricing grid.
pub(super) struct BondEventGrid<T> {
    time_step: f64,
    cashflows: Vec<T>,
    calls: Vec<CallStep<T>>,
}

impl<T> BondEventGrid<T> {
    /// Returns the year fraction between two successive valuation dates.
    #[must_use]
    pub const fn time_step(&self) -> f64 {
        self.time_step
    }

    /// Returns the number of intervals from settlement to maturity.
    #[must_use]
    pub const fn steps(&self) -> usize {
        self.cashflows.len() - 1
    }

    /// Returns contractual payments by grid point, including redemption at maturity.
    #[must_use]
    pub const fn cashflows(&self) -> &[T] {
        self.cashflows.as_slice()
    }

    /// Returns the issuer's exercise opportunities by grid point.
    #[must_use]
    pub const fn calls(&self) -> &[CallStep<T>] {
        self.calls.as_slice()
    }
}

/// Returns principal cancelled when an issuer call terminates the bond.
fn call_principal(leg: &Leg<Recorded>, after_exercise: impl Fn(Date) -> bool) -> Result<f64> {
    leg.cashflows()
        .iter()
        .filter_map(|cashflow| match cashflow {
            CashflowType::Redemption(redemption) if after_exercise(redemption.payment_date()) => {
                Some(redemption.amount())
            }
            _ => None,
        })
        .try_fold(0.0, |total, amount| amount.map(|value| total + value))
}

impl<T: Scalar> BondEventGrid<T> {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    /// Maps contractual cashflows and issuer calls to the nearest points of a
    /// uniform time grid shared by the two callable engines. Supply payments
    /// after settlement in date order and the face amount `units` to which each
    /// call price applies.
    ///
    /// # Errors
    /// Returns an error for a missing or expired payment schedule, an excessive
    /// step count, or when the principal at exercise cannot be determined or is
    /// nonpositive.
    pub fn new(
        leg: &Leg<Recorded>,
        units: f64,
        call_schedule: &[CallScheduleEntry],
        cashflows: &[ResolvedCashflow<T>],
        settlement_date: Date,
        controls: TimeGridConfiguration,
    ) -> Result<Self> {
        let maturity_date = cashflows
            .last()
            .ok_or_else(|| QSError::InvalidValueErr("Bond has no remaining cashflows".into()))?
            .payment_date();
        let maturity_time = controls
            .day_counter()
            .year_fraction(settlement_date, maturity_date);
        if maturity_time <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Callable bond maturity must follow settlement".into(),
            ));
        }
        let target_steps = (maturity_time * controls.steps_per_year() as f64).ceil() as usize;
        let steps = target_steps.clamp(1, controls.max_steps());
        let time_step = maturity_time
            / f64::from(u32::try_from(steps).map_err(|_| {
                QSError::InvalidValueErr("Bond time-step count exceeds u32".into())
            })?);
        let step_for_date = |date: Date, can_be_maturity: bool| {
            let time = controls.day_counter().year_fraction(settlement_date, date);
            let raw = (time / maturity_time * steps as f64).round() as usize;
            if can_be_maturity {
                raw.clamp(1, steps)
            } else {
                raw.clamp(1, steps.saturating_sub(1).max(1))
            }
        };

        let mut step_cashflows = vec![T::zero(); steps + 1];
        for cashflow in cashflows {
            let step = step_for_date(cashflow.payment_date(), true);
            step_cashflows[step] = step_cashflows[step].add_val(cashflow.amount());
        }

        let mut calls = vec![CallStep::new(); steps + 1];
        for event in call_schedule
            .iter()
            .filter(|event| event.end_date() >= settlement_date)
        {
            let start_time = controls
                .day_counter()
                .year_fraction(settlement_date, event.date());
            let end_time = controls
                .day_counter()
                .year_fraction(settlement_date, event.end_date());
            let discrete = event.date() == event.end_date();
            for (step, call) in calls.iter_mut().enumerate().take(steps) {
                let time = maturity_time * step as f64 / steps as f64;
                let eligible = if discrete {
                    if event.date() == settlement_date {
                        step == 0
                    } else {
                        step == step_for_date(event.date(), false)
                    }
                } else {
                    time + 1.0e-12 >= start_time && time <= end_time + 1.0e-12
                };
                if !eligible {
                    continue;
                }
                // Rounding to the grid must not move principal across exercise.
                // A window exercises at the unrounded grid time, a discrete call
                // at its contractual date.
                let after_exercise = |date| {
                    if discrete {
                        date > event.date()
                    } else {
                        controls.day_counter().year_fraction(settlement_date, date) > time + 1.0e-12
                    }
                };
                let principal = call_principal(leg, after_exercise)?;
                if principal <= 0.0 {
                    return Err(QSError::InvalidValueErr(format!(
                        "No principal remains at bond exercise step {step}",
                    )));
                }
                let strike = T::scalar(event.strike() * principal / units);
                let exercise = cashflows
                    .iter()
                    .filter(|payment| {
                        step_for_date(payment.payment_date(), true) == step
                            && !after_exercise(payment.payment_date())
                    })
                    .fold(strike, |value, payment| value.add_val(payment.amount()));
                call.call_price = Some(
                    call.call_price
                        .map_or(exercise, |existing: T| existing.min_val(exercise)),
                );
            }
        }

        Ok(Self {
            time_step,
            cashflows: step_cashflows,
            calls,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::BondEventGrid;
    use crate::{
        ad::recorded::Recorded,
        core::{
            makeinstrument::MakeInstrument,
            pricerconfiguration::{FourierGridConfiguration, TimeGridConfiguration},
        },
        currencies::currency::Currency,
        instruments::{
            cashflows::cashflowtype::CashflowType,
            fixedincome::{
                bondterms::BondTerms, callschedule::CallScheduleEntry,
                makesteppedcouponbond::MakeSteppedCouponBond,
            },
        },
        pricers::fixedincome::{
            bondpricer::{test_support::FACE, ResolvedCashflow},
            treebasedbondpricer::test_support::bond,
        },
        time::{date::Date, daycounter::DayCounter},
        utils::errors::Result,
    };

    #[test]
    fn exercise_and_amortization_on_one_step_follow_contractual_order() -> Result<()> {
        // Step one is 182.5 days from settlement. A redemption on day 184
        // maps to that step, as do calls immediately before and after it.
        let start = Date::new(2024, 7, 1);
        let redemption = Date::new(2025, 1, 1);
        let maturity = Date::new(2026, 7, 1);
        let instrument = MakeSteppedCouponBond::<Recorded>::default()
            .with_identifier("COLLIDING-EVENTS".into())
            .with_start_date(start)
            .with_maturity_date(maturity)
            .with_notional(FACE)
            .with_currency(Currency::USD)
            .with_coupons(vec![CashflowType::fixed(0.0, DayCounter::Actual365)])
            .with_notional_percentages(vec![1.0, 0.8])
            .build()?;
        let payments = [
            ResolvedCashflow::new(redemption, 20.0),
            ResolvedCashflow::new(maturity, 80.0),
        ];
        for (call, expected) in [
            (CallScheduleEntry::new(redemption - 1, 95.0), 95.0),
            (CallScheduleEntry::new(redemption, 95.0), 96.0),
            (CallScheduleEntry::new(redemption + 1, 95.0), 96.0),
            (
                CallScheduleEntry::window(start + 180, start + 185, 95.0),
                95.0,
            ),
        ] {
            let terms = BondEventGrid::new(
                instrument.leg(),
                FACE,
                &[call],
                &payments,
                start,
                TimeGridConfiguration::new(2, 4, DayCounter::Actual365),
            )?;
            let schedule = [(0.0, 0.0)];
            let tree = terms.lattice_value(|_| Ok(1.0), 0.05, &schedule, 0.0)?;
            let fourier = terms.backward_fourier_value(
                |_| Ok(1.0),
                0.05,
                &schedule,
                0.0,
                FourierGridConfiguration::new(256, 10.0),
            )?;
            assert!((tree - expected).abs() < 1e-10, "{call:?} tree {tree}");
            assert!(
                (fourier - expected).abs() < 1e-10,
                "{call:?} Fourier {fourier}"
            );
        }
        Ok(())
    }

    #[test]
    fn call_windows_cover_interior_grid_points_and_active_settlement() -> Result<()> {
        let start = Date::new(2025, 1, 1);
        let maturity = Date::new(2027, 1, 1);
        let trade = bond(start, maturity, 0.0, vec![]);
        let cashflows = vec![ResolvedCashflow::new(maturity, FACE)];
        let terms = BondEventGrid::new(
            trade.bond_leg(),
            FACE,
            &[CallScheduleEntry::window(start + 90, start + 640, 95.0)],
            &cashflows,
            start,
            TimeGridConfiguration::new(2, 4, DayCounter::Actual365),
        )?;
        assert_eq!(terms.steps(), 4);
        assert_eq!(
            terms
                .calls
                .iter()
                .map(|call| call.call_price)
                .collect::<Vec<_>>(),
            vec![None, Some(95.0), Some(95.0), Some(95.0), None]
        );
        let active = BondEventGrid::new(
            trade.bond_leg(),
            FACE,
            &[CallScheduleEntry::window(start + 90, start + 640, 95.0)],
            &cashflows,
            start + 365,
            TimeGridConfiguration::new(4, 4, DayCounter::Actual365),
        )?;
        assert_eq!(active.calls[0].call_price, Some(95.0));
        let amortizing = MakeSteppedCouponBond::<Recorded>::default()
            .with_identifier("USD-AMORTIZING-WINDOW".into())
            .with_start_date(start)
            .with_maturity_date(maturity)
            .with_notional(FACE)
            .with_currency(Currency::USD)
            .with_coupons(vec![CashflowType::fixed(0.0, DayCounter::Actual365)])
            .with_notional_percentages(vec![1.0, 0.8])
            .build()?;
        let amortizing_terms = BondEventGrid::new(
            amortizing.leg(),
            FACE,
            &[CallScheduleEntry::window(start + 90, start + 640, 95.0)],
            &cashflows,
            start,
            TimeGridConfiguration::new(2, 4, DayCounter::Actual365),
        )?;
        assert_eq!(amortizing_terms.calls[1].call_price, Some(76.0));
        assert_eq!(amortizing_terms.calls[2].call_price, Some(76.0));
        Ok(())
    }
}
