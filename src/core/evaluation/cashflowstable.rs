//! Signed, undiscounted payments and their contractual coupon terms.

use std::{fmt, str::FromStr};

use crate::{
    core::evaluation::coupondetails::CouponDetails,
    currencies::currency::Currency,
    rates::interestrate::{InterestRate, RateDefinition},
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// Classifies payments in cashflow reports and portfolio totals.
///
/// A fixed fee uses `ConstantAmount`. A repayment of principal uses `Redemption`.
///
/// ```
/// use quantsupport::prelude::*;
///
/// let fee = "ConstantAmount".parse::<CashflowKind>()?;
/// assert_eq!(fee, CashflowKind::ConstantAmount);
/// assert_eq!(fee.as_str(), "ConstantAmount");
/// # Ok::<(), QSError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CashflowKind {
    /// Fixed coupon interest.
    FixedRateCoupon,
    /// Floating coupon interest.
    FloatingRateCoupon,
    /// Coupon with an option payoff.
    OptionEmbeddedCoupon,
    /// Fixed payment without a principal or coupon classification.
    ConstantAmount,
    /// Principal returned at maturity or amortization.
    Redemption,
    /// Principal advanced at origination.
    Disbursement,
}

impl CashflowKind {
    /// Returns the external report label.
    #[must_use]
    pub const fn as_str(&self) -> &str {
        match self {
            Self::FixedRateCoupon => "FixedRateCoupon",
            Self::FloatingRateCoupon => "FloatingRateCoupon",
            Self::OptionEmbeddedCoupon => "OptionEmbeddedCoupon",
            Self::ConstantAmount => "ConstantAmount",
            Self::Redemption => "Redemption",
            Self::Disbursement => "Disbursement",
        }
    }
}

impl TryFrom<&str> for CashflowKind {
    type Error = QSError;

    fn try_from(label: &str) -> Result<Self> {
        label.parse()
    }
}

impl FromStr for CashflowKind {
    type Err = QSError;

    fn from_str(label: &str) -> Result<Self> {
        match label {
            "FixedRateCoupon" => Ok(Self::FixedRateCoupon),
            "FloatingRateCoupon" => Ok(Self::FloatingRateCoupon),
            "OptionEmbeddedCoupon" => Ok(Self::OptionEmbeddedCoupon),
            "ConstantAmount" => Ok(Self::ConstantAmount),
            "Redemption" => Ok(Self::Redemption),
            "Disbursement" => Ok(Self::Disbursement),
            _ => Err(QSError::InvalidValueErr(format!(
                "Invalid cashflow kind: {label}"
            ))),
        }
    }
}

impl fmt::Display for CashflowKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One signed, undiscounted cashflow borrowed from a [`CashflowsTable`].
///
/// Scalar fields are copied; the kind and contractual coupon terms borrow the
/// table. Iterating rows does not allocate or clone coupon metadata.
#[derive(Clone, Copy, Debug)]
pub struct CashflowRow<'a> {
    coupon_details: Option<&'a CouponDetails>,
    payment_date: Date,
    kind: &'a CashflowKind,
    amount: f64,
    fixing: Option<f64>,
    fixing_date: Option<Date>,
    accrual_period: f64,
    currency: Currency,
    floorlet_strike: Option<f64>,
    caplet_strike: Option<f64>,
    leg_index: usize,
}

