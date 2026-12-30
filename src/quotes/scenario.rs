//! Revaluing a portfolio after one or more market quotes change.
//!
//! An [exact shock](crate::quotes::scenario::Shock::exact) matches one complete
//! identifier. A [family shock](crate::quotes::scenario::Shock::new) matches
//! every identifier containing all the requested underscore-separated terms.
//! Both ignore ASCII case. Family matching ignores order and repetition.
//! For example, a `3M_3M` selector also matches a caplet with a three-month
//! index tenor and a six-month option expiry.
//! For example, `EURIBOR12m` selects its deposit and swap quotes, while
//! `OTHER:FUNDINGSPREAD` selects all quotes on that spread curve.
//!
//! An absolute shock uses the quote's units. For a decimal rate, `0.01`
//! adds 100 basis points. For a futures price it adds 0.01 points. A relative
//! shock of `0.01` multiplies the current quote by `1.01`. If several shocks
//! match a quote, the scenario applies all of them in the specified order.
//!
//! ```
//! use quantsupport::quotes::scenario::{ScenarioType, Shock};
//!
//! let one_year = "OIS_USD_SOFR_1Y";
//! let add_ten_bp = Shock::exact(one_year, 0.001, ScenarioType::Absolute);
//! let raise_ten_percent = Shock::new("SOFR", 0.10, ScenarioType::Relative);
//! assert!(!add_ten_bp.matches("OIS_USD_SOFR_2Y"));
//! assert!(raise_ten_percent.matches("OIS_USD_SOFR_2Y"));
//! let rate = add_ten_bp.shocked_value(0.04);
//! assert!((rate - 0.041).abs() < 1e-12);
//! assert!((raise_ten_percent.shocked_value(rate) - 0.0451).abs() < 1e-12);
//! ```

use serde::{Deserialize, Serialize};
use std::str::FromStr;

use crate::{
    core::{marketdatahandling::marketview::MarketView, pricingcontext::PricingContext},
    quotes::quote::{Quote, QuoteLevels},
    utils::errors::{QSError, Result},
};

/// How a market shock is applied to a quote value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScenarioType {
    /// The shock is added to the quote value: `v + shock`.
    Absolute,
    /// The shock scales the quote value: `v * (1 + shock)`.
    Relative,
}

impl FromStr for ScenarioType {
    type Err = QSError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("absolute") {
            Ok(Self::Absolute)
        } else if s.eq_ignore_ascii_case("relative") {
            Ok(Self::Relative)
        } else {
            Err(QSError::InvalidValueErr(format!(
                "Unknown scenario type: {s} (expected 'Absolute' or 'Relative')"
            )))
        }
    }
}

/// A shock targeting market quote inputs.
///
/// `Shock::new` and existing serialized shocks use family matching.
/// `Shock::exact` or `"exact": true` restricts the target to one identifier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shock {
    /// Quote identifier or underscore-token selector.
    target: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    exact: bool,
    /// Shock size: native input units for absolute, fraction for relative.
    value: f64,
    /// How the shock is applied.
    #[serde(rename = "type")]
    kind: ScenarioType,
}

impl Shock {
    /// Creates a family shock using unordered underscore tokens.
    #[must_use]
    pub fn new(target: impl Into<String>, value: f64, shock_type: ScenarioType) -> Self {
        Self {
            target: target.into(),
            exact: false,
            value,
            kind: shock_type,
        }
    }

    /// Targets only the supplied quote identifier, ignoring ASCII case.
    #[must_use]
    pub fn exact(identifier: impl Into<String>, value: f64, shock_type: ScenarioType) -> Self {
        Self {
            exact: true,
            ..Self::new(identifier, value, shock_type)
        }
    }

    /// Check the selector and shock size independently of any market snapshot.
    ///
    /// An absolute move adds the value in quote units. A relative move scales
    /// the quote by one plus the value. A negative move is valid in either case.
    /// The scenario checks whether the selector finds a quote in its market.
    ///
    /// # Errors
    /// Rejects an empty target or a nonfinite shock size.
    pub fn validate_parameters(&self) -> Result<()> {
        if self.target.is_empty() || !self.value.is_finite() {
            return Err(QSError::InvalidValueErr(
                "Scenario shocks require a nonempty target and a finite value".into(),
            ));
        }
        Ok(())
    }

