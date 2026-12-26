use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use quantsupport::prelude::*;

/// Load the dated caplet volatility quotes, preserving bid and ask levels if supplied.
pub(super) fn load_quotes() -> super::ExampleResult<QuoteStore> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/quotes.json");
    let records: QuoteStoreRecords = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    Ok(records.try_into()?)
}
