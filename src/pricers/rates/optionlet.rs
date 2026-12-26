//! Shared lifecycle for one rate optionlet and a strip of optionlets.

use super::{
    closedformblackcapletpricer::black_value, closedformhullwhitecapletpricer::hull_white_value,
};
use crate::{
    ad::{Recorded, Recording, RecordingScope},
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluationresults::{EvaluationResults, SensitivityMap},
        instrument::Instrument,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            fixingrequest::FixingRequest,
            fxrequest::FxRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        },
        pricerstate::PricerState,
        request::Request,
        trade::Trade,
    },
    indices::marketindex::MarketIndex,
    instruments::rates::{
        capfloor::CapFloorTrade,
        capletfloorlet::{CapletFloorlet, CapletFloorletTrade, CapletFloorletType},
    },
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::Strike,
};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(super) enum Model {
    Black,
    HullWhite { alpha: f64, sigma: f64 },
}

impl Model {
    fn validate(self) -> Result<()> {
        if let Self::HullWhite { alpha, sigma } = self {
            if !alpha.is_finite() || alpha <= 0.0 || !sigma.is_finite() || sigma < 0.0 {
                return Err(QSError::InvalidValueErr(
                    "Hull-White requires finite alpha > 0 and finite sigma >= 0".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Keep trade direction and size outside the model-specific unit payoff.
pub(super) struct Position<'a> {
    instrument: &'a dyn Discountable,
    identifier: String,
    optionlets: &'a [CapletFloorlet],
    index: MarketIndex,
    signed_notional: f64,
}

impl<'a> From<&'a CapFloorTrade> for Position<'a> {
    fn from(trade: &'a CapFloorTrade) -> Self {
        let instrument = trade.instrument();
        Self {
            instrument,
            identifier: instrument.identifier(),
            optionlets: instrument.caplet_floorlets(),
            index: instrument.market_index(),
            signed_notional: trade.notional() * trade.side().sign(),
        }
    }
}

impl<'a> From<&'a CapletFloorletTrade> for Position<'a> {
    fn from(trade: &'a CapletFloorletTrade) -> Self {
        let instrument = trade.instrument();
        Self {
            instrument,
            identifier: instrument.identifier(),
            optionlets: std::slice::from_ref(instrument),
            index: instrument.market_index(),
            signed_notional: trade.notional() * trade.side().sign(),
        }
    }
}

impl Position<'_> {
    pub(super) fn market_data_request(
        &self,
        model: Model,
        policy: Option<&dyn DiscountPolicy>,
    ) -> MarketDataRequest {
        let mut elements = vec![ConstructedElementRequest::DiscountCurve {
            market_index: self.index.clone(),
        }];
        if matches!(model, Model::Black) {
            elements.push(ConstructedElementRequest::VolatilitySurface {
                market_index: self.index.clone(),
            });
        }
        if let Some(policy) = policy {
            let mut seen = HashSet::from([self.index.clone()]);
            for market_index in policy.discount_indices() {
                if seen.insert(market_index.clone()) {
                    elements.push(ConstructedElementRequest::DiscountCurve { market_index });
                }
            }
        }
        MarketDataRequest::new(
            Some(elements),
            Some(Vec::new()),
            Some(vec![FxRequest::single(self.instrument.currency())]),
        )
    }

    fn historical_fixings(&self, ctx: &impl MarketDataProvider) -> Vec<FixingRequest> {
        if !ctx.anchor_fixings() {
            return Vec::new();
        }
        let today = ctx.evaluation_date();
        self.optionlets
            .iter()
            .filter(|coupon| coupon.fixing_date() < today && coupon.payment_date() >= today)
            .map(|coupon| FixingRequest::new(coupon.market_index(), coupon.fixing_date()))
            .collect()
    }

    pub(super) fn evaluate(
        self,
        model: Model,
        policy: Option<&dyn DiscountPolicy>,
        requests: &[Request],
        ctx: &impl MarketDataProvider,
    ) -> Result<EvaluationResults> {
        let today = ctx.evaluation_date();
        if self
            .optionlets
            .iter()
            .all(|coupon| coupon.payment_date() < today)
        {
            return Ok(EvaluationResults::new(today, self.identifier)
                .with_price(0.0)
                .with_sensitivities(SensitivityMap::default()));
        }

        model.validate()?;
        let request = self
            .market_data_request(model, policy)
            .with_fixings_request(self.historical_fixings(ctx));
        let discount_index = match policy {
            Some(policy) => policy.accept(self.instrument)?,
            None => self.index.clone(),
        };
        let mut market = OptionletMarket {
            data: ctx.handle_request(&request)?,
            today,
            projection_index: self.index,
            discount_index,
        };
        let mut results = EvaluationResults::new(today, self.identifier);
        let price_requested = requests.contains(&Request::Value);
        let risk_requested = requests.contains(&Request::Sensitivities);
        if !price_requested && !risk_requested {
            return Ok(results);
        }

        // Every position owns one capture and at most one reverse pass, even
        // when a caller requests the same measure more than once.
        let _scope = RecordingScope::new();
        Recording::start();
        market.register_pillars()?;
        let mut value = Recorded::zero();
        for coupon in self
            .optionlets
            .iter()
            .filter(|coupon| coupon.payment_date() >= today)
        {
            value += market.unit_value(coupon, model)? * self.signed_notional;
        }
        let source = self.instrument.currency();
        if let Some(target) = market
            .data
            .base_currency()
            .filter(|target| *target != source)
        {
            value *= market.get_exchange_rate(source, target)?;
        }
        Recording::stop();

        if price_requested {
            results = results.with_price(value.value());
        }
        if risk_requested {
            value.differentiate()?;
            results = results.with_sensitivities(market.sensitivities(model)?);
        }
        Ok(results)
    }
}

pub(super) struct OptionletMarket {
    data: MarketData,
    pub(super) today: Date,
    pub(super) projection_index: MarketIndex,
    pub(super) discount_index: MarketIndex,
}

impl PricerState for OptionletMarket {
    fn get_market_data_reponse(&self) -> Option<&MarketData> {
        Some(&self.data)
    }

    fn get_market_data_reponse_mut(&mut self) -> Option<&mut MarketData> {
        Some(&mut self.data)
    }
}

impl OptionletMarket {
    fn observed_or_projected_rate(&self, coupon: &CapletFloorlet) -> Result<Recorded> {
        if coupon.fixing_date() < self.today && self.data.anchor_fixings() {
            return Ok(Recorded::from(
                self.get_fixing(&self.projection_index, coupon.fixing_date())?,
            ));
        }
        let rate = self
            .projection_index
            .rate_index_details()?
            .rate_definition();
        self.get_discount_curve_element(&self.projection_index)?
            .curve()
            .forward_rate(
                coupon.start_accrual_date(),
                coupon.end_accrual_date(),
                rate.compounding(),
                rate.frequency(),
            )
    }

    pub(super) fn payment_discount(&self, coupon: &CapletFloorlet) -> Result<Recorded> {
        self.get_discount_curve_element(&self.discount_index)?
            .curve()
            .discount_factor(coupon.payment_date())
    }

    fn unit_value(&self, coupon: &CapletFloorlet, model: Model) -> Result<Recorded> {
        let rate = self.observed_or_projected_rate(coupon)?;
        // A relative rate-option strike is a proportional offset. Freeze the
        // resolved strike for the derivative of this valuation.
        let strike = match coupon.strike() {
            Strike::Absolute(strike) => strike,
            Strike::Atm => rate.value(),
            Strike::Relative(proportion) => rate.value() * (1.0 + proportion),
        };
        let index_day_counter = self
            .projection_index
            .rate_index_details()?
            .rate_definition()
            .day_counter();
        let accrual = coupon
            .day_counter()
            .unwrap_or(index_day_counter)
            .year_fraction(coupon.start_accrual_date(), coupon.end_accrual_date());
        let inputs = OptionletInputs {
            coupon,
            rate,
            strike,
            index_day_counter,
            accrual,
        };
        if coupon.fixing_date() <= self.today {
            return inputs.intrinsic_value(self);
        }
        match model {
            Model::Black => black_value(&inputs, self),
            Model::HullWhite { alpha, sigma } => hull_white_value(&inputs, self, alpha, sigma),
        }
    }

    fn sensitivities(&self, model: Model) -> Result<SensitivityMap> {
        let mut labels = Vec::new();
        let mut exposures = Vec::new();
        let mut collect = |label: String, pillar: &Recorded| -> Result<()> {
            labels.push(label);
            exposures.push(pillar.derivative()?.value());
            Ok(())
        };
        let projection =
            (self.projection_index != self.discount_index).then_some(&self.projection_index);
        for index in std::iter::once(&self.discount_index).chain(projection) {
            let curve = self.get_discount_curve_element(index)?.curve();
            for (label, pillar) in curve.pillars().unwrap_or_default() {
                collect(label, pillar)?;
            }
        }
        if matches!(model, Model::Black) {
            let surface = self
                .get_volatility_surface_element(&self.projection_index)?
                .surface();
            for (label, pillar) in surface.pillars().unwrap_or_default() {
                collect(label, pillar)?;
            }
        }
        for (label, exposure) in self.get_fx_sensitivities()? {
            labels.push(label);
            exposures.push(exposure);
        }
        SensitivityMap::default()
            .with_instrument_keys(&labels)
            .with_exposure(&exposures)
            .aggregate()
    }
}

pub(super) struct OptionletInputs<'a> {
    pub(super) coupon: &'a CapletFloorlet,
    pub(super) rate: Recorded,
    pub(super) strike: f64,
    pub(super) index_day_counter: DayCounter,
    pub(super) accrual: f64,
}

impl OptionletInputs<'_> {
    pub(super) fn intrinsic_value(&self, market: &OptionletMarket) -> Result<Recorded> {
        let payoff = match self.coupon.payoff_type() {
            CapletFloorletType::Caplet => self.rate - self.strike,
            CapletFloorletType::Floorlet => Recorded::from(self.strike) - self.rate,
        };
        Ok(market.payment_discount(self.coupon)? * payoff.max(Recorded::zero()) * self.accrual)
    }
}
