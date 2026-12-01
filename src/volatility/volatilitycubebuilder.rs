use std::{cell::RefCell, collections::HashMap, rc::Rc};

use crate::{
    ad::Recorded,
    core::{
        elements::volatilitycubelement::{ADVolatilityCubeElement, VolatilityCubeElement},
        marketdatahandling::constructedelementstore::SharedElement,
    },
    indices::marketindex::MarketIndex,
    quotes::{quote::Level, quoteselector::QuoteSelector},
    time::{date::Date, period::Period},
    utils::errors::{QSError, Result},
    volatility::{
        interpolatedvolatilitycube::InterpolatedVolatilityCube,
        sabrnodequotes::collect_sabr_nodes,
        sabrvolatilitycube::SabrVolatilityCube,
        smilemodel::{SabrSmileConfiguration, SmileModel},
        volatilitycubeconfiguration::VolatilityCubeConfiguration,
        volatilityindexing::{F64Key, SmileType},
    },
};
use std::collections::{BTreeMap, BTreeSet};

/// Stateless builder that constructs volatility cubes from
/// [`VolatilityCubeConfiguration`] specs and a quote store.
///
/// Cubes are typically used for swaption volatilities. With
/// [`SmileModel::Interpolated`] it builds an [`InterpolatedVolatilityCube`];
/// node keys use `strike.resolve(0.0)`, and smile metadata does not perform
/// forward-dependent strike, delta, or log-moneyness conversion. With
/// [`SmileModel::Sabr`] it builds a [`SabrVolatilityCube`] from an ATM
/// volatility and `SabrRho`/`SabrNu` quotes at each expiry-tenor node.
pub struct VolatilityCubeBuilder {
    specs: Vec<VolatilityCubeConfiguration>,
}

impl VolatilityCubeBuilder {
    /// Creates a new builder from a list of cube specifications.
    #[must_use]
    pub const fn new(specs: Vec<VolatilityCubeConfiguration>) -> Self {
        Self { specs }
    }

    /// Builds all configured cubes from the given quote source.
    ///
    /// # Errors
    /// Returns an error when a quote is missing, belongs to another market
    /// index, lacks an expiry, tenor, or strike, or duplicates an
    /// expiry-tenor-strike node. A second configuration for the same market
    /// index also produces an error. Empty quote lists and invalid node
    /// coordinates or volatilities are rejected.
    pub fn build(
        &self,
        selector: &impl QuoteSelector,
        level: Level,
    ) -> Result<HashMap<MarketIndex, VolatilityCubeElement>> {
        let reference_date = selector.reference_date();
        let mut cubes = HashMap::new();

        for spec in &self.specs {
            let cube: SharedElement<dyn ADVolatilityCubeElement> = match spec.smile_model() {
                SmileModel::Interpolated => {
                    self.build_one(spec, selector, level, reference_date).map(
                        |(cube, labels)| -> SharedElement<dyn ADVolatilityCubeElement> {
                            Rc::new(RefCell::new(
                                cube.with_labels(&labels)
                                    .with_calibration_instrument_ids(&labels),
                            ))
                        },
                    )
                }
                SmileModel::Sabr(configuration) => {
                    build_sabr(spec, configuration, selector, level, reference_date).map(
                        |cube| -> SharedElement<dyn ADVolatilityCubeElement> {
                            Rc::new(RefCell::new(cube))
                        },
                    )
                }
            }
            .map_err(|error| {
                error.context(format!("building volatility cube {}", spec.market_index()))
            })?;
            let element = VolatilityCubeElement::new(spec.market_index().clone(), cube);
            if cubes.insert(spec.market_index().clone(), element).is_some() {
                return Err(QSError::InvalidValueErr(format!(
                    "Duplicate volatility cube configuration for index {}",
                    spec.market_index()
                )));
            }
        }

        Ok(cubes)
    }

