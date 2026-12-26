use quantsupport::prelude::*;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

#[derive(serde::Deserialize)]
struct JsonCurveSpecs {
    curve_specs: Vec<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct JsonCreditCurveSpecs {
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

/// Loads and validates the market quotes for the CVA example.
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
    let json: JsonCurveSpecs =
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
    let json: JsonCreditCurveSpecs =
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
    use crate::ExampleResult;
    use quantsupport::xva::csa::VariationMarginAccount;
    use std::path::PathBuf;

    fn data_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data")
    }

    fn portfolio_csa() -> ExampleResult<CsaTerms> {
        let terms: CsaTerms =
            serde_json::from_reader(File::open(data_dir().join("csa_terms.json"))?)?;
        terms.validate()?;
        Ok(terms)
    }

    #[test]
    fn legacy_currency_fields_preserve_discount_and_funding_indices() -> ExampleResult<()> {
        let curves = load_curve_specs(&data_dir().join("curve_specs.json"))?;
        let csa = portfolio_csa()?;
        assert_eq!(curves.len(), 5);
        assert_eq!(csa.funding_index, Some(MarketIndex::TermSOFR3m));
        assert_eq!(csa.collateral_index, MarketIndex::SOFR);
        for index in [
            csa.collateral_index,
            csa.funding_index.expect("term funding index"),
            MarketIndex::ICP,
            MarketIndex::Collateral(Currency::CLP, Currency::USD),
            MarketIndex::ESTR,
        ] {
            assert!(
                curves.iter().any(|curve| curve.market_index() == &index),
                "missing curve for {index}"
            );
        }
        Ok(())
    }

    #[test]
    fn example_cds_and_funding_spreads_match_the_documented_basis_points() -> ExampleResult<()> {
        let data = data_dir();
        let market = load_quotes(&data.join("quotes.json"))?;
        let curves = load_credit_curve_specs(&data.join("credit_curve_specs.json"))?;
        let [credit] = curves.as_slice() else {
            panic!("expected a single credit curve for the netting set");
        };
        let csa = portfolio_csa()?;
        assert_eq!(
            csa.credit_index,
            Some(MarketIndex::Credit("CORPORATE-A".into()))
        );
        assert_eq!(csa.credit_index.as_ref(), Some(credit.market_index()));
        assert_eq!(csa.collateral_currency, Currency::USD);
        assert_eq!(credit.currency(), csa.collateral_currency);
        assert_eq!(credit.discount_index(), &MarketIndex::SOFR);
        assert_eq!(credit.recovery(), 0.4);
        assert_eq!(csa.recovery, credit.recovery());
        assert!(!credit.enable_extrapolation());

        let pillars = [
            ("Cds_CORPORATE-A_USD_1Y", 80.0),
            ("Cds_CORPORATE-A_USD_3Y", 100.0),
            ("Cds_CORPORATE-A_USD_5Y", 120.0),
            ("Cds_CORPORATE-A_USD_10Y", 150.0),
        ];
        assert_eq!(credit.quotes().len(), pillars.len());
        for (identifier, (expected, basis_points)) in credit.quotes().iter().zip(pillars) {
            assert_eq!(identifier, expected);
            let quote = market
                .quote(identifier)
                .unwrap_or_else(|| panic!("missing example CDS quote {identifier}"));
            let spread = quote.levels().value(Level::Mid)?;
            assert!(
                (spread * 10_000.0 - basis_points).abs() < 1e-10,
                "{identifier}"
            );
        }

        let funding = csa
            .funding_spread_curve
            .expect("funding spreads above term SOFR");
        assert_eq!(funding.rates(), &[0.004, 0.005, 0.006]);
        for (years, basis_points) in [(0, 40.0), (2, 50.0), (4, 60.0)] {
            let date = market.reference_date().advance(years, TimeUnit::Years)?;
            let spread = funding.zero_rate(date)?;
            assert!((spread * 10_000.0 - basis_points).abs() < 1e-10, "{date}");
        }
        Ok(())
    }

    #[test]
    fn usd_margin_calls_begin_at_the_minimum_transfer_amount() -> ExampleResult<()> {
        let csa = portfolio_csa()?;
        assert!(csa.variation_margin);
        assert_eq!(csa.counterparty_threshold, 100_000.0);
        assert_eq!(csa.own_threshold, 100_000.0);
        assert_eq!(csa.minimum_transfer_amount, 10_000.0);
        for direction in [-1.0, 1.0] {
            let mut margin = VariationMarginAccount::<f64>::new(
                csa.counterparty_threshold,
                csa.own_threshold,
                csa.minimum_transfer_amount,
            )?;
            let below_call = direction * 109_999.0;
            assert_eq!(margin.exposure_after_call(below_call, 1.0), below_call);
            assert_eq!(
                margin.exposure_after_call(direction * 110_000.0, 1.0),
                direction * 100_000.0
            );
        }
        Ok(())
    }
}
