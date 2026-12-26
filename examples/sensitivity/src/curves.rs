use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use quantsupport::prelude::*;
use serde::Deserialize;

pub const CLP_PER_USD: f64 = 935.0;

#[derive(Deserialize)]
struct JsonCurveSpecs {
    curve_specs: Vec<CurveConfiguration>,
}

/// Bootstrap discount and projection curves under USD collateral at the quote date.
pub fn load_market(
    data_dir: &Path,
) -> std::result::Result<PricingContext, Box<dyn std::error::Error>> {
    let quotes: QuoteStoreRecords =
        serde_json::from_reader(BufReader::new(File::open(data_dir.join("quotes.json"))?))?;
    let specs: JsonCurveSpecs = serde_json::from_reader(BufReader::new(File::open(
        data_dir.join("curve_specs.json"),
    )?))?;

    let mut fx_store = FxStore::new();
    fx_store.add_fx_rate(Currency::USD, Currency::CLP, Recorded::new(CLP_PER_USD));
    let mut context = PricingContext::new()
        .with_quote_store(quotes.try_into()?)
        .with_curve_configurations(specs.curve_specs)
        .with_base_currency(Currency::USD)
        .with_base_index(MarketIndex::SOFR)
        .with_fx_store(fx_store);
    context.initialize()?;
    Ok(context)
}
