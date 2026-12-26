use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{
    core::collateral::Discountable,
    indices::marketindex::MarketIndex,
    math::interpolation::interpolator::Interpolator,
    quotes::{
        calibrationinstrument::CalibrationInstrument,
        quote::{CalibrationInstrumentType, Level},
        quoteselector::QuoteSelector,
    },
    rates::bootstrapping::bootstrapdiscountpolicy::BootstrapDiscountPolicy,
    time::{date::Date, daycounter::DayCounter},
    utils::errors::{QSError, Result},
};

use super::quotedcurve::QuotedCurve;

/// Construction specification for a curve, including market identity,
/// conventions, and instrument/direct quote identifiers or composite component indices.
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct CurveConfiguration {
    market_index: MarketIndex,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_index: Option<MarketIndex>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spread_index: Option<MarketIndex>,
    #[serde(default = "default_day_counter")]
    day_counter: DayCounter,
    #[serde(default = "default_interpolator")]
    interpolator: Interpolator,
    #[serde(default = "default_enable_extrapolation")]
    enable_extrapolation: bool,
    /// Instrument or direct curve quote identifiers that define this curve.
    #[serde(default)]
    quotes: Vec<String>,
    #[serde(skip)]
    reference_date: Option<Date>,
    #[serde(skip)]
    calibration_instruments: Option<Vec<CalibrationInstrument>>,
    #[serde(skip)]
    quoted_curve: Option<QuotedCurve>,
}

/// Uses Actual/360 when configuration omits the day-count convention.
const fn default_day_counter() -> DayCounter {
    DayCounter::Actual360
}
/// Uses log-linear interpolation when configuration omits the curve interpolator.
const fn default_interpolator() -> Interpolator {
    Interpolator::LogLinear
}
/// Enables curve extrapolation when configuration omits that setting.
const fn default_enable_extrapolation() -> bool {
    true
}

impl CurveConfiguration {
    /// Replaces the quote identifiers while retaining construction conventions.
    #[must_use]
    pub fn with_quotes(mut self, quotes: Vec<String>) -> Self {
        self.quotes = quotes;
        self
    }

    /// Creates a curve specification.
    #[must_use]
    pub const fn new(
        market_index: MarketIndex,
        day_counter: DayCounter,
        interpolator: Interpolator,
        enable_extrapolation: bool,
        quotes: Vec<String>,
    ) -> Self {
        Self {
            market_index,
            base_index: None,
            spread_index: None,
            day_counter,
            interpolator,
            enable_extrapolation,
            quotes,
            reference_date: None,
            calibration_instruments: None,
            quoted_curve: None,
        }
    }

    /// Creates a composite curve whose discount factors multiply those of its components.
    /// The components supply the curve conventions and must share a date and day count.
    #[must_use]
    pub fn composite(
        market_index: MarketIndex,
        base_index: MarketIndex,
        spread_index: MarketIndex,
    ) -> Self {
        Self {
            base_index: Some(base_index),
            spread_index: Some(spread_index),
            ..Self::new(
                market_index,
                default_day_counter(),
                default_interpolator(),
                true,
                Vec::new(),
            )
        }
    }

    /// Returns the base and spread indices for a composite curve.
    #[must_use]
    pub const fn composite_components(&self) -> Option<(&MarketIndex, &MarketIndex)> {
        match (&self.base_index, &self.spread_index) {
            (Some(base), Some(spread)) => Some((base, spread)),
            _ => None,
        }
    }

    /// Validates that the definition uses quotes or a complete pair of composite indices.
    ///
    /// # Errors
    /// Returns an error for partial composite definitions, quotes on a composite,
    /// or a composite referencing itself.
    pub fn validate_definition(&self) -> Result<()> {
        match (&self.base_index, &self.spread_index) {
            (None, None) => Ok(()),
            (Some(base), Some(spread)) => {
                if !self.quotes.is_empty() {
                    return Err(QSError::InvalidValueErr(
                        "Composite curves cannot supply quote identifiers".into(),
                    ));
                }
                if base == &self.market_index || spread == &self.market_index {
                    return Err(QSError::InvalidValueErr(format!(
                        "Circular dependency: composite curve {} references itself",
                        self.market_index
                    )));
                }
                Ok(())
            }
            _ => Err(QSError::InvalidValueErr(
                "Composite curves require both base_index and spread_index".into(),
            )),
        }
    }

