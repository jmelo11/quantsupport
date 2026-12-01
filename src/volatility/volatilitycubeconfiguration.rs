use serde::{Deserialize, Serialize};

use crate::{
    indices::marketindex::MarketIndex,
    math::interpolation::extrapolation::ExtrapolationPolicy,
    volatility::{
        smilemodel::SmileModel,
        volatilityindexing::{SmileType, VolatilityType},
    },
};

/// JSON-serializable specification for building a volatility cube
/// (expiry x tenor x strike) from market quotes.  Cubes are typically
/// used for swaption volatilities.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolatilityCubeConfiguration {
    market_index: MarketIndex,
    #[serde(default = "default_volatility_type")]
    volatility_type: VolatilityType,
    #[serde(default = "default_smile_type")]
    smile_type: SmileType,
    quotes: Vec<String>,
    #[serde(default)]
    extrapolation_policy: ExtrapolationPolicy,
    #[serde(default)]
    smile_model: SmileModel,
}

/// Uses Black volatility when configuration omits its volatility convention.
const fn default_volatility_type() -> VolatilityType {
    VolatilityType::Black
}
/// Uses strike coordinates when configuration omits its smile convention.
const fn default_smile_type() -> SmileType {
    SmileType::Strike
}

impl VolatilityCubeConfiguration {
    /// Replaces the quote identifiers while retaining construction conventions.
    #[must_use]
    pub fn with_quotes(mut self, quotes: Vec<String>) -> Self {
        self.quotes = quotes;
        self
    }

    /// Creates a new cube configuration.
    #[must_use]
    pub const fn new(
        market_index: MarketIndex,
        volatility_type: VolatilityType,
        smile_type: SmileType,
        quotes: Vec<String>,
    ) -> Self {
        Self {
            market_index,
            volatility_type,
            smile_type,
            quotes,
            extrapolation_policy: ExtrapolationPolicy::Reject,
            smile_model: SmileModel::Interpolated,
        }
    }

    /// Sets how queries outside the configured grid are handled.
    #[must_use]
    pub const fn with_extrapolation_policy(mut self, policy: ExtrapolationPolicy) -> Self {
        self.extrapolation_policy = policy;
        self
    }

    /// Selects how the cube turns its quotes into a smile.
    ///
    /// With [`SmileModel::Sabr`], the quotes are an ATM volatility plus
    /// `SabrRho`/`SabrNu` parameter quotes at each node, and the extrapolation
    /// policy applies to the parameter interpolation across nodes.
    #[must_use]
    pub const fn with_smile_model(mut self, smile_model: SmileModel) -> Self {
        self.smile_model = smile_model;
        self
    }

    /// Returns the smile model; defaults to [`SmileModel::Interpolated`].
    #[must_use]
    pub const fn smile_model(&self) -> &SmileModel {
        &self.smile_model
    }

    /// Returns the extrapolation policy; defaults to `Reject`.
    #[must_use]
    pub const fn extrapolation_policy(&self) -> ExtrapolationPolicy {
        self.extrapolation_policy
    }

    /// Returns the market index this cube is associated with.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Returns the volatility type (Black or Normal).
    #[must_use]
    pub const fn volatility_type(&self) -> &VolatilityType {
        &self.volatility_type
    }

    /// Returns the smile axis convention.
    #[must_use]
    pub const fn smile_type(&self) -> SmileType {
        self.smile_type
    }

    /// Returns the list of quote identifiers that populate this cube.
    #[must_use]
    pub fn quotes(&self) -> &[String] {
        &self.quotes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volatility::smilemodel::SabrSmileConfiguration;

    #[test]
    fn configuration_json_defaults_to_reject_and_round_trips_flat() {
        let input = serde_json::json!({"market_index": "SOFR", "quotes": []});
        let configuration: VolatilityCubeConfiguration =
            serde_json::from_value(input).expect("legacy configuration");
        assert_eq!(
            configuration.extrapolation_policy(),
            ExtrapolationPolicy::Reject
        );
        let input = serde_json::json!({"market_index": "SOFR", "quotes": [], "extrapolation_policy": "Flat"});
        let configuration: VolatilityCubeConfiguration =
            serde_json::from_value(input).expect("flat configuration");
        assert_eq!(
            configuration.extrapolation_policy(),
            ExtrapolationPolicy::Flat
        );
        assert_eq!(
            serde_json::to_value(configuration).expect("configuration serialization")
                ["extrapolation_policy"],
            "Flat"
        );
    }

    #[test]
    fn sabr_smile_model_parses_from_json() -> Result<(), serde_json::Error> {
        let configuration: VolatilityCubeConfiguration =
            serde_json::from_value(serde_json::json!({
                "market_index": "SOFR",
                "volatility_type": "Normal",
                "smile_model": {"Sabr": {"beta": 0.0, "shift": 0.0}},
                "quotes": ["Swaption_USD_SOFR_1Y_5Y_ATM_Normal"],
            }))?;
        assert_eq!(
            configuration.smile_model(),
            &SmileModel::Sabr(SabrSmileConfiguration::new(0.0).map_err(serde::de::Error::custom)?)
        );
        let legacy: VolatilityCubeConfiguration =
            serde_json::from_value(serde_json::json!({"market_index": "SOFR", "quotes": []}))?;
        assert_eq!(legacy.smile_model(), &SmileModel::Interpolated);
        Ok(())
    }
}