impl<'a> CashflowRow<'a> {
    /// Contractual coupon terms, when available.
    #[must_use]
    pub const fn coupon_details(&self) -> Option<&'a CouponDetails> {
        self.coupon_details
    }

    /// Actual payment date.
    #[must_use]
    pub const fn payment_date(&self) -> Date {
        self.payment_date
    }

    /// Economic cashflow kind.
    #[must_use]
    pub const fn kind(&self) -> &'a CashflowKind {
        self.kind
    }

    /// Signed, undiscounted payment in the cashflow's currency.
    #[must_use]
    pub const fn amount(&self) -> f64 {
        self.amount
    }

    /// Resolved floating coupon rate, in decimal units, when applicable.
    #[must_use]
    pub const fn fixing(&self) -> Option<f64> {
        self.fixing
    }

    /// Contractual term-rate observation date, when applicable.
    #[must_use]
    pub const fn fixing_date(&self) -> Option<Date> {
        self.fixing_date
    }

    /// Coupon year fraction, or zero for non-accruing cashflows.
    #[must_use]
    pub const fn accrual_period(&self) -> f64 {
        self.accrual_period
    }

    /// Original payment currency.
    #[must_use]
    pub const fn currency(&self) -> Currency {
        self.currency
    }

    /// Embedded floorlet strike, when present.
    #[must_use]
    pub const fn floorlet_strike(&self) -> Option<f64> {
        self.floorlet_strike
    }

    /// Embedded caplet strike, when present.
    #[must_use]
    pub const fn caplet_strike(&self) -> Option<f64> {
        self.caplet_strike
    }

    /// Zero-based leg index within the reporting instrument.
    #[must_use]
    pub const fn leg_index(&self) -> usize {
        self.leg_index
    }
}

/// Column-oriented, undiscounted cashflow report.
///
/// Each position across the columns describes one cashflow in its own currency;
/// row order follows the reporting pricer and need not be chronological.
/// The default [`HandleCashflows`](crate::core::request::HandleCashflows)
/// implementation applies leg-side signs and reverses disbursement amounts:
/// positive amounts are receipts and negative amounts are payments.
/// Reconciling this table to NPV also requires the pricer's payment selection,
/// any FX conversion, and discount factors.
#[derive(Clone, Debug)]
pub struct CashflowsTable {
    coupon_details: Vec<Option<CouponDetails>>,
    payment_dates: Vec<Date>,
    cashflow_types: Vec<CashflowKind>,
    amount: Vec<f64>,
    fixing: Vec<Option<f64>>,
    accrual_periods: Vec<f64>,
    currencies: Vec<Currency>,
    floorlet_strike: Vec<Option<f64>>,
    caplet_strike: Vec<Option<f64>>,
    leg_indices: Vec<usize>,
}

