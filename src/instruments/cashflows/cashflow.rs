use crate::{
    ad::{scalar::Scalar, Recorded},
    time::date::Date,
    utils::errors::Result,
};

/// A [`Cashflow`] represents a single payment that occurs at a specific date. It has an amount and a payment date.
pub trait Cashflow<T>
where
    T: Scalar,
{
    /// Returns the amount of the cashflow.
    ///
    /// # Errors
    /// Returns an error if the amount cannot be calculated.
    fn amount(&self) -> Result<T>;

    /// Returns the payment date of the cashflow.
    fn payment_date(&self) -> Date;
}

/// A [`SimpleCashflow`] is the most basic representation of a payable cashflow.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SimpleCashflow<T = f64>
where
    T: Scalar,
{
    amount: T,
    payment_date: Date,
}

impl<T> SimpleCashflow<T>
where
    T: Scalar,
{
    /// Creates a new [`SimpleCashflow`] with the given amount and payment date.
    pub const fn new(amount: T, payment_date: Date) -> Self {
        Self {
            amount,
            payment_date,
        }
    }
}

impl<T> Cashflow<T> for SimpleCashflow<T>
where
    T: Scalar,
{
    fn amount(&self) -> Result<T> {
        Ok(self.amount)
    }

    fn payment_date(&self) -> Date {
        self.payment_date
    }
}

impl From<SimpleCashflow<f64>> for SimpleCashflow<Recorded> {
    fn from(value: SimpleCashflow<f64>) -> Self {
        Self::new(Recorded::new(value.amount.value()), value.payment_date)
    }
}

impl From<SimpleCashflow<Recorded>> for SimpleCashflow<f64> {
    fn from(value: SimpleCashflow<Recorded>) -> Self {
        Self::new(value.amount.value(), value.payment_date)
    }
}
