use crate::{core::instrument::Instrument, time::date::Date};

/// Contractual direction from the perspective of the holder of the reported position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// The holder pays a positive contractual amount or holds a short position.
    PayShort,
    /// The holder receives a positive contractual amount or holds a long position.
    LongReceive,
}

impl Side {
    /// Returns the counterparty's side of the same payment.
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::PayShort => Self::LongReceive,
            Self::LongReceive => Self::PayShort,
        }
    }

    /// Returns the settlement side of a finite net balance from the holder's perspective.
    /// A fully offset balance uses the receive side by convention.
    #[must_use]
    pub const fn from_net_amount(balance: f64) -> Self {
        if balance < 0.0 {
            Self::PayShort
        } else {
            Self::LongReceive
        }
    }

    /// Multiplier for converting a contractual amount to the holder's signed amount.
    /// A positive contractual payment is received on `LongReceive` and paid on `PayShort`.
    #[must_use]
    pub const fn sign(&self) -> f64 {
        match self {
            Self::PayShort => -1.0,
            Self::LongReceive => 1.0,
        }
    }
}

/// A [`Trade<I>`] represent a position taken on a particular instrument.
pub trait Trade<I: Instrument>: Send + Sync {
    /// Returns the associated instrument of the trade.
    fn instrument(&self) -> &I;

    /// Date of execution of the trade.
    fn trade_date(&self) -> Date;

    /// Side associated with the trade.
    fn side(&self) -> Side;
}
