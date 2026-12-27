//! Market observations and simulation inputs for potential future exposure in USD.

use std::{collections::HashMap, fs::File, io::BufReader, path::Path};

use quantsupport::prelude::*;

/// Reads one market or simulation input from a JSON file.
///
/// # Errors
/// Reports the file path when opening the file or decoding its contents fails.
pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path)
        .map_err(|error| QSError::NotFoundErr(format!("{}: {error}", path.display())))?;
    serde_json::from_reader(BufReader::new(file))
        .map_err(|error| QSError::InvalidValueErr(format!("{}: {error}", path.display())))
}

#[derive(serde::Deserialize)]
struct JSONCurveSpecs {
    curve_specs: Vec<CurveConfiguration>,
}

#[derive(serde::Deserialize)]
struct VolSpecs {
    volatility_surfaces: Vec<VolatilitySurfaceConfiguration>,
}

/// Builds the overnight discount curves and volatility surfaces at mid quotes.
///
/// # Errors
/// Propagates missing quotes, invalid market inputs and calibration failures.
pub fn market(data_dir: &Path) -> Result<(QuoteStore, ConstructedElementStore)> {
    let quotes = QuoteStore::try_from(read_json::<QuoteStoreRecords>(
        &data_dir.join("quotes.json"),
    )?)?;
    let curves: JSONCurveSpecs = read_json(&data_dir.join("curve_specs.json"))?;
    let volatilities: VolSpecs = read_json(&data_dir.join("vol_specs.json"))?;
    let mut store = ConstructedElementStore::default();

    // Each overnight curve discounts its own calibration instruments.
    for specification in curves.curve_specs {
        let index = specification.market_index().clone();
        let currency = index.rate_index_details()?.currency();
        let policy = BootstrapDiscountPolicy::new(index, currency);
        let bootstrapper = MultiCurveBootstrapper::new(vec![specification], policy);
        store
            .discount_curves_mut()
            .extend(bootstrapper.bootstrap(&quotes, Level::Mid)?);
    }
    let surfaces = VolatilitySurfaceBuilder::new(volatilities.volatility_surfaces)
        .build(&quotes, Level::Mid)?;
    store.volatility_surfaces_mut().extend(surfaces);
    Ok((quotes, store))
}

#[derive(serde::Deserialize)]
struct FixingRecord {
    date: Date,
    rate: f64,
}

/// Loads the historical benchmark rates for coupons fixed before valuation.
///
/// # Errors
/// Returns an error if the fixing history cannot be read or decoded.
pub fn load_fixings(path: &Path) -> Result<FixingStore> {
    let history: HashMap<MarketIndex, Vec<FixingRecord>> = read_json(path)?;
    let mut store = FixingStore::default();
    for (index, fixings) in history {
        for fixing in fixings {
            store.add_fixing(&index, fixing.date, fixing.rate);
        }
    }
    Ok(store)
}

/// Interest rate dynamics assigned to one discount curve.
#[derive(serde::Deserialize)]
struct RateModelSpec {
    market_index: MarketIndex,
    model: ModelConfiguration,
}

/// Lognormal FX dynamics and spot in USD per unit of foreign currency.
#[derive(serde::Deserialize)]
struct FXModelSpec {
    currency: Currency,
    parameter_source: LognormalParameterSource,
    spot: f64,
    rho: f64,
}

/// Linear Gaussian Markov (LGM) rate models and FX dynamics used for the exposure paths.
/// The path count and random seed apply to all currencies in the portfolio.
#[derive(serde::Deserialize)]
pub struct LGMMarketConfig {
    n_paths: usize,
    seed: u64,
    rate_models: Vec<RateModelSpec>,
    fx_models: Vec<FXModelSpec>,
}

impl LGMMarketConfig {
    /// Number of market paths used to estimate potential future exposure.
    #[must_use]
    pub const fn n_paths(&self) -> usize {
        self.n_paths
    }

    /// Random seed shared by the simulated interest rates and exchange rates.
    #[must_use]
    pub const fn seed(&self) -> u64 {
        self.seed
    }

    /// Returns the rate dynamics for a discount curve.
    ///
    /// # Errors
    /// Returns an error when the requested index has no model in the configuration.
    pub fn rate_model(
        &self,
        index: &MarketIndex,
    ) -> std::result::Result<&ModelConfiguration, Box<dyn std::error::Error>> {
        let spec = self
            .rate_models
            .iter()
            .find(|spec| spec.market_index == *index)
            .ok_or_else(|| format!("No rate model configured for {index}"))?;
        Ok(&spec.model)
    }

    /// Returns annual lognormal volatility, USD per unit of foreign currency
    /// and the model correlation parameter for the requested exchange rate.
    ///
    /// # Errors
    /// Rejects missing FX models and missing or invalid fixed volatility inputs.
    pub fn fx_params(
        &self,
        currency: Currency,
    ) -> std::result::Result<(f64, f64, f64), Box<dyn std::error::Error>> {
        let spec = self
            .fx_models
            .iter()
            .find(|spec| spec.currency == currency)
            .ok_or_else(|| format!("No FX model configured for {currency}"))?;
        let ParameterSource::Fixed(parameters) = &spec.parameter_source else {
            return Err("The PFE FX model requires fixed lognormal parameters".into());
        };
        parameters.validate()?;
        Ok((parameters.volatility(), spec.spot, spec.rho))
    }
}
