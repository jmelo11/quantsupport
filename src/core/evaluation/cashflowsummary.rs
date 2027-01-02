//! Summarizes signed, undiscounted cashflows by payment date and currency.

use std::collections::BTreeMap;

use crate::{
    core::evaluation::cashflowstable::{CashflowKind, CashflowsTable},
    currencies::currency::Currency,
    math::compensatedsum::CompensatedSum,
    time::date::Date,
    utils::errors::Result,
};

/// Signed amounts payable in one currency on a single date.
pub struct PortfolioCashflowForecast {
    date: Date,
    currency: Currency,
    interest: CompensatedSum,
    capital: CompensatedSum,
    other: CompensatedSum,
}

impl PortfolioCashflowForecast {
    /// Contractual date on which the cashflows settle.
    #[must_use]
    pub const fn payment_date(&self) -> Date {
        self.date
    }

    /// Payment currency before conversion to a reporting currency.
    #[must_use]
    pub const fn currency(&self) -> Currency {
        self.currency
    }

    /// Interest received less interest paid, including embedded coupon payoffs.
    #[must_use]
    pub fn interest(&self) -> f64 {
        self.interest.total()
    }

    /// Signed principal repayments and advances.
    #[must_use]
    pub fn capital(&self) -> f64 {
        self.capital.total()
    }

    /// Signed amounts outside principal and interest.
    #[must_use]
    pub fn other(&self) -> f64 {
        self.other.total()
    }

    /// Net payment, positive for receipts.
    #[must_use]
    pub fn total(&self) -> f64 {
        self.interest() + self.capital() + self.other()
    }
}

/// Totals interest, principal and other amounts from a trade or portfolio
/// [cashflow report](CashflowsTable) in payment date and currency code order.
///
/// The report supplies the payment signs and the reporting window. Amounts
/// remain undiscounted in their original currencies.
///
/// # Errors
/// Returns an error if a payment or category total is nonfinite.
pub fn summarize_cashflows(report: &CashflowsTable) -> Result<Vec<PortfolioCashflowForecast>> {
    let mut forecast = BTreeMap::new();
    for row in report.rows() {
        let date = row.payment_date();
        let currency = row.currency();
        let payment = forecast
            .entry((date, currency.as_str()))
            .or_insert_with(|| PortfolioCashflowForecast {
                date,
                currency,
                interest: CompensatedSum::default(),
                capital: CompensatedSum::default(),
                other: CompensatedSum::default(),
            });
        let category = match row.kind() {
            CashflowKind::FixedRateCoupon
            | CashflowKind::FloatingRateCoupon
            | CashflowKind::OptionEmbeddedCoupon => &mut payment.interest,
            CashflowKind::Redemption | CashflowKind::Disbursement => &mut payment.capital,
            CashflowKind::ConstantAmount => &mut payment.other,
        };
        category.add(row.amount())?;
    }
    Ok(forecast.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::summarize_cashflows;
    use crate::{
        core::evaluation::cashflowstable::{CashflowKind, CashflowsTable},
        currencies::currency::Currency,
        time::date::Date,
        utils::errors::Result,
    };

    #[test]
    fn report_retains_native_currencies_and_signed_advances() -> Result<()> {
        let date = Date::new(2026, 1, 15);
        let mut report = CashflowsTable::new();
        for (currency, kind, amount) in [
            (Currency::USD, CashflowKind::Disbursement, -100.0),
            (Currency::EUR, CashflowKind::FixedRateCoupon, 5.0),
            (Currency::USD, CashflowKind::Redemption, 80.0),
            (Currency::USD, CashflowKind::ConstantAmount, -2.0),
            (Currency::USD, CashflowKind::FloatingRateCoupon, 3.0),
        ] {
            report.add_cashflow(date, kind, amount, None, 0.0, currency, None, None, 0);
        }
        let rows = summarize_cashflows(&report)?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].currency(), Currency::EUR);
        assert_eq!(rows[0].interest(), 5.0);
        assert_eq!(rows[1].capital(), -20.0);
        assert_eq!(rows[1].total(), -19.0);
        Ok(())
    }
}
