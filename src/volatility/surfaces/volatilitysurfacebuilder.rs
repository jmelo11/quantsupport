//! Validates surface quotes and orders their labels with the interpolated nodes.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    rc::Rc,
};

use super::{
    interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
    volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
};
use crate::{
    ad::recorded::Recorded,
    core::elements::volatilitysurfaceelement::VolatilitySurfaceElement,
    indices::marketindex::MarketIndex,
    quotes::{
        quote::{Level, QuoteInstrument},
        quoteselector::QuoteSelector,
    },
    time::{date::Date, period::Period},
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::F64Key,
};

/// Builds one interpolated volatility surface per configured market index.
///
/// The builder uses `strike.resolve(0.0)` as the smile coordinate. An absolute
/// 4% rate strike has key `0.04`, ATM has key `0.0`, and a relative offset of
/// 25 basis points has key `0.0025`. The builder has no forward rate and
/// stores these coordinates without converting them to payoff strikes.
///
/// Black caplet pricing looks up the resolved payoff strike. For example,
/// `Relative(0.01)` on a 4% forward queries key `0.0404` on an absolute
/// strike surface. Supply the quotes on the axis the pricer will query.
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
    /// A caplet surface must have one underlying index tenor across all expiries.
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
            let (surface, labels) = self
                .build_one(spec, selector, level, reference_date)
                .map_err(|error| {
                    error.context(format!(
                        "building volatility surface {}",
                        spec.market_index()
                    ))
                })?;
            let surface = surface
                .with_labels(&labels)
                .with_calibration_instrument_ids(&labels);
            let element = VolatilitySurfaceElement::new(
                spec.market_index().clone(),
                Rc::new(RefCell::new(surface)),
            );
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
        let mut caplet_tenor = None;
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

            // A surface has only expiry and strike axes. Never interpolate
            // across the underlying rate tenor as if it were the same coupon.
            if matches!(details.instrument(), QuoteInstrument::CapletFloorlet) {
                let tenor = details.index_tenor().ok_or_else(|| {
                    QSError::InvalidValueErr(format!("Caplet quote {qid} missing index tenor"))
                })?;
                let expected = *caplet_tenor.get_or_insert(tenor);
                if tenor != expected {
                    return Err(QSError::InvalidValueErr(format!(
                        "Caplet quote {qid} has index tenor {tenor}, expected {expected}"
                    )));
                }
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::VolatilitySurfaceBuilder;
    use crate::{
        core::elements::volatilitysurfaceelement::VolatilitySurfaceElement,
        indices::marketindex::MarketIndex,
        math::interpolation::extrapolation::ExtrapolationPolicy,
        quotes::{
            quote::{Level, Quote, QuoteLevels},
            quotestore::QuoteStore,
        },
        time::{date::Date, enums::TimeUnit, period::Period},
        utils::errors::Result,
        volatility::{
            surfaces::volatilitysurfaceconfiguration::VolatilitySurfaceConfiguration,
            volatilityindexing::{SmileType, VolatilityType},
        },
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
        let expiry = Period::new(1, TimeUnit::Years);
        let later = Period::new(2, TimeUnit::Years);
        for (quote, key) in [
            (QUOTE, 0.03),
            ("CapletFloorlet_USD_SOFR_3M_1Y_ATM_Straddle_Black", 0.0),
            (
                "CapletFloorlet_USD_SOFR_3M_1Y_Relative_0.0025_Straddle_Black",
                0.0025,
            ),
        ] {
            for policy in [ExtrapolationPolicy::Reject, ExtrapolationPolicy::Flat] {
                let elements = build(&[(quote, 0.20)], policy)?;
                let surface = elements[&MarketIndex::SOFR].surface();
                let quoted = surface.volatility_from_period(expiry, key)?;
                assert!((quoted.value() - 0.20).abs() < 1e-12, "{quote}");

                let outside = surface.volatility_from_period(later, 0.04);
                match policy {
                    ExtrapolationPolicy::Reject => assert!(outside.is_err(), "{quote}"),
                    ExtrapolationPolicy::Flat => {
                        assert!((outside?.value() - 0.20).abs() < 1e-12, "{quote}");
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn caplet_surface_rejects_cross_tenor_interpolation_in_either_order() -> crate::TestResult {
        let three_month = (
            "CapletFloorlet_USD_SOFR_3M_1Y_Absolute_0.035_Straddle_Black",
            0.20,
        );
        let six_month = (
            "CapletFloorlet_USD_SOFR_6M_1Y_Absolute_0.045_Straddle_Black",
            0.30,
        );
        for nodes in [[three_month, six_month], [six_month, three_month]] {
            let error = build(&nodes, ExtrapolationPolicy::Reject)
                .err()
                .ok_or("expected an error")?;
            assert!(error.to_string().contains("index tenor"));
        }
        let later_expiry = (
            "CapletFloorlet_USD_SOFR_3M_2Y_Absolute_0.035_Straddle_Black",
            0.22,
        );
        let surface = build(&[three_month, later_expiry], ExtrapolationPolicy::Reject)?;
        let value = surface[&MarketIndex::SOFR]
            .surface()
            .volatility_from_period(Period::new(1, TimeUnit::Years), 0.035)?;
        assert!((value.value() - 0.20).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn builder_rejects_empty_invalid_and_aliased_nodes() -> crate::TestResult {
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
                    .ok_or("aliased coordinates must fail")?;
                assert!(error.to_string().contains("Duplicate"));
            }
        }
        Ok(())
    }
}
