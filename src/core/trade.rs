use crate::{core::instrument::Instrument, time::date::Date};

/// Direction of a position or cashflow leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Side {
    /// Short position or paying leg.
    ShortPay,
    /// Long position or receiving leg.
    LongReceive,
}

impl Side {
    /// Returns +1 for a long position or receiving leg and −1 for a short position or paying leg.
    #[must_use]
    pub const fn sign(&self) -> f64 {
        match self {
            Self::ShortPay => -1.0,
            Self::LongReceive => 1.0,
        }
    }
}

/// A position in a particular instrument.
pub trait Trade<I: Instrument>: Send + Sync {
    /// Returns the associated instrument of the trade.
    fn instrument(&self) -> &I;

    /// Date of execution of the trade.
    fn trade_date(&self) -> Date;

    /// Side associated with the trade.
    fn side(&self) -> Side;
}
