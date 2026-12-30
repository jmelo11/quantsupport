//! Index observations, publication dates and implied forward rates.

use crate::{
    ad::{scalar::Scalar, Recorded},
    core::marketdatahandling::{
        fixingrequest::FixingRequest,
        marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
    },
    indices::marketindex::MarketIndex,
    time::{
        calendars::traits::IsCalendar, date::Date, enums::BusinessDayConvention, period::Period,
    },
    utils::errors::{QSError, Result},
};

/// Request for a forward rate between two dates for a given market index.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ForwardRateRequest {
    market_index: MarketIndex,
    fixing_date: Date,
    start_date: Option<Date>,
    end_date: Option<Date>,
}

impl ForwardRateRequest {
    /// Requests the most recent published rate for an index at a decision date.
    /// The interval begins on the publication date and spans one index tenor.
    /// The end follows the index calendar, including weekends for overnight rates.
    ///
    /// # Errors
    /// Rejects missing dates and indices without a rate tenor or calendar.
    pub fn published_on_or_before(index: &MarketIndex, date: Date) -> Result<Self> {
        if date == Date::empty() {
            return Err(QSError::InvalidValueErr("Missing observation date".into()));
        }
        let details = index.rate_index_details()?;
        let tenor = Period::from_frequency(details.frequency())
            .ok_or_else(|| QSError::InvalidValueErr(format!("Invalid tenor for {index}")))?;
        let calendar = details.calendar();
        let fixing = calendar.adjust(date, Some(BusinessDayConvention::Preceding));
        let end = calendar.advance(
            fixing,
            tenor,
            Some(BusinessDayConvention::ModifiedFollowing),
            false,
        )?;
        Ok(Self::new(index.clone(), fixing)
            .with_start_date(fixing)
            .with_end_date(end))
    }

    /// Requests just the publication, before requiring a projection curve.
    /// Loan construction and opening quotes can use a published reset even
    /// when the projection curve has not been built.
    ///
    /// # Errors
    /// Propagates missing mandatory history and invalid publications.
    pub fn request_published_rate(&self, market: &dyn MarketDataProvider) -> Result<Option<f64>> {
        let Some(fixing) = FixingRequest::for_rate(
            &self.market_index,
            self.fixing_date,
            market.evaluation_date(),
            market.anchor_fixings(),
        ) else {
            return Ok(None);
        };
        let request = MarketDataRequest::default().with_fixings_request(vec![fixing.clone()]);
        fixing.published_rate(&market.handle_request(&request)?)
    }

    /// Resolves this observation from an already requested market response.
    ///
    /// When `anchor_fixings` is true, observations before evaluation require
    /// stored fixings. Today's publication takes precedence over the forward.
    /// Missing today and future dates use the curve. False projects every
    /// observation using the index's native quote convention.
    /// Forecasts retain AD dependencies while stored fixings are constants.
    ///
    /// # Errors
    /// Rejects missing historical fixings, incomplete or invalid intervals,
    /// missing projection curves, and invalid implied-rate conversions.
    pub fn resolve_index_rate(
        &self,
        data: &MarketData,
        evaluation_date: Date,
        anchor_fixings: bool,
    ) -> Result<Recorded> {
        if let Some(request) = FixingRequest::for_rate(
            &self.market_index,
            self.fixing_date,
            evaluation_date,
            anchor_fixings,
        ) {
            if let Some(rate) = request.published_rate(data)? {
                return Ok(Recorded::scalar(rate));
            }
        }
        let start = self
            .start_date
            .ok_or_else(|| QSError::ValueNotSetErr("Index observation start".into()))?;
        let end = self
            .end_date
            .ok_or_else(|| QSError::ValueNotSetErr("Index observation end".into()))?;
        if end <= start {
            return Err(QSError::InvalidValueErr(
                "Index observation end must follow start".into(),
            ));
        }
        let element = data
            .constructed_elements()
            .discount_curves()
            .get(&self.market_index)
            .ok_or_else(|| {
                QSError::NotFoundErr(format!("Projection curve for {}", self.market_index))
            })?;
        let curve = element.curve();
        let growth = curve.discount_factor(start)? / curve.discount_factor(end)?;
        let definition = self.market_index.rate_index_details()?.rate_definition();
        let years = definition.day_counter().year_fraction(start, end);
        definition.rate_from_factor(growth, years)
    }

    /// Creates a new [`ForwardRateRequest`] with the specified market index and fixing date.
    #[must_use]
    pub const fn new(market_index: MarketIndex, fixing_date: Date) -> Self {
        Self {
            market_index,
            fixing_date,
            start_date: None,
            end_date: None,
        }
    }

    /// Sets the start date for the forward rate calculation.
    #[must_use]
    pub const fn with_start_date(mut self, start_date: Date) -> Self {
        self.start_date = Some(start_date);
        self
    }

    /// Sets the end date for the forward rate calculation.
    #[must_use]
    pub const fn with_end_date(mut self, end_date: Date) -> Self {
        self.end_date = Some(end_date);
        self
    }

    /// Returns the market index associated with this forward rate request.
    #[must_use]
    pub fn market_index(&self) -> MarketIndex {
        self.market_index.clone()
    }

    /// Borrows the index when collecting curve dependencies across many requests.
    #[must_use]
    pub const fn market_index_ref(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Returns the fixing date for which the forward rate is requested.
    #[must_use]
    pub const fn fixing_date(&self) -> Date {
        self.fixing_date
    }

    /// Returns the start date for the forward rate calculation, if set.
    #[must_use]
    pub const fn start_date(&self) -> Option<Date> {
        self.start_date
    }

    /// Returns the end date for the forward rate calculation, if set.
    #[must_use]
    pub const fn end_date(&self) -> Option<Date> {
        self.end_date
    }
}

#[cfg(test)]
mod tests {
    use crate::{indices::marketindex::MarketIndex, time::date::Date, utils::errors::Result};

    use super::ForwardRateRequest;

    #[test]
    fn overnight_observation_on_sunday_covers_the_weekend() -> Result<()> {
        let friday = Date::new(2026, 1, 16);
        let fixing = ForwardRateRequest::published_on_or_before(&MarketIndex::ESTR, friday + 2)?;
        assert_eq!(fixing.fixing_date(), friday);
        assert_eq!(fixing.start_date(), Some(friday));
        assert_eq!(fixing.end_date(), Some(friday + 3));
        assert!(
            ForwardRateRequest::published_on_or_before(&MarketIndex::ESTR, Date::empty()).is_err()
        );
        Ok(())
    }
}