    /// Whether matching requires a full quote identifier.
    #[must_use]
    pub const fn is_exact(&self) -> bool {
        self.exact
    }

    /// Returns the quote identifier or family selector.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Returns the shock size.
    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    /// Returns the shock application type.
    #[must_use]
    pub const fn shock_type(&self) -> ScenarioType {
        self.kind
    }

    /// Returns `true` if the scenario targets the given quote identifier.
    ///
    /// Exact mode compares the complete identifier ignoring ASCII case. Family
    /// mode also matches when every underscore-separated target token occurs
    /// in the identifier, case-insensitively. Order and
    /// repeated-token counts are ignored, so a full identifier can match other
    /// identifiers too. Overlapping shocks are applied separately, not deduplicated.
    ///
    /// ```
    /// use quantsupport::quotes::{
    ///     quote::{Quote, QuoteDetails, QuoteLevels},
    ///     scenario::{Scenario, ScenarioType, Shock},
    /// };
    ///
    /// let short = "CapletFloorlet_USD_TermSOFR3m_3M_3M_Absolute_0.010_Straddle_Black";
    /// let longer = "CapletFloorlet_USD_TermSOFR3m_3M_6M_Absolute_0.010_Straddle_Black";
    /// let exact = Shock::exact(short, 0.01, ScenarioType::Absolute);
    /// assert!(exact.matches(short));
    /// assert!(!exact.matches(longer));
    /// let short_shock = Shock::new(short, 0.01, ScenarioType::Absolute);
    /// assert!(short_shock.matches(short));
    /// assert!(short_shock.matches(longer)); // One `3M` satisfies both target tokens.
    /// let quote = Quote::new(longer.parse::<QuoteDetails>()?, QuoteLevels::with_mid(0.20));
    /// let scenario = Scenario::new(vec![
    ///     short_shock,
    ///     Shock::new(longer, 0.01, ScenarioType::Absolute),
    /// ]);
    /// let shocked = scenario.shock_quote(&quote);
    /// assert!((shocked.levels().mid().unwrap() - 0.22).abs() < 1e-12);
    /// # Ok::<(), quantsupport::utils::errors::QSError>(())
    /// ```
    #[must_use]
    pub fn matches(&self, identifier: &str) -> bool {
        if self.target.eq_ignore_ascii_case(identifier) {
            return true;
        }
        if self.exact {
            return false;
        }
        let segments: Vec<&str> = identifier.split('_').collect();
        self.target.split('_').all(|part| {
            segments
                .iter()
                .any(|segment| segment.eq_ignore_ascii_case(part))
        })
    }

    /// Applies the shock to a single value.
    #[must_use]
    pub fn shocked_value(&self, value: f64) -> f64 {
        match self.kind {
            ScenarioType::Absolute => value + self.value,
            ScenarioType::Relative => value * (1.0 + self.value),
        }
    }
}

/// A combination of ordered market shocks forming one scenario.
///
/// Applying a scenario borrows the base inputs and creates an independent cache.
/// Curves, volatility markets and simulations are resolved only when requested.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    shocks: Vec<Shock>,
}

impl Scenario {
    /// Creates a scenario from ordered shocks. Overlapping shocks compose in order.
    #[must_use]
    pub const fn new(shocks: Vec<Shock>) -> Self {
        Self { shocks }
    }

    /// Returns the shocks defining this scenario.
    #[must_use]
    pub fn shocks(&self) -> &[Shock] {
        &self.shocks
    }

