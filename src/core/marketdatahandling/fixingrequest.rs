use crate::{
    core::marketdatahandling::marketdata::MarketData,
    indices::marketindex::MarketIndex,
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// One index publication, identified by its index and fixing date.
/// Use [`Self::for_rate`] to apply the valuation cut before requesting history.
#[derive(Clone)]
pub struct FixingRequest {
    market_index: MarketIndex,
    date: Date,
    missing_fixing_allowed: bool,
}

impl FixingRequest {
    /// Creates a new [`FixingRequest`] with the specified market index and date.
    #[must_use]
    pub const fn new(market_index: MarketIndex, date: Date) -> Self {
        Self {
            market_index,
            date,
            missing_fixing_allowed: false,
        }
    }

    /// Selects the publication available at the valuation cut for an interest rate.
    ///
    /// With anchoring, yesterday's rate is mandatory and today's rate is optional.
    /// For example, a 0% publication today overrides the forward, while no
    /// publication leaves the forward in force. Future observations and every
    /// observation in projection-only mode bypass the fixing store.
    #[must_use]
    pub fn for_rate(
        index: &MarketIndex,
        fixing_date: Date,
        evaluation_date: Date,
        anchor_fixings: bool,
    ) -> Option<Self> {
        (anchor_fixings && fixing_date <= evaluation_date).then(|| {
            Self::new(index.clone(), fixing_date)
                .with_missing_fixing_allowed(fixing_date == evaluation_date)
        })
    }

    /// Reads the annual decimal rate from a response. An absent optional rate
    /// means the caller must forecast it from the index curve.
    ///
    /// # Errors
    /// Rejects missing required observations and non-finite publications.
    pub fn published_rate(&self, market: &MarketData) -> Result<Option<f64>> {
        let rate = market
            .fixings()
            .get(&self.market_index)
            .and_then(|history| history.get(&self.date))
            .copied();
        self.check_publication(rate)
    }

    /// Check a supplied observation against this request. Overnight coupons
    /// ask for daily observations through a callback, using the same absence
    /// and validity rules as a market response. Finite negative rates are valid.
    ///
    /// # Errors
    /// Rejects missing required observations and non-finite publications.
    pub fn check_publication(&self, rate: Option<f64>) -> Result<Option<f64>> {
        match rate {
            Some(value) if !value.is_finite() => Err(QSError::InvalidValueErr(format!(
                "Non-finite {} fixing for {}",
                self.market_index, self.date
            ))),
            None if !self.missing_fixing_allowed => Err(QSError::NotFoundErr(format!(
                "Missing {} fixing for {}",
                self.market_index, self.date
            ))),
            _ => Ok(rate),
        }
    }

    /// Sets whether a missing fixing may be omitted from the market-data response.
    /// Missing fixings return an error by default. When set to true, the
    /// caller must handle the absent observation, for example by forecasting
    /// today's unpublished overnight rate.
    #[must_use]
    pub const fn with_missing_fixing_allowed(mut self, allowed: bool) -> Self {
        self.missing_fixing_allowed = allowed;
        self
    }

    /// Whether an unavailable observation may be omitted from the response.
    #[must_use]
    pub const fn missing_fixing_allowed(&self) -> bool {
        self.missing_fixing_allowed
    }

    /// Returns the market index associated with the fixing request.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Returns the date associated with the fixing request.
    #[must_use]
    pub const fn date(&self) -> Date {
        self.date
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_publication_at_the_cut_can_be_optional() {
        let cut = Date::new(2026, 1, 15);
        let request = |date, anchor| FixingRequest::for_rate(&MarketIndex::ESTR, date, cut, anchor);
        assert!(request(cut - 1, true).is_some_and(|fixing| !fixing.missing_fixing_allowed()));
        assert!(request(cut, true).is_some_and(|fixing| fixing.missing_fixing_allowed()));
        assert!(request(cut + 1, true).is_none());
        for date in [cut - 1, cut, cut + 1] {
            assert!(request(date, false).is_none());
        }
    }

    #[test]
    fn missing_and_invalid_observations_have_different_meanings() {
        use crate::core::marketdatahandling::constructedelementstore::ConstructedElementStore;
        use std::collections::{BTreeMap, HashMap};

        let date = Date::new(2026, 1, 15);
        let index = MarketIndex::EURIBOR12m;
        let request = FixingRequest::new(index.clone(), date);
        let empty = MarketData::new(HashMap::new(), ConstructedElementStore::default());
        assert!(request.published_rate(&empty).is_err());
        let optional = request.with_missing_fixing_allowed(true);
        assert!(matches!(optional.published_rate(&empty), Ok(None)));
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let rates = HashMap::from([(index.clone(), BTreeMap::from([(date, value)]))]);
            let invalid = MarketData::new(rates, ConstructedElementStore::default());
            assert!(matches!(
                optional.published_rate(&invalid),
                Err(QSError::InvalidValueErr(_))
            ));
        }
    }

    #[test]
    fn missing_fixings_require_explicit_permission() {
        let date = Date::new(2026, 10, 9);
        let request = FixingRequest::new(MarketIndex::SOFR, date);
        assert!(!request.missing_fixing_allowed());
        let request = request.with_missing_fixing_allowed(true);
        assert!(request.missing_fixing_allowed());
        assert_eq!(request.market_index(), &MarketIndex::SOFR);
        assert_eq!(request.date(), date);
        assert!(!request
            .with_missing_fixing_allowed(false)
            .missing_fixing_allowed());
    }
}
