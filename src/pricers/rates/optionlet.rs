//! Shared lifecycle for one rate optionlet and a strip of optionlets.

use std::collections::HashSet;

use crate::{
    ad::{
        recorded::Recorded,
        recording::{Recording, RecordingScope},
    },
    core::{
        collateral::{DiscountPolicy, Discountable},
        evaluation::{evaluationresults::EvaluationResults, sensitivitymap::SensitivityMap},
        instrument::Instrument,
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            marketrequesttypes::{fixingrequest::FixingRequest, fxrequest::FXRequest},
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
    rates::{compounding::Compounding, interestrate::RateDefinition},
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::Strike,
};

/// Pricing assumptions shared by all coupons in a cap or floor.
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
    /// Requests the projection curve, model inputs and collateral discount curves.
    pub fn market_data_request(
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
            Some(vec![FXRequest::single(self.instrument.currency())]),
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

    /// Values all unsettled optionlets and collects the requested exposures.
    pub fn evaluate(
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

/// Curves and fixings for the benchmark and for discounting the coupon payment.
pub(super) struct OptionletMarket {
    data: MarketData,
    today: Date,
    projection_index: MarketIndex,
    discount_index: MarketIndex,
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
    /// Returns the index convention used to express a Hull–White payoff in bond prices.
    ///
    /// The ratio of the two discount factors equals one plus the simple rate
    /// times the index accrual fraction for both caplets and swaption coupons.
    ///
    /// # Errors
    /// Returns an error if the index has no rate definition or quotes compound
    /// or continuous interest.
    pub fn simple_index_definition(index: &MarketIndex) -> Result<RateDefinition> {
        let definition = index.rate_index_details()?.rate_definition();
        if definition.compounding() != Compounding::Simple {
            return Err(QSError::InvalidValueErr(format!(
                "Hull-White bond options require a simple interest index, received {index}"
            )));
        }
        Ok(definition)
    }

    /// Returns the valuation date from which time to fixing is measured.
    pub const fn today(&self) -> Date {
        self.today
    }

    /// Returns the index whose curve projects future coupon fixings.
    pub const fn projection_index(&self) -> &MarketIndex {
        &self.projection_index
    }

    /// Whether the benchmark curve also discounts the payment.
    pub fn uses_projection_for_discounting(&self) -> bool {
        self.projection_index == self.discount_index
    }

    fn observed_or_projected_rate(
        &self,
        coupon: &CapletFloorlet,
        index_rate: RateDefinition,
    ) -> Result<Recorded> {
        if coupon.fixing_date() < self.today && self.data.anchor_fixings() {
            return Ok(Recorded::from(
                self.get_fixing(&self.projection_index, coupon.fixing_date())?,
            ));
        }
        // The curve supplies discount factors. The index convention determines
        // how to annualize the implied return over the accrual period.
        let start = coupon.start_accrual_date();
        let end = coupon.end_accrual_date();
        let projection_curve = self
            .get_discount_curve_element(&self.projection_index)?
            .curve();
        let factor =
            projection_curve.discount_factor(start)? / projection_curve.discount_factor(end)?;
        let years = index_rate.day_counter().year_fraction(start, end);
        index_rate.rate_from_factor(factor, years)
    }

    /// Discounts a payment using the curve selected by the collateral policy.
    pub fn discount_payment(&self, payment_date: Date, amount: Recorded) -> Result<Recorded> {
        let curve = self
            .get_discount_curve_element(&self.discount_index)?
            .curve();
        Ok(curve.discount_factor(payment_date)? * amount)
    }

    fn unit_value(&self, coupon: &CapletFloorlet, model: Model) -> Result<Recorded> {
        let index_rate =
            if matches!(model, Model::HullWhite { .. }) && coupon.fixing_date() > self.today {
                Self::simple_index_definition(&self.projection_index)?
            } else {
                self.projection_index
                    .rate_index_details()?
                    .rate_definition()
            };
        let rate = self.observed_or_projected_rate(coupon, index_rate)?;
        // A relative rate-option strike is a proportional offset. Freeze the
        // resolved strike for the derivative of this valuation.
        let strike = match coupon.strike() {
            Strike::Absolute(strike) => strike,
            Strike::ATM => rate.value(),
            Strike::Relative(proportion) => rate.value() * (1.0 + proportion),
        };
        let index_day_counter = index_rate.day_counter();
        let coupon_day_counter = coupon.day_counter().unwrap_or(index_day_counter);
        let coupon_accrual_fraction = coupon_day_counter
            .year_fraction(coupon.start_accrual_date(), coupon.end_accrual_date());
        let inputs = OptionletInputs {
            coupon,
            rate,
            strike,
            index_day_counter,
            coupon_accrual_fraction,
        };
        if coupon.fixing_date() <= self.today {
            return inputs.intrinsic_value(self);
        }
        match model {
            Model::Black => inputs.black_value(self),
            Model::HullWhite { alpha, sigma } => inputs.hull_white_value(self, alpha, sigma),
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
            (!self.uses_projection_for_discounting()).then_some(&self.projection_index);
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

/// Benchmark fixing or forward, resolved strike and payment conventions for one coupon.
pub(super) struct OptionletInputs<'a> {
    coupon: &'a CapletFloorlet,
    rate: Recorded,
    strike: f64,
    index_day_counter: DayCounter,
    coupon_accrual_fraction: f64,
}

impl OptionletInputs<'_> {
    /// Returns the caplet or floorlet contract and its payment dates.
    pub const fn coupon(&self) -> &CapletFloorlet {
        self.coupon
    }

    /// Returns the observed or projected benchmark rate in decimal units.
    pub const fn rate(&self) -> Recorded {
        self.rate
    }

    /// Returns the absolute decimal strike fixed for this valuation.
    pub const fn strike(&self) -> f64 {
        self.strike
    }

    /// Returns the benchmark basis used to measure option expiry and accrual.
    pub const fn index_day_counter(&self) -> DayCounter {
        self.index_day_counter
    }

    /// Returns the contractual payment year fraction, including any override.
    pub const fn coupon_accrual_fraction(&self) -> f64 {
        self.coupon_accrual_fraction
    }

    /// Returns the discounted intrinsic payoff per unit of notional.
    pub fn intrinsic_value(&self, market: &OptionletMarket) -> Result<Recorded> {
        let payoff = match self.coupon.payoff_type() {
            CapletFloorletType::Caplet => self.rate - self.strike,
            CapletFloorletType::Floorlet => Recorded::from(self.strike) - self.rate,
        };
        let intrinsic = payoff.max(Recorded::zero());
        Ok(
            market.discount_payment(self.coupon.payment_date(), intrinsic)?
                * self.coupon_accrual_fraction,
        )
    }
}

/// Market and contracts shared by the Black and Hull–White examples.
#[cfg(test)]
pub(super) mod test_support {
    use std::{
        cell::RefCell,
        collections::{BTreeMap, HashMap},
        f64::consts::PI,
        rc::Rc,
    };

    use crate::{
        ad::recorded::Recorded,
        core::{
            elements::{
                curveelement::DiscountCurveElement,
                volatilitysurfaceelement::VolatilitySurfaceElement,
            },
            evaluation::evaluationresults::EvaluationResults,
            marketdatahandling::{
                constructedelementstore::ConstructedElementStore,
                marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
            },
            pricer::Pricer,
            request::Request,
            trade::Side,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        instruments::rates::{
            capfloor::{CapFloor, CapFloorTrade, CapFloorType},
            capletfloorlet::{CapletFloorlet, CapletFloorletType},
        },
        math::probability::normcdf::NormCDF,
        quotes::fxstore::FXStore,
        rates::{
            compounding::Compounding, interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        time::{
            date::Date,
            daycounter::DayCounter,
            enums::{Frequency, TimeUnit},
            period::Period,
        },
        utils::errors::{QSError, Result},
        volatility::{
            surfaces::interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            volatilityindexing::{F64Key, SmileType, Strike, VolatilityType},
        },
    };

    pub const NOTIONAL_USD: f64 = 1_000_000.0;
    pub const SIMPLE_RATE: f64 = 0.04;
    pub const BLACK_VOL: f64 = 0.20;
    pub const MEAN_REVERSION: f64 = 0.10;
    pub const SHORT_RATE_VOL: f64 = 0.01;
    const VOL_LABELS: [&str; 4] = ["vol_3m_low", "vol_3m_high", "vol_2y_low", "vol_2y_high"];

    pub fn today() -> Date {
        Date::new(2025, 1, 2)
    }

    pub struct FlatMarket {
        evaluation_date: Date,
        market_data: MarketData,
    }

    impl FlatMarket {
        /// Selects the currency for reporting the USD payment.
        pub fn with_reporting_currency(mut self, currency: Currency, fx: FXStore) -> Self {
            self.market_data = self
                .market_data
                .with_base_currency(currency)
                .with_fx_store(fx);
            self
        }

        /// Moves the valuation date across fixing and settlement boundaries.
        pub const fn set_evaluation_date(&mut self, date: Date) {
            self.evaluation_date = date;
        }

        /// Returns the curves, historical fixings and FX rates for this market.
        pub const fn market_data(&self) -> &MarketData {
            &self.market_data
        }

        /// Gives tests access to replace an observation or a volatility surface.
        pub const fn market_data_mut(&mut self) -> &mut MarketData {
            &mut self.market_data
        }
    }

    impl MarketDataProvider for FlatMarket {
        fn handle_request(&self, _: &MarketDataRequest) -> Result<MarketData> {
            Ok(self.market_data.clone())
        }

        fn evaluation_date(&self) -> Date {
            self.evaluation_date
        }
    }

    /// A USD discount curve with simple interest on the supplied annual basis.
    pub fn flat_market(rate: f64, curve_day_counter: DayCounter) -> FlatMarket {
        let index = MarketIndex::TermSOFR3m;
        let curve_rate =
            RateDefinition::new(curve_day_counter, Compounding::Simple, Frequency::Annual);
        let curve = FlatForwardTermStructure::new(today(), Recorded::from(rate), curve_rate)
            .with_pillar_label("discount_rate".into());
        let mut elements = ConstructedElementStore::default();
        elements.discount_curves_mut().insert(
            index.clone(),
            DiscountCurveElement::new(index, Rc::new(RefCell::new(curve))),
        );
        FlatMarket {
            evaluation_date: today(),
            market_data: MarketData::new(HashMap::new(), elements),
        }
    }

    /// All four Black quotes are equal, so a parallel shift has unit weight.
    pub fn black_market(rate: f64, volatility: f64) -> FlatMarket {
        let mut provider = flat_market(rate, DayCounter::Actual360);
        let index = MarketIndex::TermSOFR3m;
        let smile = BTreeMap::from([
            (F64Key::new(0.01), Recorded::from(volatility)),
            (F64Key::new(0.10), Recorded::from(volatility)),
        ]);
        let surface = InterpolatedVolatilitySurface::new(
            today(),
            index.clone(),
            BTreeMap::from([
                (Period::new(3, TimeUnit::Months), smile.clone()),
                (Period::new(2, TimeUnit::Years), smile),
            ]),
            VolatilityType::Black,
            SmileType::Strike,
        )
        .with_labels(&VOL_LABELS.map(str::to_owned));
        provider
            .market_data
            .constructed_elements_mut()
            .volatility_surfaces_mut()
            .insert(
                index.clone(),
                VolatilitySurfaceElement::new(index, Rc::new(RefCell::new(surface))),
            );
        provider
    }

    pub fn quarterly_coupon(
        start: Date,
        kind: CapletFloorletType,
        strike: Strike,
    ) -> CapletFloorlet {
        let end = start + Period::new(3, TimeUnit::Months);
        CapletFloorlet::new(
            format!("SOFR-{kind:?}-{start}"),
            MarketIndex::TermSOFR3m,
            Currency::USD,
            start,
            start,
            end,
            end,
            kind,
            strike,
        )
    }

    /// Four quarterly resets from one to two years after valuation.
    pub fn quarterly_strip(kind: CapFloorType, strike: Strike) -> CapFloorTrade {
        let coupon_kind = match kind {
            CapFloorType::Cap => CapletFloorletType::Caplet,
            CapFloorType::Floor => CapletFloorletType::Floorlet,
        };
        let start = today() + Period::new(1, TimeUnit::Years);
        let coupons = (0..4)
            .map(|quarter| {
                let reset = start + Period::new(3 * quarter, TimeUnit::Months);
                quarterly_coupon(reset, coupon_kind, strike)
            })
            .collect();
        let strip = CapFloor::new(
            format!("SOFR-{kind:?}-1Y-2Y"),
            coupons,
            MarketIndex::TermSOFR3m,
            Currency::USD,
            start,
            start + Period::new(1, TimeUnit::Years),
            kind,
            strike,
        );
        CapFloorTrade::new(strip, today(), NOTIONAL_USD, Side::LongReceive)
    }

    /// Independent simple-interest discount factors for this fixture.
    pub fn discount(date: Date) -> f64 {
        DayCounter::Actual360
            .year_fraction(today(), date)
            .mul_add(SIMPLE_RATE, 1.0)
            .recip()
    }

    pub fn forward(coupon: &CapletFloorlet) -> f64 {
        let start = coupon.start_accrual_date();
        let end = coupon.end_accrual_date();
        (discount(start) / discount(end) - 1.0) / DayCounter::Actual360.year_fraction(start, end)
    }

    /// Black value in USD and derivative per unit of decimal Black volatility.
    /// The caller supplies the expected strike separately from the contract.
    pub fn black_price_and_vega(coupon: &CapletFloorlet, strike: f64) -> (f64, f64) {
        let time_to_fixing = DayCounter::Actual360.year_fraction(today(), coupon.fixing_date());
        let accrual = DayCounter::Actual360
            .year_fraction(coupon.start_accrual_date(), coupon.end_accrual_date());
        let rate = forward(coupon);
        let deviation = BLACK_VOL * time_to_fixing.sqrt();
        let d1 = 0.5f64.mul_add(deviation, (rate / strike).ln() / deviation);
        let d2 = d1 - deviation;
        let premium = match coupon.payoff_type() {
            CapletFloorletType::Caplet => strike.mul_add(-d2.norm_cdf(), rate * d1.norm_cdf()),
            CapletFloorletType::Floorlet => {
                rate.mul_add(-(-d1).norm_cdf(), strike * (-d2).norm_cdf())
            }
        };
        let density = (-0.5 * d1 * d1).exp() / (2.0 * PI).sqrt();
        let scale = NOTIONAL_USD * accrual * discount(coupon.payment_date());
        (
            scale * premium,
            scale * rate * density * time_to_fixing.sqrt(),
        )
    }

    fn sensitivity(results: &EvaluationResults, label: &str) -> Result<f64> {
        let risk = results
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("optionlet sensitivities".into()))?;
        assert_eq!(risk.instrument_keys().len(), risk.exposure().len());
        risk.instrument_keys()
            .iter()
            .zip(risk.exposure())
            .find_map(|(name, value)| (name == label).then_some(*value))
            .ok_or_else(|| QSError::NotFoundErr(format!("sensitivity for {label}")))
    }

    pub fn parallel_vega(results: &EvaluationResults) -> Result<f64> {
        VOL_LABELS
            .iter()
            .map(|label| sensitivity(results, label))
            .sum()
    }

    /// Compare the derivative per unit rate with a 0.1 bp central bump.
    pub fn check_curve_risk<P: Pricer>(
        engine: &P,
        trade: &P::Item,
        market: impl Fn(f64) -> FlatMarket,
    ) -> Result<()> {
        let results = engine.evaluate(
            trade,
            &[Request::Value, Request::Sensitivities],
            &market(SIMPLE_RATE),
        )?;
        let derivative = sensitivity(&results, "discount_rate")?;
        let price_at = |rate| {
            engine
                .evaluate(trade, &[Request::Value], &market(rate))?
                .price()
                .ok_or_else(|| QSError::ValueNotSetErr("optionlet price".into()))
        };
        let bump = 1e-5;
        let central =
            (price_at(SIMPLE_RATE + bump)? - price_at(SIMPLE_RATE - bump)?) / (2.0 * bump);
        assert!(central.abs() > 0.0);
        assert!(
            (derivative - central).abs() < 1e-5 * central.abs(),
            "rate derivative {derivative} vs central difference {central}"
        );
        Ok(())
    }
}
