use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use quantsupport::prelude::*;

/// Load the dated caplet volatility quotes, preserving bid and ask levels if supplied.
pub fn load_quotes(path: &Path) -> std::result::Result<QuoteStore, Box<dyn std::error::Error>> {
    let records: QuoteStoreRecords = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    Ok(records.try_into()?)
}