    /// Returns the configured instrument or direct curve quote identifiers.
    #[must_use]
    pub fn quotes(&self) -> &[String] {
        &self.quotes
    }

    /// Returns the market index for this spec.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Resolves configured quote identifiers into calibration instruments or
    /// direct discount-factor/zero-rate pillars.
    ///
    /// # Errors
    /// Returns an error if a quote is not found, quote levels are missing,
    /// or a pillar date cannot be inferred.
    pub fn resolve(
        &mut self,
        selector: &impl QuoteSelector,
        level: Level,
        fx_spot: Option<f64>,
    ) -> Result<()> {
        let mut instruments = Vec::new();
        self.calibration_instruments = None;
        self.quoted_curve = None;
        self.reference_date = Some(selector.reference_date());

        self.validate_definition()?;
        if self.composite_components().is_some() {
            self.calibration_instruments = Some(instruments);
            return Ok(());
        }

        let quotes = self
            .quotes
            .iter()
            .map(|id| {
                selector
                    .select(id)
                    .ok_or_else(|| QSError::NotFoundErr(format!("Quote {id} not found in quotes.")))
            })
            .collect::<Result<Vec<_>>>()?;
        self.quoted_curve = QuotedCurve::resolve(&quotes, selector.reference_date(), level, self)?;
        if self.quoted_curve.is_some() {
            self.calibration_instruments = Some(instruments);
            return Ok(());
        }

        for quote in quotes {
            let id = quote.details().identifier();

            let quote_value = quote.levels().value(level).map_err(|error| {
                error.context(format!(
                    "reading {level:?} quote '{id}' for curve {}",
                    self.market_index
                ))
            })?;
            let built = quote
                .build_instrument(selector.reference_date(), level, fx_spot)
                .map_err(|error| {
                    error.context(format!(
                        "building calibration instrument '{id}' for curve {}",
                        self.market_index
                    ))
                })?;
            let pillar_date = quote.calibration_pillar_date(&built).map_err(|error| {
                error.context(format!(
                    "resolving pillar date for quote '{id}' on curve {}",
                    self.market_index
                ))
            })?;

            instruments.push(CalibrationInstrument::new(
                quote,
                level,
                built,
                quote_value,
                pillar_date,
            ));
        }

        instruments.sort_by_key(CalibrationInstrument::pillar_date);
        self.calibration_instruments = Some(instruments);
        Ok(())
    }

    /// Returns the resolved direct-quote curve definition, if the configuration contains one.
    #[must_use]
    pub const fn quoted_curve(&self) -> Option<&QuotedCurve> {
        self.quoted_curve.as_ref()
    }

    /// Returns the calibration instruments in pillar order.
    ///
    /// # Errors
    /// Returns an error if the configuration has not been resolved yet.
    pub fn instruments(&self) -> Result<&[CalibrationInstrument]> {
        self.calibration_instruments.as_deref().ok_or_else(|| {
            QSError::ValueNotSetErr(format!(
                "Calibration instruments of curve {} not constructed.",
                self.market_index
            ))
        })
    }

    /// Returns the valuation date captured during resolution.
    ///
    /// # Errors
    /// Returns an error if the configuration has not been resolved yet.
    pub fn reference_date(&self) -> Result<Date> {
        self.reference_date.ok_or_else(|| {
            QSError::ValueNotSetErr(format!(
                "Curve {} configuration not resolved",
                self.market_index
            ))
        })
    }

    #[must_use]
    /// Returns the day-count convention used for this curve.
    pub const fn day_counter(&self) -> DayCounter {
        self.day_counter
    }

    #[must_use]
    /// Returns the interpolation rule used between pillar dates.
    pub const fn interpolator(&self) -> Interpolator {
        self.interpolator
    }