    /// Builds one volatility cube from its configured expiry, tenor and smile quotes.
    #[allow(clippy::unused_self)]
    fn build_one(
        &self,
        spec: &VolatilityCubeConfiguration,
        selector: &impl QuoteSelector,
        level: Level,
        reference_date: Date,
    ) -> Result<(InterpolatedVolatilityCube<Recorded>, Vec<String>)> {
        if spec.quotes().is_empty() {
            return Err(QSError::InvalidValueErr(format!(
                "Volatility cube for {} requires at least one quote",
                spec.market_index(),
            )));
        }
        let mut coordinates = BTreeSet::new();
        let mut points: BTreeMap<Period, BTreeMap<Period, BTreeMap<F64Key, Recorded>>> =
            BTreeMap::new();
        let mut node_labels: BTreeMap<Period, BTreeMap<Period, BTreeMap<F64Key, String>>> =
            BTreeMap::new();

        for qid in spec.quotes() {
            let quote = selector
                .select(qid)
                .ok_or_else(|| QSError::NotFoundErr(format!("Quote not found: {qid}")))?;
            let val = quote.levels().value(level).map_err(|error| {
                error.context(format!("reading {level:?} volatility quote '{qid}'"))
            })?;
            let details = quote.details();
            if details.market_index() != Some(spec.market_index()) {
                return Err(QSError::InvalidValueErr(format!(
                    "Quote {qid} belongs to {:?}, expected cube index {}",
                    details.market_index(),
                    spec.market_index()
                )));
            }

            let expiry = details.option_expiry().ok_or_else(|| {
                QSError::InvalidValueErr(format!("Quote {qid} missing option_expiry"))
            })?;
            let tenor = details
                .tenor()
                .ok_or_else(|| QSError::InvalidValueErr(format!("Quote {qid} missing tenor")))?;
            let strike = details
                .strike()
                .ok_or_else(|| QSError::InvalidValueErr(format!("Quote {qid} missing strike")))?;

            let coordinate = strike.resolve(0.0);
            let key = F64Key::new(if coordinate == 0.0 { 0.0 } else { coordinate });
            if !val.is_finite()
                || val < 0.0
                || !key.value().is_finite()
                || expiry.period_in_year() <= 0.0
                || tenor.period_in_year() <= 0.0
            {
                return Err(QSError::InvalidValueErr(format!(
                    "Invalid volatility cube node {qid}: require positive periods, a finite key, and finite non-negative volatility"
                )));
            }
            if !coordinates.insert((
                F64Key::new(expiry.period_in_year()),
                F64Key::new(tenor.period_in_year()),
                key.clone(),
            )) {
                return Err(QSError::InvalidValueErr(format!(
                    "Duplicate volatility cube coordinates for quote {qid}"
                )));
            }
            node_labels
                .entry(expiry)
                .or_default()
                .entry(tenor)
                .or_default()
                .insert(key.clone(), qid.clone());
            points
                .entry(expiry)
                .or_default()
                .entry(tenor)
                .or_default()
                .insert(key, Recorded::from(val));
        }

        // Keep labels in exactly the same canonical coordinate order used by
        // `InterpolatedVolatilityCube::pillars`.
        let labels = node_labels
            .values()
            .flat_map(|tenors| tenors.values().flat_map(|smile| smile.values().cloned()))
            .collect();

        let cube = InterpolatedVolatilityCube::new(
            reference_date,
            spec.market_index().clone(),
            points,
            spec.volatility_type().clone(),
            spec.smile_type(),
        )
        .with_extrapolation_policy(spec.extrapolation_policy());

        Ok((cube, labels))
    }
}