    /// Borrows a base context without changing its inputs or constructed market.
    ///
    /// # Errors
    /// Returns an error for nonfinite values, empty targets or unmatched selectors.
    pub fn apply<'a>(&self, context: &'a PricingContext) -> Result<MarketView<'a>> {
        self.validate(context)?;
        Ok(MarketView::new(context, self.clone()))
    }

    /// Checks selectors against the market quote identifiers.
    ///
    /// # Errors
    /// Returns an error for an invalid shock or a selector matching no market inputs.
    pub fn validate(&self, context: &PricingContext) -> Result<()> {
        for shock in &self.shocks {
            shock.validate_parameters()?;
            let quoted = context
                .quote_store()
                .quotes()
                .keys()
                .any(|id| shock.matches(id));
            if !quoted {
                return Err(QSError::NotFoundErr(format!(
                    "Scenario target '{}' matched no quotes",
                    shock.target()
                )));
            }
        }
        Ok(())
    }

    /// Applies matching shocks to one quote without copying the market store.
    #[must_use]
    pub fn shock_quote(&self, quote: &Quote) -> Quote {
        let identifier = quote.details().identifier();
        let mut levels = *quote.levels();
        for shock in &self.shocks {
            if shock.matches(&identifier) {
                levels = QuoteLevels::new(
                    levels.mid().map(|v| shock.shocked_value(v)),
                    levels.bid().map(|v| shock.shocked_value(v)),
                    levels.ask().map(|v| shock.shocked_value(v)),
                );
            }
        }
        Quote::new(quote.details().clone(), levels)
    }

    /// Returns whether a nonzero shock targets the given identifier.
    #[must_use]
    pub fn matches(&self, identifier: &str) -> bool {
        self.shocks
            .iter()
            .any(|shock| shock.value() != 0.0 && shock.matches(identifier))
    }
}

#[cfg(test)]
mod tests {
    use super::{Scenario, ScenarioType, Shock};
    use crate::{core::pricingcontext::PricingContext, quotes::quoteselector::QuoteSelector};
    use crate::{
        quotes::{
            quote::{Quote, QuoteDetails, QuoteLevels},
            quotestore::QuoteStore,
        },
        time::date::Date,
    };
    use std::str::FromStr;

    fn store_with(identifiers: &[(&str, f64)]) -> crate::utils::errors::Result<QuoteStore> {
        let mut store = QuoteStore::new(Date::new(2025, 11, 11));
        for (id, mid) in identifiers {
            let details = QuoteDetails::from_str(id)?;
            store.add_quote(Quote::new(details, QuoteLevels::with_mid(*mid)));
        }
        Ok(store)
    }

    #[test]
    fn shock_parameters_are_checked_independently_of_quote_matching() {
        for shock in [
            Shock::new("", 0.001, ScenarioType::Absolute),
            Shock::exact("OIS_USD_SOFR_1Y", f64::NAN, ScenarioType::Relative),
            Shock::new("SOFR", f64::INFINITY, ScenarioType::Absolute),
        ] {
            assert!(shock.validate_parameters().is_err());
        }
        assert!(Shock::new("SOFR", -0.001, ScenarioType::Absolute)
            .validate_parameters()
            .is_ok());
    }

    #[test]
    fn matches_exact_identifier() {
        let scenario = Shock::new("OIS_USD_SOFR_1Y", 0.01, ScenarioType::Absolute);
        assert!(scenario.matches("OIS_USD_SOFR_1Y"));
        assert!(scenario.matches("ois_usd_sofr_1y"));
        assert!(!scenario.matches("OIS_USD_SOFR_2Y"));
    }