    #[must_use]
    /// Returns whether extrapolation is enabled beyond the last pillar.
    pub const fn enable_extrapolation(&self) -> bool {
        self.enable_extrapolation
    }

    #[must_use]
    /// Returns the resolved pillar dates in calibration order.
    pub fn pillar_dates(&self) -> Vec<Date> {
        self.calibration_instruments
            .as_ref()
            .map_or_else(Vec::new, |instruments| {
                instruments
                    .iter()
                    .map(CalibrationInstrument::pillar_date)
                    .collect()
            })
    }

    #[must_use]
    /// Returns the resolved pillar labels in calibration order.
    pub fn pillar_labels(&self) -> Vec<String> {
        self.calibration_instruments
            .as_ref()
            .map_or_else(Vec::new, |instruments| {
                instruments
                    .iter()
                    .map(CalibrationInstrument::pillar_label)
                    .collect()
            })
    }

    #[must_use]
    /// Returns the resolved market quote values in calibration order.
    pub fn quote_values(&self) -> Vec<f64> {
        self.calibration_instruments
            .as_ref()
            .map_or_else(Vec::new, |instruments| {
                instruments
                    .iter()
                    .map(CalibrationInstrument::quote_value)
                    .collect()
            })
    }

    /// Returns the full set of curve dependencies, including those implied
    /// by the discount policy (e.g. CSA and collateral curves).
    ///
    /// # Errors
    /// Returns an error if any instrument dependencies cannot be resolved via the policy or
    /// the curve has no constructed instruments.
    pub fn dependencies(&self, policy: &BootstrapDiscountPolicy) -> Result<HashSet<MarketIndex>> {
        let mut set = HashSet::new();
        set.insert(self.market_index.clone());
        if self.quoted_curve.is_some() {
            return Ok(set);
        }
        if let Some((base_index, spread_index)) = self.composite_components() {
            set.insert(base_index.clone());
            set.insert(spread_index.clone());
            return Ok(set);
        }
        let instruments = self.instruments()?;
        if instruments.is_empty() {
            return Err(QSError::NotFoundErr(format!(
                "Curve for index {} has no calibration instruments.",
                self.market_index
            )));
        }
        for instrument in instruments {
            match instrument.built() {
                CalibrationInstrumentType::FixedRateDeposit(deposit) => {
                    if let Some(discount_index) = deposit.discount_index() {
                        set.insert(discount_index);
                    }
                }
                CalibrationInstrumentType::FixedRateBond(bond, _) => {
                    if let Some(discount_index) = bond.discount_index() {
                        set.insert(discount_index);
                    }
                }
                CalibrationInstrumentType::OIS(ois) => {
                    if let Ok(idx) = policy.discount_index(ois.fixed_leg()) {
                        set.insert(idx);
                    }
                    set.insert(ois.forward_index());
                }
                CalibrationInstrumentType::Swap(swap) => {
                    if let Ok(idx) = policy.discount_index(swap.fixed_leg()) {
                        set.insert(idx);
                    }
                    set.insert(swap.forward_index());
                }
                CalibrationInstrumentType::BasisSwap(basis) => {
                    if let Ok(idx) = policy.discount_index(basis.pay_leg()) {
                        set.insert(idx);
                    }
                    set.insert(basis.pay_forward_index());
                    set.insert(basis.receive_forward_index());
                }
                CalibrationInstrumentType::FixFloatCrossCurrencySwap(xccy) => {
                    if let Ok(idx) = policy.discount_index(xccy.domestic_leg()) {
                        set.insert(idx);
                    }
                    if let Ok(idx) = policy.discount_index(xccy.foreign_leg()) {
                        set.insert(idx);
                    }
                    set.insert(xccy.forward_index());
                }
                CalibrationInstrumentType::FloatFloatCrossCurrencySwap(xccy) => {
                    if let Ok(idx) = policy.discount_index(xccy.domestic_leg()) {
                        set.insert(idx);
                    }
                    if let Ok(idx) = policy.discount_index(xccy.foreign_leg()) {
                        set.insert(idx);
                    }
                    set.insert(xccy.domestic_forward_index());
                    set.insert(xccy.foreign_forward_index());
                }
                CalibrationInstrumentType::FxForward(fwd, _) => {
                    if let Ok(idx) = policy.discount_index_for_currency(fwd.base_currency()) {
                        set.insert(idx);
                    }
                    if let Ok(idx) = policy.discount_index_for_currency(fwd.quote_currency()) {
                        set.insert(idx);
                    }
                }
                CalibrationInstrumentType::RateFutures(rf) => {
                    set.insert(rf.market_index());
                }
                _ => {}
            }
        }
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use crate::{
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        math::interpolation::interpolator::Interpolator,
        quotes::{
            quote::{Level, Quote, QuoteDetails, QuoteLevels},
            quoteselector::QuoteSelector,
        },
        rates::bootstrapping::bootstrapdiscountpolicy::BootstrapDiscountPolicy,
        time::{date::Date, daycounter::DayCounter},
        utils::errors::{QSError, Result},
    };

    use super::CurveConfiguration;

    struct MapSelector {
        reference_date: Date,
        quotes: HashMap<String, f64>,
    }

    impl MapSelector {
        fn new(reference_date: Date) -> Self {
            Self {
                reference_date,
                quotes: HashMap::new(),
            }
        }
        fn add(&mut self, id: &str, rate: f64) {
            self.quotes.insert(id.to_string(), rate);
        }
    }

    impl QuoteSelector for MapSelector {
        fn select(&self, identifier: &str) -> Option<Quote> {
            let rate = self.quotes.get(identifier)?;
            let details: QuoteDetails = identifier.parse().ok()?;
            let quote = Quote::new(details, QuoteLevels::with_mid(*rate));
            if quote
                .build_instrument(self.reference_date, Level::Mid, None)
                .is_ok()
            {
                Some(quote)
            } else {
                None
            }
        }
        fn reference_date(&self) -> Date {
            self.reference_date
        }
    }

    fn make_selector(quotes: &[(&str, f64)]) -> MapSelector {
        let mut selector = MapSelector::new(Date::new(2024, 1, 2));
        for (id, rate) in quotes {
            selector.add(id, *rate);
        }
        selector
    }

    fn resolve_config(
        index: MarketIndex,
        quote_ids: Vec<String>,
        selector: &MapSelector,
    ) -> Result<CurveConfiguration> {
        let mut cfg = CurveConfiguration::new(
            index,
            DayCounter::Actual360,
            Interpolator::Linear,
            true,
            quote_ids,
        );
        cfg.resolve(selector, Level::Mid, None)?;
        Ok(cfg)
    }

    #[test]
    fn dependencies_unresolved_errors() -> crate::TestResult {
        let cfg = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::Linear,
            true,
            vec!["OIS_USD_SOFR_1Y".into()],
        );
        let policy = BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        assert!(cfg.dependencies(&policy).is_err());
        assert!(matches!(
            cfg.instruments(),
            Err(crate::utils::errors::QSError::ValueNotSetErr(_))
        ));
        assert!(matches!(
            cfg.reference_date().err().ok_or("expected an error")?,
            crate::utils::errors::QSError::ValueNotSetErr(_)
        ));
        Ok(())
    }

