use quantsupport::prelude::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path)
        .map_err(|error| QSError::NotFoundErr(format!("{}: {error}", path.display())))?;
    serde_json::from_reader(BufReader::new(file))
        .map_err(|error| QSError::InvalidValueErr(format!("{}: {error}", path.display())))
}

#[derive(serde::Deserialize)]
struct JsonCurveSpecs {
    curve_specs: Vec<CurveConfiguration>,
}

#[derive(serde::Deserialize)]
struct VolSpecs {
    volatility_surfaces: Vec<VolatilitySurfaceConfiguration>,
}

pub fn market(data_dir: &Path) -> Result<(QuoteStore, ConstructedElementStore)> {
    let quotes = QuoteStore::try_from(read_json::<QuoteStoreRecords>(
        &data_dir.join("quotes.json"),
    )?)?;
    let curves: JsonCurveSpecs = read_json(&data_dir.join("curve_specs.json"))?;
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

/// A rate model entry in `models.json`.
#[derive(serde::Deserialize)]
struct RateModelSpec {
    pub market_index: MarketIndex,
    pub model: ModelConfiguration,
}

/// An FX model entry in `models.json`.
#[derive(serde::Deserialize)]
struct FxModelSpec {
    pub currency: Currency,
    pub parameter_source: LognormalParameterSource,
    pub spot: f64,
    pub rho: f64,
}

/// LGM market-model configuration loaded from `models.json`.
#[derive(serde::Deserialize)]
pub struct LgmMarketConfig {
    pub n_paths: usize,
    pub seed: u64,
    rate_models: Vec<RateModelSpec>,
    fx_models: Vec<FxModelSpec>,
}

impl LgmMarketConfig {
    /// Returns the model configuration registered under `index`.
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

    /// Returns (fx_vol, spot, rho) for the FX model of `currency`.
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
        Ok((parameters.volatility, spec.spot, spec.rho))
    }
}
