use std::{cell::RefCell, collections::HashMap, rc::Rc};

use crate::{
    ad::Recorded,
    core::{
        elements::volatilitysurfaceelement::{
            ADVolatilitySurfaceElement, VolatilitySurfaceElement,
        },
        marketdatahandling::constructedelementstore::SharedElement,
    },
    indices::marketindex::MarketIndex,
    quotes::{quote::Level, quoteselector::QuoteSelector},
    time::{date::Date, period::Period},
    utils::errors::{QSError, Result},
    volatility::{
        interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
        sabrnodequotes::collect_sabr_nodes,
        sabrvolatilitysurface::SabrVolatilitySurface,
        smilemodel::{SabrSmileConfiguration, SmileModel},
        volatilityindexing::{F64Key, SmileType},
        volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
    },
};
use std::collections::{BTreeMap, BTreeSet};

/// Stateless builder that constructs volatility surfaces from
/// [`VolatilitySurfaceConfiguration`] specs and a quote store.
///
/// With [`SmileModel::Interpolated`] it builds an
/// [`InterpolatedVolatilitySurface`]. Node coordinates use
/// `quote.strike().resolve(0.0)`: ATM maps to zero and relative strikes to
/// their payload. No forward-dependent coordinate conversion is performed
/// from the configured smile metadata.
///
/// With [`SmileModel::Sabr`] it builds a [`SabrVolatilitySurface`] from an
/// ATM volatility and `SabrRho`/`SabrNu` quotes at each expiry.
pub struct VolatilitySurfaceBuilder {
    specs: Vec<VolatilitySurfaceConfiguration>,
}

impl VolatilitySurfaceBuilder {
    /// Creates a new builder from a list of surface specifications.
    #[must_use]
    pub const fn new(specs: Vec<VolatilitySurfaceConfiguration>) -> Self {
        Self { specs }
    }

    /// Builds all configured surfaces from the given quote source.
    ///
    /// # Errors
    /// Returns an error when a quote is missing, belongs to another market
    /// index, lacks an expiry or strike, or duplicates an expiry-strike node.
    /// Empty quote lists and invalid node coordinates or volatilities are rejected.
    /// A second configuration for the same market index also produces an
    /// error.
    pub fn build(
        &self,
        selector: &impl QuoteSelector,
        level: Level,
    ) -> Result<HashMap<MarketIndex, VolatilitySurfaceElement>> {
        let reference_date = selector.reference_date();
        let mut surfaces = HashMap::new();

        for spec in &self.specs {
            let surface: SharedElement<dyn ADVolatilitySurfaceElement> = match spec.smile_model() {
                SmileModel::Interpolated => {
                    self.build_one(spec, selector, level, reference_date).map(
                        |(surface, labels)| -> SharedElement<dyn ADVolatilitySurfaceElement> {
                            Rc::new(RefCell::new(
                                surface
                                    .with_labels(&labels)
                                    .with_calibration_instrument_ids(&labels),
                            ))
                        },
                    )
                }
                SmileModel::Sabr(configuration) => {
                    build_sabr(spec, configuration, selector, level, reference_date).map(
                        |surface| -> SharedElement<dyn ADVolatilitySurfaceElement> {
                            Rc::new(RefCell::new(surface))
                        },
                    )
                }
            }
            .map_err(|error| {
                error.context(format!(
                    "building volatility surface {}",
                    spec.market_index()
                ))
            })?;
            let element = VolatilitySurfaceElement::new(spec.market_index().clone(), surface);
            if surfaces
                .insert(spec.market_index().clone(), element)
                .is_some()
            {
                return Err(QSError::InvalidValueErr(format!(
                    "Duplicate volatility surface configuration for index {}",
                    spec.market_index()
                )));
            }
        }

        Ok(surfaces)
    }

    /// Builds one volatility surface from its configured quotes and coordinate conventions.
    #[allow(clippy::unused_self)]
    fn build_one(
        &self,
        spec: &VolatilitySurfaceConfiguration,
        selector: &impl QuoteSelector,
        level: Level,
        reference_date: Date,
    ) -> Result<(InterpolatedVolatilitySurface<Recorded>, Vec<String>)> {
        if spec.quotes().is_empty() {
            return Err(QSError::InvalidValueErr(format!(
                "Volatility surface for {} requires at least one quote",
                spec.market_index(),
            )));
        }
        let mut coordinates = BTreeSet::new();
        let mut points: BTreeMap<Period, BTreeMap<F64Key, Recorded>> = BTreeMap::new();
        let mut node_labels: BTreeMap<Period, BTreeMap<F64Key, String>> = BTreeMap::new();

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
                    "Quote {qid} belongs to {:?}, expected surface index {}",
                    details.market_index(),
                    spec.market_index()
                )));
            }

            let expiry = details.option_expiry().ok_or_else(|| {
                QSError::InvalidValueErr(format!("Quote {qid} missing option_expiry"))
            })?;
            let strike = details
                .strike()
                .ok_or_else(|| QSError::InvalidValueErr(format!("Quote {qid} missing strike")))?;

            let coordinate = strike.resolve(0.0);
            let key = F64Key::new(if coordinate == 0.0 { 0.0 } else { coordinate });
            if !val.is_finite()
                || val < 0.0
                || !key.value().is_finite()
                || expiry.period_in_year() <= 0.0
            {
                return Err(QSError::InvalidValueErr(format!(
                    "Invalid volatility surface node {qid}: require positive periods, a finite key, and finite non-negative volatility"
                )));
            }
            if !coordinates.insert((F64Key::new(expiry.period_in_year()), key.clone())) {
                return Err(QSError::InvalidValueErr(format!(
                    "Duplicate volatility surface coordinates for quote {qid}"
                )));
            }
            node_labels
                .entry(expiry)
                .or_default()
                .insert(key.clone(), qid.clone());
            points
                .entry(expiry)
                .or_default()
                .insert(key, Recorded::from(val));
        }

        // Keep labels in exactly the same canonical coordinate order used by
        // `InterpolatedVolatilitySurface::pillars`.
        let labels = node_labels
            .values()
            .flat_map(|smile| smile.values().cloned())
            .collect();

        let surface = InterpolatedVolatilitySurface::new(
            reference_date,
            spec.market_index().clone(),
            points,
            spec.volatility_type().clone(),
            spec.smile_type(),
        )
        .with_extrapolation_policy(spec.extrapolation_policy());

        Ok((surface, labels))
    }
}