    #[test]
    fn ois_conventions_calendar_roundtrip_and_pillar_choices() -> crate::TestResult {
        let reference = Date::new(2026, 1, 2);
        for (pillar, expected) in [
            ("MaturityDate", Date::new(2027, 1, 4)),
            ("LastRelevantDate", Date::new(2027, 1, 6)),
            ("CustomDate(2027-01-05)", Date::new(2027, 1, 5)),
        ] {
            let mut suffix = [""; 23];
            suffix[..4].copy_from_slice(&["Annual", "Annual", "0", "2"]);
            suffix[8] = "UnitedStates(Sofr)";
            suffix[22] = pillar;
            let identifier = format!("OIS_USD_SOFR_1Y_{}", suffix.join("_"));
            let config: CurveConfiguration = serde_json::from_value(serde_json::json!({
                "market_index": "SOFR", "quotes": [identifier]
            }))?;
            let mut roundtrip: CurveConfiguration =
                serde_json::from_str(&serde_json::to_string(&config)?)?;
            let mut selector = MapSelector::new(reference);
            selector.add(&identifier, 0.04);
            roundtrip.resolve(&selector, Level::Mid, None)?;
            assert_eq!(roundtrip.pillar_dates(), vec![expected]);
        }
        let mut suffix = [""; 23];
        suffix[2] = "0";
        suffix[22] = "CustomDate(2026-01-01)";
        let identifier = format!("OIS_USD_SOFR_1Y_{}", suffix.join("_"));
        let mut selector = MapSelector::new(reference);
        selector.add(&identifier, 0.04);
        let mut config = CurveConfiguration::new(
            MarketIndex::SOFR,
            DayCounter::Actual360,
            Interpolator::Linear,
            true,
            vec![identifier],
        );
        assert!(config.resolve(&selector, Level::Mid, None).is_err());
        assert!(
            serde_json::from_value::<CurveConfiguration>(serde_json::json!({
                "market_index": "SOFR", "quotes": ["OIS_USD_SOFR_1Y"],
                "ois_conventions": {"payment_lag": 0}
            }))
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn calibration_needs_at_least_one_instrument() -> Result<()> {
        let config = resolve_config(MarketIndex::SOFR, vec![], &make_selector(&[]))?;
        let policy = BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        assert!(
            matches!(config.dependencies(&policy), Err(QSError::NotFoundErr(message))
            if message.contains("SOFR") && message.contains("no calibration instruments"))
        );
        Ok(())
    }

    #[test]
    fn domestic_deposits_swaps_and_futures_depend_only_on_sofr() -> Result<()> {
        let policy = BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        for (identifier, quote) in [
            ("FixedRateDeposit_USD_SOFR_6M", 0.05),
            ("OIS_USD_SOFR_1Y", 0.05),
            ("Future_USD_SOFR_H5", 95.0),
        ] {
            let selector = make_selector(&[(identifier, quote)]);
            let config = resolve_config(MarketIndex::SOFR, vec![identifier.into()], &selector)?;
            assert_eq!(
                config.dependencies(&policy)?,
                HashSet::from([MarketIndex::SOFR]),
                "{identifier}"
            );
        }
        Ok(())
    }

    #[test]
    fn cross_currency_and_basis_quotes_require_both_curves() -> Result<()> {
        let policy = BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        let euro_under_dollar_collateral = MarketIndex::Collateral(Currency::EUR, Currency::USD);
        for (identifier, quote, curve, other_curve) in [
            (
                "OIS_EUR_ESTR_1Y",
                0.03,
                MarketIndex::ESTR,
                euro_under_dollar_collateral.clone(),
            ),
            (
                "BasisSwap_USD_SOFR_TermSOFR3m_1Y",
                0.001,
                MarketIndex::TermSOFR3m,
                MarketIndex::SOFR,
            ),
            (
                "FxForward_EURUSD_1M_AnchorForwardPoints",
                0.001,
                euro_under_dollar_collateral,
                MarketIndex::SOFR,
            ),
        ] {
            let selector = make_selector(&[(identifier, quote)]);
            let config = resolve_config(curve.clone(), vec![identifier.into()], &selector)?;
            assert_eq!(
                config.dependencies(&policy)?,
                HashSet::from([curve, other_curve]),
                "{identifier}"
            );
        }
        Ok(())
    }

    #[test]
    fn several_quotes_on_one_curve_produce_one_dependency() -> Result<()> {
        let quotes = [
            ("FixedRateDeposit_USD_SOFR_3M", 0.04),
            ("OIS_USD_SOFR_1Y", 0.05),
            ("OIS_USD_SOFR_2Y", 0.05),
        ];
        let identifiers = quotes.iter().map(|(name, _)| (*name).to_owned()).collect();
        let config = resolve_config(MarketIndex::SOFR, identifiers, &make_selector(&quotes))?;
        let policy = BootstrapDiscountPolicy::new(MarketIndex::SOFR, Currency::USD);
        assert_eq!(
            config.dependencies(&policy)?,
            HashSet::from([MarketIndex::SOFR])
        );
        Ok(())
    }
}