impl CashflowsTable {
    /// Creates a new [`CashflowsTable`] with empty vectors.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            coupon_details: Vec::new(),
            payment_dates: Vec::new(),
            cashflow_types: Vec::new(),
            amount: Vec::new(),
            fixing: Vec::new(),
            accrual_periods: Vec::new(),
            currencies: Vec::new(),
            floorlet_strike: Vec::new(),
            caplet_strike: Vec::new(),
            leg_indices: Vec::new(),
        }
    }

    /// Iterates over borrowed cashflows in the report's original row order.
    ///
    /// The table keeps its column-oriented storage; each row provides named
    /// fields for values at the same position across all columns.
    #[must_use = "iterators are lazy and do nothing unless consumed"]
    pub fn rows(&self) -> impl ExactSizeIterator<Item = CashflowRow<'_>> + DoubleEndedIterator {
        (0..self.payment_dates.len()).map(|row| CashflowRow {
            coupon_details: self.coupon_details[row].as_ref(),
            payment_date: self.payment_dates[row],
            kind: &self.cashflow_types[row],
            amount: self.amount[row],
            fixing: self.fixing[row],
            fixing_date: self.coupon_details[row]
                .as_ref()
                .and_then(CouponDetails::fixing_date),
            accrual_period: self.accrual_periods[row],
            currency: self.currencies[row],
            floorlet_strike: self.floorlet_strike[row],
            caplet_strike: self.caplet_strike[row],
            leg_index: self.leg_indices[row],
        })
    }

    /// Appends a completed trade report in its original row order.
    ///
    /// Signed amounts, per-trade leg indices, fixings and coupon terms are copied
    /// unchanged. Both reports stay intact on error.
    ///
    /// # Errors
    /// Rejects nonfinite payment amounts or coupon notionals.
    pub fn append_report(&mut self, report: &Self) -> Result<()> {
        if report.amount.iter().any(|amount| !amount.is_finite())
            || report
                .coupon_details
                .iter()
                .flatten()
                .any(|terms| !terms.notional().is_finite())
        {
            return Err(QSError::InvalidValueErr(
                "Nonfinite payment or coupon notional in cashflow report".into(),
            ));
        }
        self.coupon_details
            .extend_from_slice(&report.coupon_details);
        self.payment_dates.extend_from_slice(&report.payment_dates);
        self.cashflow_types
            .extend_from_slice(&report.cashflow_types);
        self.amount.extend_from_slice(&report.amount);
        self.fixing.extend_from_slice(&report.fixing);
        self.accrual_periods
            .extend_from_slice(&report.accrual_periods);
        self.currencies.extend_from_slice(&report.currencies);
        self.floorlet_strike
            .extend_from_slice(&report.floorlet_strike);
        self.caplet_strike.extend_from_slice(&report.caplet_strike);
        self.leg_indices.extend_from_slice(&report.leg_indices);
        Ok(())
    }

    /// Selects payments strictly after a cutoff, or retains the entire schedule.
    /// Filtering compacts columns in place and preserves their order.
    #[must_use]
    pub fn with_payment_cutoff(mut self, cutoff: Option<Date>) -> Self {
        if let Some(cutoff) = cutoff {
            fn retain<T>(values: &mut Vec<T>, dates: &[Date], cutoff: Date) {
                let mut row = 0;
                values.retain(|_| {
                    let keep = dates[row] > cutoff;
                    row += 1;
                    keep
                });
            }
            retain(&mut self.coupon_details, &self.payment_dates, cutoff);
            retain(&mut self.cashflow_types, &self.payment_dates, cutoff);
            retain(&mut self.amount, &self.payment_dates, cutoff);
            retain(&mut self.fixing, &self.payment_dates, cutoff);
            retain(&mut self.accrual_periods, &self.payment_dates, cutoff);
            retain(&mut self.currencies, &self.payment_dates, cutoff);
            retain(&mut self.floorlet_strike, &self.payment_dates, cutoff);
            retain(&mut self.caplet_strike, &self.payment_dates, cutoff);
            retain(&mut self.leg_indices, &self.payment_dates, cutoff);
            self.payment_dates.retain(|date| *date > cutoff);
        }
        self
    }

    /// Returns the payment dates of the cashflows.
    #[must_use]
    pub fn payment_dates(&self) -> &[Date] {
        &self.payment_dates
    }

    /// Returns contractual coupon metadata, including signed notional and fixing index.
    #[must_use]
    pub fn coupon_details(&self) -> &[Option<CouponDetails>] {
        &self.coupon_details
    }

    /// Computes coupon rates from actual reported interest under the given convention.
    ///
    /// Rows without contractual coupon terms have no implied rate.
    ///
    /// # Errors
    /// Rejects invalid principal, accrual dates, interest or rate conventions.
    pub fn implied_rates(
        &self,
        convention: RateDefinition,
    ) -> Result<Vec<Option<InterestRate<f64>>>> {
        self.coupon_details
            .iter()
            .zip(&self.amount)
            .map(|(terms, interest)| {
                terms
                    .as_ref()
                    .map(|terms| terms.implied_rate(*interest, convention))
                    .transpose()
            })
            .collect()
    }

    /// Attaches contractual metadata to the most recently added cashflow.
    pub fn set_last_coupon_details(&mut self, details: CouponDetails) {
        if let Some(last) = self.coupon_details.last_mut() {
            *last = Some(details);
        }
    }

    /// Returns the cashflow types.
    #[must_use]
    pub fn cashflow_types(&self) -> &[CashflowKind] {
        &self.cashflow_types
    }

    /// Returns signed, undiscounted amounts in each row's currency.
    #[must_use]
    pub fn amounts(&self) -> &[f64] {
        &self.amount
    }

    /// Iterates contractual term-rate fixing dates without allocating a column copy.
    pub fn fixing_dates(&self) -> impl ExactSizeIterator<Item = Option<Date>> + '_ {
        self.coupon_details
            .iter()
            .map(|terms| terms.as_ref().and_then(CouponDetails::fixing_date))
    }

    /// Returns resolved floating coupon rates, or `None` for non-floating rows.
    ///
    /// Rate values are decimal, not percentage points.
    #[must_use]
    pub fn fixing(&self) -> &[Option<f64>] {
        &self.fixing
    }

    /// Returns coupon year fractions under their day counters, or zero for
    /// non-accruing cashflows in the default report.
    #[must_use]
    pub fn accrual_periods(&self) -> &[f64] {
        &self.accrual_periods
    }

    /// Returns the currencies.
    #[must_use]
    pub fn currencies(&self) -> &[Currency] {
        &self.currencies
    }

    /// Returns floorlet strikes.
    #[must_use]
    pub fn floorlet_strikes(&self) -> &[Option<f64>] {
        &self.floorlet_strike
    }

    /// Returns caplet strikes.
    #[must_use]
    pub fn caplet_strikes(&self) -> &[Option<f64>] {
        &self.caplet_strike
    }

    /// Returns zero-based indices into the trade's reported legs.
    #[must_use]
    pub fn leg_indices(&self) -> &[usize] {
        &self.leg_indices
    }

    /// Adds a cashflow entry to the table.
    #[allow(clippy::too_many_arguments)]
    pub fn add_cashflow(
        &mut self,
        payment_date: Date,
        cashflow_type: CashflowKind,
        amount: f64,
        fixing: Option<f64>,
        accrual_period: f64,
        currency: Currency,
        floorlet_strike: Option<f64>,
        caplet_strike: Option<f64>,
        leg_index: usize,
    ) {
        self.coupon_details.push(None);
        self.payment_dates.push(payment_date);
        self.cashflow_types.push(cashflow_type);
        self.amount.push(amount);
        self.fixing.push(fixing);
        self.accrual_periods.push(accrual_period);
        self.currencies.push(currency);
        self.floorlet_strike.push(floorlet_strike);
        self.caplet_strike.push(caplet_strike);
        self.leg_indices.push(leg_index);
    }
}