    #[test]
    fn exact_shocks_distinguish_caplet_expiries_and_apply_in_order() -> crate::TestResult {
        let short = "CapletFloorlet_USD_TermSOFR3m_3M_3M_Absolute_0.010_Straddle_Black";
        let longer = "CapletFloorlet_USD_TermSOFR3m_3M_6M_Absolute_0.010_Straddle_Black";
        let short_shock = Shock::exact(short.to_ascii_lowercase(), 0.01, ScenarioType::Absolute);
        assert!(short_shock.is_exact());
        assert_eq!(
            [short, longer]
                .into_iter()
                .filter(|id| short_shock.matches(id))
                .collect::<Vec<_>>(),
            vec![short]
        );
        assert!(Shock::new(short, 0.01, ScenarioType::Absolute).matches(longer));

        let quotes = store_with(&[(short, 0.20), (longer, 0.20)])?;
        let scenario = Scenario::new(vec![
            short_shock,
            Shock::exact(longer, 0.01, ScenarioType::Absolute),
            Shock::exact(short, 0.10, ScenarioType::Relative),
        ]);
        for (identifier, expected) in [(short, 0.231), (longer, 0.21)] {
            let quote = quotes.quote(identifier).ok_or("stored caplet quote")?;
            let shocked = scenario.shock_quote(quote);
            assert!((shocked.levels().mid().ok_or("mid")? - expected).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn shock_serialization_preserves_family_default_and_exact_opt_in() -> crate::TestResult {
        let legacy = serde_json::json!({"target":"SOFR","type":"Absolute","value":0.01});
        let family: Shock = serde_json::from_value(legacy.clone())?;
        assert!(!family.is_exact());
        assert_eq!(serde_json::to_value(family)?, legacy);
        let exact = Shock::exact("OIS_USD_SOFR_1Y", 0.01, ScenarioType::Absolute);
        let serialized = serde_json::to_value(&exact)?;
        assert_eq!(serialized["exact"], true);
        assert_eq!(serde_json::from_value::<Shock>(serialized)?, exact);
        Ok(())
    }

    #[test]
    fn matches_segment_subset() {
        let scenario = Shock::new("SOFR", 0.01, ScenarioType::Absolute);
        assert!(scenario.matches("OIS_USD_SOFR_1Y"));
        assert!(scenario.matches("OIS_USD_SOFR_10Y"));
        // Distinct index segment must not match.
        assert!(!scenario.matches("BasisSwap_USD_TermSOFR3m_TermSOFR3m_1Y"));

        let partial = Shock::new("OIS_USD_SOFR", 0.01, ScenarioType::Absolute);
        assert!(partial.matches("OIS_USD_SOFR_2Y"));
        // Deposit has USD and SOFR segments but no OIS segment.
        assert!(!partial.matches("FixedRateDeposit_USD_SOFR_3M"));
    }

    #[test]
    fn applies_absolute_shock_without_changing_base_quotes() -> crate::TestResult {
        let store = store_with(&[("OIS_USD_SOFR_1Y", 0.04), ("OIS_USD_SOFR_2Y", 0.042)])?;
        let context = PricingContext::new().with_quote_store(store);
        let scenario = Scenario::new(vec![Shock::new("SOFR", 0.01, ScenarioType::Absolute)]);
        let market = scenario.apply(&context)?;
        for (identifier, expected) in [("OIS_USD_SOFR_1Y", 0.05), ("OIS_USD_SOFR_2Y", 0.052)] {
            let mid = market
                .select(identifier)
                .and_then(|quote| quote.levels().mid())
                .ok_or("mid exists")?;
            assert!((mid - expected).abs() < 1e-12);
        }
        assert_eq!(
            context
                .quote_store()
                .quote("OIS_USD_SOFR_1Y")
                .and_then(|quote| quote.levels().mid()),
            Some(0.04)
        );
        Ok(())
    }

    #[test]
    fn applies_relative_shock_to_available_quote_levels() -> crate::TestResult {
        let mut store = store_with(&[("OIS_USD_SOFR_1Y", 0.04)])?;
        store.add_quote(Quote::new(
            "OIS_USD_SOFR_1Y".parse()?,
            QuoteLevels::new(Some(0.04), Some(0.03), Some(0.05)),
        ));
        let context = PricingContext::new().with_quote_store(store);
        let scenario = Scenario::new(vec![Shock::new(
            "OIS_USD_SOFR_1Y",
            0.5,
            ScenarioType::Relative,
        )]);
        let market = scenario.apply(&context)?;
        let quote = market.select("OIS_USD_SOFR_1Y").ok_or("quote")?;
        assert!((quote.levels().mid().ok_or("mid")? - 0.06).abs() < 1e-12);
        assert!((quote.levels().bid().ok_or("bid")? - 0.045).abs() < 1e-12);
        assert!((quote.levels().ask().ok_or("ask")? - 0.075).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn errors_when_no_quote_matches() -> crate::TestResult {
        let context =
            PricingContext::new().with_quote_store(store_with(&[("OIS_USD_SOFR_1Y", 0.04)])?);
        let scenario = Scenario::new(vec![Shock::new("EURIBOR", 0.01, ScenarioType::Absolute)]);
        assert!(scenario.apply(&context).is_err());
        Ok(())
    }

    #[test]
    fn parses_scenario_type() -> crate::TestResult {
        assert_eq!("absolute".parse::<ScenarioType>()?, ScenarioType::Absolute);
        assert_eq!("Relative".parse::<ScenarioType>()?, ScenarioType::Relative);
        assert!("banana".parse::<ScenarioType>().is_err());
        Ok(())
    }
}
