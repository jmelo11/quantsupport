use crate::{
    ad::scalar::Scalar,
    indices::marketindex::MarketIndex,
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// Request for a discount factor for a given market index and date.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct DiscountRequest {
    market_index: MarketIndex,
    date: Date,
}

impl DiscountRequest {
    /// Creates a new [`DiscountRequest`] with the specified market index and date.
    #[must_use]
    pub const fn new(market_index: MarketIndex, date: Date) -> Self {
        Self { market_index, date }
    }

    /// Price a payment on a curve observed before the valuation cut.
    ///
    /// For an opening curve with discounts 0.98 at the cut and 0.95 at
    /// maturity the forward discount is 0.95 / 0.98. This same ratio
    /// values an opening offer and rolls a deterministic curve down a path.
    /// Both discounts retain their sensitivity to the curve inputs.
    ///
    /// # Errors
    /// Rejects past payments, invalid discounts and unavailable curve values.
    pub fn conditional_discount<T: Scalar>(
        &self,
        cut: Date,
        mut opening_discount: impl FnMut(Date) -> Result<T>,
    ) -> Result<T> {
        if self.date < cut {
            return Err(QSError::InvalidValueErr(format!(
                "Past discount date {}",
                self.date
            )));
        }
        if self.date == cut {
            return Ok(T::one());
        }
        let payment = opening_discount(self.date)?;
        let anchor = opening_discount(cut)?;
        if !anchor.value().is_finite()
            || anchor <= 0.0
            || !payment.value().is_finite()
            || payment <= 0.0
        {
            return Err(QSError::InvalidValueErr(format!(
                "Invalid {} discount from {cut} to {}",
                self.market_index, self.date
            )));
        }
        let forward = payment.div_val(anchor);
        if !forward.value().is_finite() || forward <= 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "Invalid {} forward discount from {cut} to {}",
                self.market_index, self.date
            )));
        }
        Ok(forward)
    }

    /// Returns the market index associated with this discount request.
    #[must_use]
    pub fn market_index(&self) -> MarketIndex {
        self.market_index.clone()
    }

    /// Borrows the curve key when matching a request against a prepared path.
    #[must_use]
    pub const fn market_index_ref(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Returns the date for which the discount factor is requested.
    #[must_use]
    pub const fn date(&self) -> Date {
        self.date
    }
}

#[cfg(test)]
mod tests {
    use crate::{indices::marketindex::MarketIndex, time::date::Date, utils::errors::Result};

    use super::DiscountRequest;

    #[test]
    fn forward_discount_is_relative_to_the_cut_even_at_negative_rates() -> Result<()> {
        let start = Date::new(2026, 1, 15);
        let request = DiscountRequest::new(MarketIndex::ESTR, start + 365);
        let discount = request.conditional_discount(start, |date| {
            Ok(if date == start { 0.98_f64 } else { 1.01 })
        })?;
        assert!((discount - 1.01 / 0.98).abs() < 1e-14);
        assert_eq!(
            request
                .conditional_discount(start + 365, |_| -> Result<f64> { panic!("cash today") })?,
            1.0
        );
        assert!(request
            .conditional_discount(start + 366, |_| Ok(1.0))
            .is_err());
        for (opening, payment) in [(1e-250, 1e250), (1e250, 1e-250)] {
            assert!(request
                .conditional_discount(start, |date| Ok(if date == start {
                    opening
                } else {
                    payment
                }))
                .is_err());
        }
        for invalid in [0.0, f64::INFINITY, f64::NAN, -0.01] {
            assert!(request
                .conditional_discount(start, |date| Ok(if date == start { invalid } else { 1.0 }))
                .is_err());
            assert!(request
                .conditional_discount(start, |date| Ok(if date == start { 1.0 } else { invalid }))
                .is_err());
        }
        Ok(())
    }
}
