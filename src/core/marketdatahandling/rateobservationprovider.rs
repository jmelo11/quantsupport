//! Dated access to interest-rate observations for valuation and simulation.

use crate::{
    ad::{scalar::Scalar, Recorded},
    core::marketdatahandling::{
        discountrequest::DiscountRequest, forwardraterequest::ForwardRateRequest,
        marketdata::MarketDataProvider,
    },
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// The prices and resets a desk may use at one observation date.
///
/// A 1 June quote may use the price *today* of EUR 1 payable in December.
/// The December reset remains unknown, even when the path is already in
/// memory. Both lookups take the same keys used by pricers and simulations.
///
/// [Opening providers](MarketDataProvider) resolve ordinary valuation requests.
/// A prepared path reads typed responses at the cut. In particular a simulated
/// fixing can have curve and volatility derivatives, while a publication in
/// [`MarketData`](crate::core::marketdatahandling::marketdata::MarketData) is a historical number. Copying path rates to the fixing
/// store would lose those derivatives and allow access to future resets.
pub trait RateObservationProvider<T: Scalar> {
    /// Last date for which a realized reset may be read.
    fn observation_date(&self) -> Date;

    /// Price of one unit of the curve currency paid at the requested maturity.
    ///
    /// # Errors
    /// Rejects past maturities and unavailable discounts.
    fn discount_factor(&self, request: &DiscountRequest) -> Result<T>;

    /// Annual decimal rate set at the requested fixing date. For a reset
    /// visible today the valuation cut determines whether to use the published
    /// rate or a projection over the contractual index tenor.
    ///
    /// # Errors
    /// Rejects a future fixing, missing required history or an invalid tenor.
    fn index_fixing(&self, request: &ForwardRateRequest) -> Result<T>;
}

impl<P: MarketDataProvider> RateObservationProvider<Recorded> for P {
    fn observation_date(&self) -> Date {
        self.evaluation_date()
    }

    fn discount_factor(&self, request: &DiscountRequest) -> Result<Recorded> {
        let index = request.market_index_ref();
        if request.date() < self.evaluation_date() {
            return Err(QSError::InvalidValueErr(format!(
                "Past discount date {}",
                request.date()
            )));
        }
        if request.date() == self.evaluation_date() {
            return Ok(Recorded::constant(1.0));
        }
        let response = self.valuation_curves(&[index])?;
        let curve = response
            .constructed_elements()
            .discount_curve(index)
            .ok_or_else(|| QSError::NotFoundErr(format!("Discount curve for {index}")))?;
        let curve = curve.curve();
        request.conditional_discount(self.evaluation_date(), |date| curve.discount_factor(date))
    }

    fn index_fixing(&self, request: &ForwardRateRequest) -> Result<Recorded> {
        if request.fixing_date() > self.evaluation_date() {
            return Err(QSError::InvalidValueErr(format!(
                "Future fixing for {} on {}",
                request.market_index_ref(),
                request.fixing_date()
            )));
        }
        if let Some(rate) = request.request_published_rate(self)? {
            return Ok(Recorded::constant(rate));
        }
        let response = self.valuation_curves(&[request.market_index_ref()])?;
        request.resolve_index_rate(&response, self.evaluation_date(), false)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use crate::{
        ad::{Recorded, Recording, RecordingScope},
        core::{
            elements::curveelement::DiscountCurveElement,
            marketdatahandling::{
                constructedelementstore::ConstructedElementStore, discountrequest::DiscountRequest,
                forwardraterequest::ForwardRateRequest,
            },
            pricingcontext::PricingContext,
        },
        indices::marketindex::MarketIndex,
        quotes::{fixingstore::FixingStore, quotestore::QuoteStore},
        rates::{
            compounding::Compounding, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{date::Date, daycounter::DayCounter, enums::Frequency},
        utils::errors::{QSError, Result},
    };

    use super::RateObservationProvider;

    #[test]
    fn discount_is_relative_to_the_cut_and_preserves_curve_risk() -> Result<()> {
        let _scope = RecordingScope::new();
        Recording::start();
        let cut = Date::new(2026, 1, 15);
        let rate = Recorded::new(0.04);
        let curve = FlatForwardTermStructure::new(
            cut - 30,
            rate,
            RateDefinition::new(
                DayCounter::Actual365,
                Compounding::Continuous,
                Frequency::Annual,
            ),
        );
        let mut elements = ConstructedElementStore::default();
        elements.discount_curves_mut().insert(
            MarketIndex::ESTR,
            DiscountCurveElement::new(MarketIndex::ESTR, Rc::new(RefCell::new(curve))),
        );
        let context = PricingContext::new()
            .with_quote_store(QuoteStore::new(cut))
            .with_constructed_elements(elements);
        let discount =
            context.discount_factor(&DiscountRequest::new(MarketIndex::ESTR, cut + 365))?;
        discount.differentiate()?;
        let expected = (-0.04_f64).exp();
        assert!((discount.value() - expected).abs() < 1e-14);
        assert!((rate.derivative()?.value() + expected).abs() < 1e-14);
        assert!(matches!(
            context.discount_factor(&DiscountRequest::new(MarketIndex::ESTR, cut - 1)),
            Err(QSError::InvalidValueErr(_))
        ));
        assert!(matches!(
            context.discount_factor(&DiscountRequest::new(MarketIndex::EURIBOR3m, cut + 1)),
            Err(QSError::NotFoundErr(_))
        ));
        Ok(())
    }

    #[test]
    fn a_published_zero_is_distinct_from_missing_history_or_a_future_fixing() -> Result<()> {
        let cut = Date::new(2026, 1, 15);
        let mut history = FixingStore::default();
        history.add_fixing(&MarketIndex::ESTR, cut, 0.0);
        history.add_fixing(&MarketIndex::ESTR, cut + 1, 0.08);
        let context = PricingContext::new()
            .with_quote_store(QuoteStore::new(cut))
            .with_fixing_store(history);
        let fixing = |date| context.index_fixing(&ForwardRateRequest::new(MarketIndex::ESTR, date));
        assert_eq!(fixing(cut)?.value(), 0.0);
        // Cash today needs no curve. A past payment fails before any lookup.
        let discount =
            |date| context.discount_factor(&DiscountRequest::new(MarketIndex::ESTR, date));
        assert_eq!(discount(cut)?.value(), 1.0);
        assert!(matches!(
            discount(cut - 1),
            Err(QSError::InvalidValueErr(_))
        ));
        assert!(matches!(fixing(cut - 1), Err(QSError::NotFoundErr(_))));
        assert!(matches!(fixing(cut + 1), Err(QSError::InvalidValueErr(_))));
        Ok(())
    }
}
