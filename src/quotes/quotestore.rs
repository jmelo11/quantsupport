use std::collections::HashMap;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{
    quotes::{
        quote::{Quote, QuoteDetails, QuoteLevels},
        quoteselector::QuoteSelector,
    },
    time::date::Date,
    utils::errors::QSError,
};

/// Bid, mid and ask observations for a market instrument, for example `{"identifier": "OIS_USD_SOFR_1Y", "mid": 0.041}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuoteRecord {
    identifier: String,
    #[serde(default)]
    mid: Option<f64>,
    #[serde(default)]
    bid: Option<f64>,
    #[serde(default)]
    ask: Option<f64>,
}

impl QuoteRecord {
    /// Stores the available market levels for a single quote identifier.
    #[must_use]
    pub const fn new(
        identifier: String,
        mid: Option<f64>,
        bid: Option<f64>,
        ask: Option<f64>,
    ) -> Self {
        Self {
            identifier,
            mid,
            bid,
            ask,
        }
    }

    /// Quote identifier parseable into [`QuoteDetails`].
    #[must_use]
    pub fn identifier(&self) -> &str {
        &self.identifier
    }

    /// Mid level.
    #[must_use]
    pub const fn mid(&self) -> Option<f64> {
        self.mid
    }

    /// Bid level.
    #[must_use]
    pub const fn bid(&self) -> Option<f64> {
        self.bid
    }

    /// Ask level.
    #[must_use]
    pub const fn ask(&self) -> Option<f64> {
        self.ask
    }
}

/// Market quotes observed on the same reference date.
///
/// `{"reference_date": "2025-11-11", "quotes": [{"identifier": ..., "mid": ...}, ...]}`.
///
/// Convert the records into a [`QuoteStore`] with [`TryFrom`]. Quote identifiers
/// must be unique regardless of case.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuoteStoreRecords {
    reference_date: Date,
    quotes: Vec<QuoteRecord>,
}

impl QuoteStoreRecords {
    /// Groups the quotes observed on a common valuation date.
    #[must_use]
    pub const fn new(reference_date: Date, quotes: Vec<QuoteRecord>) -> Self {
        Self {
            reference_date,
            quotes,
        }
    }

    /// Reference date of the quotes.
    #[must_use]
    pub const fn reference_date(&self) -> Date {
        self.reference_date
    }

    /// The quote records.
    #[must_use]
    pub fn quotes(&self) -> &[QuoteRecord] {
        &self.quotes
    }
}

impl TryFrom<QuoteStoreRecords> for QuoteStore {
    type Error = QSError;

    fn try_from(records: QuoteStoreRecords) -> Result<Self, Self::Error> {
        let mut store = Self::new(records.reference_date);
        for rec in records.quotes {
            let details = QuoteDetails::from_str(&rec.identifier)?;
            let levels = QuoteLevels::new(rec.mid, rec.bid, rec.ask);
            store.import_quote(Quote::new(details, levels))?;
        }
        Ok(store)
    }
}

/// Provider of market data loaded from quotes.
#[derive(Debug, Clone, Serialize, Default)]
pub struct QuoteStore {
    reference_date: Date,
    quotes: HashMap<String, Quote>,
    #[serde(skip)]
    identifiers: HashMap<String, String>,
}

impl<'de> Deserialize<'de> for QuoteStore {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct StoredQuotes {
            reference_date: Date,
            quotes: HashMap<String, Quote>,
        }
        let stored = StoredQuotes::deserialize(deserializer)?;
        let mut result = Self::new(stored.reference_date);
        for quote in stored.quotes.into_values() {
            result
                .import_quote(quote)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(result)
    }
}

impl QuoteStore {
    /// Creates an empty market data provider.
    #[must_use]
    pub fn new(reference_date: Date) -> Self {
        Self {
            reference_date,
            quotes: HashMap::new(),
            identifiers: HashMap::new(),
        }
    }
    /// Returns the reference date for the provider.
    #[must_use]
    pub const fn reference_date(&self) -> Date {
        self.reference_date
    }

    fn import_quote(&mut self, quote: Quote) -> Result<(), QSError> {
        let identifier = quote.details().identifier();
        if self.quote(&identifier).is_some() {
            return Err(QSError::InvalidValueErr(format!(
                "duplicate quote identifier (case insensitive): {identifier}"
            )));
        }
        self.add_quote(quote);
        Ok(())
    }

    /// Replaces the complete quote, including bid and ask, for this identifier.
    /// Omitted levels in an explicit replacement clear their previous values.
    pub fn add_quote(&mut self, quote: Quote) {
        let id = quote.details().identifier();
        if let Some(previous) = self.identifiers.insert(id.to_ascii_lowercase(), id.clone()) {
            self.quotes.remove(&previous);
        }
        self.quotes.insert(id, quote);
    }