/// Builds a SABR surface from an ATM volatility, `ρ` and `ν` per expiry.
fn build_sabr(
    spec: &VolatilitySurfaceConfiguration,
    configuration: &SabrSmileConfiguration,
    selector: &impl QuoteSelector,
    level: Level,
    reference_date: Date,
) -> Result<SabrVolatilitySurface<Recorded>> {
    if spec.smile_type() != SmileType::Strike {
        return Err(QSError::InvalidValueErr(format!(
            "SABR surfaces evaluate absolute strikes; configure smile_type Strike, not {:?}",
            spec.smile_type()
        )));
    }
    let quotes = collect_sabr_nodes(
        spec.quotes(),
        selector,
        level,
        spec.market_index(),
        spec.volatility_type(),
        false,
    )?;
    let mut nodes = Vec::with_capacity(quotes.len());
    let mut labels = Vec::with_capacity(3 * quotes.len());
    let mut atm_identifiers = Vec::with_capacity(quotes.len());
    for quote in &quotes {
        nodes.push((quote.expiry(), quote.node()));
        labels.extend(quote.labels().iter().cloned());
        atm_identifiers.push(quote.labels()[0].clone());
    }
    Ok(SabrVolatilitySurface::new(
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

    const QUOTE: &str = "CapletFloorlet_USD_SOFR_3M_1Y_Absolute_0.03_Straddle_Black";

    fn build(
        nodes: &[(&str, f64)],
        policy: ExtrapolationPolicy,
    ) -> Result<HashMap<MarketIndex, VolatilitySurfaceElement>> {
        let mut store = QuoteStore::new(Date::new(2025, 1, 1));
        for &(identifier, value) in nodes {
            store.add_quote(Quote::new(
                identifier.parse()?,
                QuoteLevels::with_mid(value),
            ));
        }
        let configuration = VolatilitySurfaceConfiguration::new(
            MarketIndex::SOFR,
            VolatilityType::Black,
            SmileType::Strike,
            nodes
                .iter()
                .map(|&(identifier, _)| identifier.to_string())
                .collect(),
        )
        .with_extrapolation_policy(policy);
        VolatilitySurfaceBuilder::new(vec![configuration]).build(&store, Level::Mid)
    }

    #[test]
    fn builder_supports_single_quote_and_propagates_extrapolation_policy() -> Result<()> {
        for policy in [ExtrapolationPolicy::Reject, ExtrapolationPolicy::Flat] {
            let elements = build(&[(QUOTE, 0.20)], policy)?;
            let element = elements
                .get(&MarketIndex::SOFR)
                .expect("built surface")
                .surface();
            assert!(
                (element
                    .volatility_from_period(Period::new(1, TimeUnit::Years), 0.03)?
                    .value()
                    - 0.20)
                    .abs()
                    < 1e-12
            );
            let query = element.volatility_from_period(Period::new(2, TimeUnit::Years), 0.04);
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
                &[(
                    "CapletFloorlet_USD_SOFR_3M_0Y_Absolute_0.03_Straddle_Black",
                    0.20
                )],
                policy
            )
            .is_err());
            for nodes in [
                vec![
                    (QUOTE, 0.20),
                    (
                        "CapletFloorlet_USD_SOFR_3M_12M_Absolute_0.03_Straddle_Black",
                        0.30,
                    ),
                ],
                vec![
                    (
                        "CapletFloorlet_USD_SOFR_3M_1Y_Absolute_0_Straddle_Black",
                        0.20,
                    ),
                    (
                        "CapletFloorlet_USD_SOFR_3M_1Y_Absolute_-0_Straddle_Black",
                        0.30,
                    ),
                ],
            ] {
                let error = build(&nodes, policy)
                    .err()
                    .expect("aliased coordinates must fail");
                assert!(error.to_string().contains("Duplicate"));
            }
        }
    }
}
