use quantsupport::prelude::*;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

#[derive(serde::Deserialize)]
struct JSONCurveSpecs {
    curve_specs: Vec<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct JSONCreditCurveSpecs {
    credit_curve_specs: Vec<CreditCurveConfiguration>,
}

/// Volatility surface and cube configurations loaded from `vol_specs.json`.
#[derive(serde::Deserialize)]
pub struct VolSpecs {
    volatility_surfaces: Vec<VolatilitySurfaceConfiguration>,
    volatility_cubes: Vec<VolatilityCubeConfiguration>,
}

impl VolSpecs {
    /// Returns the rate volatility surfaces and cubes used for calibration.
    #[must_use]
    pub fn into_configurations(
        self,
    ) -> (
        Vec<VolatilitySurfaceConfiguration>,
        Vec<VolatilityCubeConfiguration>,
    ) {
        (self.volatility_surfaces, self.volatility_cubes)
    }
}

/// Loads and validates the market quotes for the XVA benchmark.
///
/// # Errors
/// Propagates file, JSON and quote-validation errors.
pub fn load_quotes(path: &Path) -> Result<QuoteStore> {
    let file =
        File::open(path).map_err(|e| QSError::NotFoundErr(format!("{}: {e}", path.display())))?;
    let reader = BufReader::new(file);
    let records: QuoteStoreRecords =
        serde_json::from_reader(reader).map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
    QuoteStore::try_from(records)
}

/// Loads yield curves using the market index to determine currency.
/// Older files may also contain a redundant `currency` field.
///
/// # Errors
/// Propagates file, JSON and configuration errors.
pub fn load_curve_specs(path: &Path) -> Result<Vec<CurveConfiguration>> {
    let file =
        File::open(path).map_err(|e| QSError::NotFoundErr(format!("{}: {e}", path.display())))?;
    let reader = BufReader::new(file);
    let json: JSONCurveSpecs =
        serde_json::from_reader(reader).map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
    json.curve_specs
        .into_iter()
        .map(|mut spec| {
            if let Some(fields) = spec.as_object_mut() {
                fields.remove("currency");
            }
            serde_json::from_value(spec).map_err(|e| QSError::InvalidValueErr(e.to_string()))
        })
        .collect()
}

/// Loads the credit curve configurations used for calibrated CVA.
///
/// # Errors
/// Propagates file and JSON configuration errors.
pub fn load_credit_curve_specs(path: &Path) -> Result<Vec<CreditCurveConfiguration>> {
    let file =
        File::open(path).map_err(|e| QSError::NotFoundErr(format!("{}: {e}", path.display())))?;
    let reader = BufReader::new(file);
    let json: JSONCreditCurveSpecs =
        serde_json::from_reader(reader).map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
    Ok(json.credit_curve_specs)
}

/// Loads the rate volatility surfaces and cubes used for model calibration.
///
/// # Errors
/// Propagates file and JSON configuration errors.
pub fn load_vol_specs(path: &Path) -> Result<VolSpecs> {
    let file =
        File::open(path).map_err(|e| QSError::NotFoundErr(format!("{}: {e}", path.display())))?;
    let reader = BufReader::new(file);
    serde_json::from_reader(reader).map_err(|e| QSError::InvalidValueErr(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    type FixtureResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn data_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/xva")
    }

    #[test]
    fn benchmark_yield_curves_have_finite_mid_quotes_for_every_pillar() -> Result<()> {
        let data = data_dir();
        let curves = load_curve_specs(&data.join("curve_specs.json"))?;
        let market = load_quotes(&data.join("quotes.json"))?;
        assert_eq!(curves.len(), 5);
        for index in [MarketIndex::TermSOFR3m, MarketIndex::ICP] {
            assert!(
                curves.iter().any(|curve| curve.market_index() == &index),
                "missing {index}"
            );
        }
        for curve in curves {
            assert!(
                !curve.quotes().is_empty(),
                "no pillars for {}",
                curve.market_index()
            );
            for identifier in curve.quotes() {
                let quote = market
                    .quote(identifier)
                    .unwrap_or_else(|| panic!("missing {identifier} for {}", curve.market_index()));
                assert!(
                    quote.levels().value(Level::Mid)?.is_finite(),
                    "{identifier}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn benchmark_cds_spreads_are_positive_for_the_csa_counterparty() -> FixtureResult {
        let data = data_dir();
        let curves = load_credit_curve_specs(&data.join("credit_curve_specs.json"))?;
        let [credit] = curves.as_slice() else {
            panic!("expected one counterparty credit curve");
        };
        let market = load_quotes(&data.join("quotes.json"))?;
        let csa: CSATerms = serde_json::from_reader(File::open(data.join("csa_terms.json"))?)?;
        assert_eq!(
            credit.market_index(),
            &MarketIndex::Credit("CORPORATE-A".into())
        );
        assert_eq!(credit.currency(), Currency::USD);
        assert_eq!(credit.discount_index(), &MarketIndex::SOFR);
        assert_eq!(credit.recovery(), 0.4);
        assert!(!credit.enable_extrapolation());
        assert_eq!(csa.credit_index(), Some(credit.market_index()));
        assert_eq!(csa.recovery(), credit.recovery());
        assert_eq!(csa.collateral_currency(), credit.currency());

        assert_eq!(credit.quotes().len(), 4);
        for (identifier, years) in credit.quotes().iter().zip([1, 3, 5, 10]) {
            assert_eq!(identifier, &format!("Cds_CORPORATE-A_USD_{years}Y"));
            let quote = market
                .quote(identifier)
                .unwrap_or_else(|| panic!("missing CDS pillar {identifier}"));
            assert_eq!(*quote.details().instrument(), QuoteInstrument::CDS);
            assert_eq!(quote.details().market_index(), Some(credit.market_index()));
            assert_eq!(quote.details().currency(), Some(credit.currency()));
            let spread = quote.levels().value(Level::Mid)?;
            assert!(
                spread.is_finite() && spread > 0.0,
                "{identifier} has spread {spread}"
            );
        }
        Ok(())
    }

    #[test]
    fn benchmark_margin_and_funding_terms_are_valid_on_the_market_date() -> FixtureResult {
        let data = data_dir();
        let csa: CSATerms = serde_json::from_reader(File::open(data.join("csa_terms.json"))?)?;
        csa.validate()?;
        assert!(csa.variation_margin());
        assert_eq!(csa.counterparty_threshold(), 100_000.0);
        assert_eq!(csa.own_threshold(), 100_000.0);
        assert_eq!(csa.minimum_transfer_amount(), 10_000.0);
        // The benchmark also prices the same portfolio without variation margin.
        let csa = csa.with_variation_margin(false);
        csa.validate()?;

        let reference = load_quotes(&data.join("quotes.json"))?.reference_date();
        assert_eq!(csa.funding_index(), Some(&MarketIndex::TermSOFR3m));
        let funding = csa
            .funding_spread_curve()
            .ok_or("missing benchmark funding spread curve")?;
        assert_eq!(funding.rates(), &[0.004, 0.005, 0.006]);
        assert_eq!(funding.reference_date(), reference);
        assert!((funding.zero_rate(reference)? - 0.004).abs() < 1e-12);
        Ok(())
    }
}