    /// Returns a quote by identifier.
    #[must_use]
    pub fn quote(&self, identifier: &str) -> Option<&Quote> {
        self.identifiers
            .get(&identifier.to_ascii_lowercase())
            .and_then(|key| self.quotes.get(key))
    }

    /// Removes a quote using a case-insensitive identifier.
    pub fn remove_quote(&mut self, identifier: &str) -> Option<Quote> {
        self.identifiers
            .remove(&identifier.to_ascii_lowercase())
            .and_then(|key| self.quotes.remove(&key))
    }

    /// Returns all stored quotes.
    #[must_use]
    pub const fn quotes(&self) -> &HashMap<String, Quote> {
        &self.quotes
    }
}

impl QuoteSelector for QuoteStore {
    fn select(&self, identifier: &str) -> Option<Quote> {
        self.quote(identifier).cloned()
    }

    fn reference_date(&self) -> Date {
        self.reference_date
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(identifier: &str, mid: f64) -> Result<Quote, QSError> {
        Ok(Quote::new(identifier.parse()?, QuoteLevels::with_mid(mid)))
    }

    #[test]
    fn lookup_selection_and_replacement_ignore_identifier_case() -> crate::TestResult {
        let mut store = QuoteStore::new(Date::new(2026, 1, 15));
        store.add_quote(quote("Swap_USD_SOFR_5Y_Annual", 0.03)?);
        assert_eq!(
            store
                .quote("sWaP_usd_sofr_5y_annual")
                .ok_or("missing quote")?
                .levels()
                .mid(),
            Some(0.03)
        );
        assert!(store.select("SWAP_USD_SOFR_5Y_ANNUAL").is_some());
        store.add_quote(quote("swap_usd_sofr_5y_annual", 0.04)?);
        assert_eq!(store.quotes().len(), 1);
        assert_eq!(
            store
                .quote("Swap_USD_SOFR_5Y_Annual")
                .ok_or("missing quote")?
                .levels()
                .mid(),
            Some(0.04)
        );
        assert_eq!(
            store
                .quote("SWAP_USD_SOFR_5Y_ANNUAL")
                .ok_or("missing quote")?
                .details()
                .identifier(),
            "swap_usd_sofr_5y_annual"
        );
        assert!(store.remove_quote("SWAP_USD_SOFR_5Y_ANNUAL").is_some());
        assert!(store.quotes().is_empty());
        Ok(())
    }

    #[test]
    fn native_serde_rebuilds_the_lookup_index_and_preserves_display_names() -> crate::TestResult {
        let mut store = QuoteStore::new(Date::new(2026, 1, 15));
        store.add_quote(quote(
            "FixedRateBond_USD_SOFR_5Y_Annual_0.04_AnchorPrice",
            99.0,
        )?);
        let encoded = serde_json::to_value(&store)?;
        assert!(encoded.get("identifiers").is_none());
        let decoded: QuoteStore = serde_json::from_value(encoded)?;
        assert!(decoded
            .select("fixedratebond_usd_sofr_5y_annual_0.04_anchorprice")
            .is_some());
        assert!(decoded
            .quotes()
            .contains_key("FixedRateBond_USD_SOFR_5Y_Annual_0.04_AnchorPrice"));
        Ok(())
    }

    #[test]
    fn imports_reject_duplicates_in_either_order_but_updates_replace_all_levels(
    ) -> crate::TestResult {
        let reference_date = Date::new(2026, 1, 15);
        let original = QuoteRecord {
            identifier: "OIS_USD_SOFR_1Y".into(),
            mid: Some(0.03),
            bid: Some(0.029),
            ask: Some(0.031),
        };
        for identifier in ["ois_usd_sofr_1y", "OIS_USD_SOFR_1Y"] {
            let replacement = QuoteRecord {
                identifier: identifier.into(),
                mid: Some(0.043),
                bid: None,
                ask: None,
            };
            for quotes in [
                vec![original.clone(), replacement.clone()],
                vec![replacement, original.clone()],
            ] {
                assert!(QuoteStore::try_from(QuoteStoreRecords {
                    reference_date,
                    quotes
                })
                .is_err());
            }
        }
        let mut store = QuoteStore::try_from(QuoteStoreRecords {
            reference_date,
            quotes: vec![original],
        })?;
        store.add_quote(quote("ois_usd_sofr_1y", 0.04)?);
        let levels = store
            .quote("OIS_USD_SOFR_1Y")
            .ok_or("missing quote")?
            .levels();
        assert_eq!(
            (levels.mid(), levels.bid(), levels.ask()),
            (Some(0.04), None, None)
        );
        let mut encoded = serde_json::to_value(&store)?;
        encoded["quotes"]["duplicate"] = serde_json::to_value(quote("OIS_USD_SOFR_1Y", 0.05)?)?;
        assert!(serde_json::from_value::<QuoteStore>(encoded).is_err());
        Ok(())
    }
}