/// Builds a SABR cube from an ATM volatility, `ρ` and `ν` per expiry and tenor.
fn build_sabr(
    spec: &VolatilityCubeConfiguration,
    configuration: &SabrSmileConfiguration,
    selector: &impl QuoteSelector,
    level: Level,
    reference_date: Date,
) -> Result<SabrVolatilityCube<Recorded>> {
    if spec.smile_type() != SmileType::Strike {
        return Err(QSError::InvalidValueErr(format!(
            "SABR cubes evaluate absolute strikes; configure smile_type Strike, not {:?}",
            spec.smile_type()
        )));
    }
    let quotes = collect_sabr_nodes(
        spec.quotes(),
        selector,
        level,
        spec.market_index(),
        spec.volatility_type(),
        true,
    )?;
    let mut nodes = Vec::with_capacity(quotes.len());
    let mut labels = Vec::with_capacity(3 * quotes.len());
    let mut atm_identifiers = Vec::with_capacity(quotes.len());
    for quote in &quotes {
        let tenor = quote.tenor().ok_or_else(|| {
            QSError::InvalidValueErr(format!(
                "SABR cube node {} lacks a tenor",
                quote.labels()[0]
            ))
        })?;
        nodes.push((quote.expiry(), tenor, quote.node()));
        labels.extend(quote.labels().iter().cloned());
        atm_identifiers.push(quote.labels()[0].clone());
    }
    Ok(SabrVolatilityCube::new(
        reference_date,
        spec.market_index().clone(),
        spec.volatility_type().clone(),
        *configuration,
        nodes,
    )?
    .with_extrapolation_policy(spec.extrapolation_policy())
    .with_labels(&labels)?
    .with_calibration_instrument_ids(&atm_identifiers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::{
        ExtrapolationPolicy, Quote, QuoteLevels, QuoteStore, SmileType, TimeUnit, VolatilityType,
    };
    use crate::volatility::smilemodel::{SabrSmileConfiguration, SmileModel};

    const QUOTE: &str = "Swaption_USD_SOFR_1Y_5Y_Absolute_0.03_Black";

    fn build(
        nodes: &[(&str, f64)],
        policy: ExtrapolationPolicy,
    ) -> Result<HashMap<MarketIndex, VolatilityCubeElement>> {
        let mut store = QuoteStore::new(Date::new(2025, 1, 1));
        for &(identifier, value) in nodes {
            store.add_quote(Quote::new(
                identifier.parse()?,
                QuoteLevels::with_mid(value),
            ));
        }
        let configuration = VolatilityCubeConfiguration::new(
            MarketIndex::SOFR,
            VolatilityType::Black,
            SmileType::Strike,
            nodes
                .iter()
                .map(|&(identifier, _)| identifier.to_string())
                .collect(),
        )
        .with_extrapolation_policy(policy);
        VolatilityCubeBuilder::new(vec![configuration]).build(&store, Level::Mid)
    }

    #[test]
    fn builder_supports_single_quote_and_propagates_extrapolation_policy() -> Result<()> {
        for policy in [ExtrapolationPolicy::Reject, ExtrapolationPolicy::Flat] {
            let elements = build(&[(QUOTE, 0.20)], policy)?;
            let element = elements.get(&MarketIndex::SOFR).expect("built cube").cube();
            assert!(
                (element
                    .volatility_from_period(
                        Period::new(1, TimeUnit::Years),
                        Period::new(5, TimeUnit::Years),
                        0.03
                    )?
                    .value()
                    - 0.20)
                    .abs()
                    < 1e-12
            );
            let query = element.volatility_from_period(
                Period::new(2, TimeUnit::Years),
                Period::new(10, TimeUnit::Years),
                0.04,
            );
            if policy == ExtrapolationPolicy::Reject {
                assert!(query.is_err());
            } else {
                assert!((query?.value() - 0.20).abs() < 1e-12);
            }
        }
        Ok(())
    }

    #[test]
    fn builder_rejects_empty_invalid_and_aliased_nodes() {
        for policy in [ExtrapolationPolicy::Reject, ExtrapolationPolicy::Flat] {
            assert!(build(&[], policy).is_err());
            for value in [-0.01, f64::NAN, f64::INFINITY] {
                assert!(build(&[(QUOTE, value)], policy).is_err());
            }
            assert!(build(
                &[("Swaption_USD_SOFR_1Y_0Y_Absolute_0.03_Black", 0.20)],
                policy
            )
            .is_err());
            for nodes in [
                vec![
                    (QUOTE, 0.20),
                    ("Swaption_USD_SOFR_12M_60M_Absolute_0.03_Black", 0.30),
                ],
                vec![
                    ("Swaption_USD_SOFR_1Y_5Y_Absolute_0_Black", 0.20),
                    ("Swaption_USD_SOFR_1Y_5Y_Absolute_-0_Black", 0.30),
                ],
            ] {
                let error = build(&nodes, policy)
                    .err()
                    .expect("aliased coordinates must fail");
                assert!(error.to_string().contains("Duplicate"));
            }
        }
    }

    #[test]
    fn sabr_cube_exposes_every_node_quote_as_a_pillar() -> Result<()> {
        let nodes = [
            ("Swaption_USD_SOFR_1Y_5Y_ATM_Normal", 0.009),
            ("SabrRho_Swaption_USD_SOFR_1Y_5Y", -0.2),
            ("SabrNu_Swaption_USD_SOFR_1Y_5Y", 0.4),
        ];
        let mut store = QuoteStore::new(Date::new(2025, 1, 1));
        for &(identifier, value) in &nodes {
            store.add_quote(Quote::new(
                identifier.parse()?,
                QuoteLevels::with_mid(value),
            ));
        }
        let identifiers: Vec<String> = nodes.iter().map(|(id, _)| (*id).to_string()).collect();
        let sabr = SmileModel::Sabr(SabrSmileConfiguration::new(0.0)?);
        let configuration = VolatilityCubeConfiguration::new(
            MarketIndex::SOFR,
            VolatilityType::Normal,
            SmileType::Strike,
            identifiers.clone(),
        )
        .with_smile_model(sabr);
        let cubes = VolatilityCubeBuilder::new(vec![configuration]).build(&store, Level::Mid)?;
        let cube = cubes
            .get(&MarketIndex::SOFR)
            .ok_or_else(|| QSError::NotFoundErr("SABR cube".into()))?
            .cube();
        assert_eq!(cube.pillar_labels(), Some(identifiers.clone()));
        assert_eq!(
            cube.calibration_instrument_ids(),
            Some(vec![identifiers[0].clone()])
        );
        let delta = VolatilityCubeConfiguration::new(
            MarketIndex::SOFR,
            VolatilityType::Normal,
            SmileType::Delta,
            identifiers,
        )
        .with_smile_model(sabr);
        assert!(VolatilityCubeBuilder::new(vec![delta])
            .build(&store, Level::Mid)
            .is_err());
        Ok(())
    }
}