impl Default for CashflowsTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use super::{CashflowKind, CashflowsTable};
    use crate::{
        core::evaluation::coupondetails::CouponDetails,
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        rates::interestrate::RateDefinition,
        time::{date::Date, daycounter::DayCounter},
        utils::errors::{QSError, Result},
    };

    fn report() -> CashflowsTable {
        let mut flows = CashflowsTable::new();
        flows.add_cashflow(
            Date::new(2026, 6, 5),
            CashflowKind::FixedRateCoupon,
            -20.0,
            None,
            120.0 / 360.0,
            Currency::EUR,
            None,
            None,
            0,
        );
        flows.set_last_coupon_details(
            CouponDetails::new(
                Date::new(2026, 1, 31),
                Date::new(2026, 5, 31),
                -1_000.0,
                DayCounter::Thirty360,
            )
            .with_fixed_rate(0.06),
        );
        flows.add_cashflow(
            Date::new(2026, 7, 1),
            CashflowKind::FloatingRateCoupon,
            500.0 * 0.04 * 91.0 / 360.0,
            Some(0.03),
            91.0 / 360.0,
            Currency::EUR,
            None,
            None,
            0,
        );
        flows.set_last_coupon_details(
            CouponDetails::new(
                Date::new(2026, 4, 1),
                Date::new(2026, 7, 1),
                500.0,
                DayCounter::Actual360,
            )
            .with_floating_rate(MarketIndex::EURIBOR3m, 0.01),
        );
        flows.add_cashflow(
            Date::new(2026, 4, 1),
            CashflowKind::Redemption,
            1e9,
            None,
            0.0,
            Currency::USD,
            None,
            None,
            0,
        );
        flows
    }

    #[test]
    fn implied_rates_use_reported_interest_and_exclude_capital() -> Result<()> {
        let mut payments = report();
        payments.amount[0] = -19.0;
        let rates = payments.implied_rates(RateDefinition::default())?;
        let [Some(fixed), Some(floating), None] = rates.as_slice() else {
            return Err(QSError::InvalidValueErr("Expected two coupon rates".into()));
        };
        // The requested ACT/360 basis measures 120 days on the first coupon.
        assert!((fixed.rate() - 0.057).abs() < 1e-14);
        assert!((floating.rate() - 0.04).abs() < 1e-14);
        Ok(())
    }

    #[test]
    fn appending_reports_preserves_rows_and_rejects_nonfinite_amounts() -> Result<()> {
        let mut combined = report();
        let mut member = report();
        // A projection can adjust interest while retaining the contractual rate.
        member.amount[0] = -19.0;
        combined.append_report(&member)?;
        assert_eq!(combined.rows().len(), 6);
        assert_eq!(&combined.amounts()[3..], member.amounts());
        assert_eq!(&combined.payment_dates()[3..], member.payment_dates());
        assert_eq!(&combined.currencies()[3..], member.currencies());
        assert_eq!(&combined.fixing()[3..], member.fixing());
        assert_eq!(&combined.accrual_periods()[3..], member.accrual_periods());
        assert_eq!(
            combined.coupon_details()[3]
                .as_ref()
                .and_then(CouponDetails::rate),
            Some(0.06)
        );
        assert_eq!(
            combined.coupon_details()[4]
                .as_ref()
                .and_then(CouponDetails::spread),
            Some(0.01)
        );
        member.amount[2] = f64::NAN;
        assert!(matches!(
            combined.append_report(&member),
            Err(QSError::InvalidValueErr(_))
        ));
        assert_eq!(combined.rows().len(), 6);
        Ok(())
    }

    #[test]
    fn cashflow_labels_round_trip_without_combining_fees_and_principal() -> Result<()> {
        for kind in [
            CashflowKind::FixedRateCoupon,
            CashflowKind::FloatingRateCoupon,
            CashflowKind::OptionEmbeddedCoupon,
            CashflowKind::ConstantAmount,
            CashflowKind::Redemption,
            CashflowKind::Disbursement,
        ] {
            let label = kind.as_str();
            assert_eq!(label.parse::<CashflowKind>()?, kind);
            assert_eq!(CashflowKind::try_from(label)?, kind);
            assert_eq!(kind.to_string(), label);
        }
        for unknown in ["Capital", "Interest", "Other", "Unknown"] {
            assert!(matches!(
                unknown.parse::<CashflowKind>(),
                Err(QSError::InvalidValueErr(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn row_iteration_keeps_report_order_and_borrows_coupon_terms() -> Result<()> {
        let flows = report();
        let mut rows = flows.rows();
        assert_eq!(rows.len(), 3);

        // Reports can be nonchronological; traversing from either end must
        // retain their original order and each cashflow's own metadata.
        let first = rows
            .next()
            .ok_or_else(|| QSError::NotFoundErr("First cashflow".into()))?;
        let last = rows
            .next_back()
            .ok_or_else(|| QSError::NotFoundErr("Last cashflow".into()))?;
        assert_eq!(first.payment_date, Date::new(2026, 6, 5));
        assert_eq!(first.amount, -20.0);
        assert_eq!(first.currency, Currency::EUR);
        let terms = first
            .coupon_details
            .ok_or_else(|| QSError::ValueNotSetErr("Coupon terms".into()))?;
        assert!(flows.coupon_details[0]
            .as_ref()
            .is_some_and(|stored| ptr::eq(terms, stored)));
        assert_eq!(last.payment_date, Date::new(2026, 4, 1));
        assert_eq!(*last.kind, CashflowKind::Redemption);
        assert_eq!(last.currency, Currency::USD);
        assert!(last.coupon_details.is_none());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.next().and_then(|flow| flow.fixing), Some(0.03));
        assert!(rows.next().is_none());
        assert!(rows.next_back().is_none());
        assert_eq!(CashflowsTable::new().rows().len(), 0);
        Ok(())
    }
}
