//! Collects the quotes of a SABR volatility market into nodes.
//!
//! Each node of a SABR market is described by three quotes:
//!
//! - an ATM volatility, which is an ordinary option quote with an `ATM` strike
//!   (`Swaption_..._ATM_Normal`, `CapletFloorlet_..._ATM_Straddle_Normal`,
//!   `FxCall_EURUSD_1Y_ATM`);
//! - a `SabrRho_...` quote for `ρ`;
//! - a `SabrNu_...` quote for `ν`.
//!
//! Surface nodes are identified by option expiry and cube nodes by option
//! expiry and underlying tenor. Equivalent periods, such as `1Y` and `12M`,
//! identify the same node.

use std::collections::BTreeMap;

use crate::{
    ad::Recorded,
    indices::marketindex::MarketIndex,
    quotes::{
        quote::{Level, QuoteInstrument, SabrParameter},
        quoteselector::QuoteSelector,
    },
    time::period::Period,
    utils::errors::{QSError, Result},
    volatility::{
        sabrnode::SabrNode,
        volatilityindexing::{F64Key, Strike, VolatilityType},
    },
};

/// One complete SABR node with the identifiers of its three quotes.
pub struct SabrNodeQuotes {
    expiry: Period,
    tenor: Option<Period>,
    node: SabrNode<Recorded>,
    labels: [String; 3],
}

impl SabrNodeQuotes {
    /// Returns the option expiry of the node.
    #[must_use]
    pub const fn expiry(&self) -> Period {
        self.expiry
    }

    /// Returns the underlying tenor of a cube node; `None` for surfaces.
    #[must_use]
    pub const fn tenor(&self) -> Option<Period> {
        self.tenor
    }

    /// Returns the quoted node inputs.
    #[must_use]
    pub const fn node(&self) -> SabrNode<Recorded> {
        self.node
    }

    /// Returns the quote identifiers in pillar order: ATM volatility, `ρ`, `ν`.
    #[must_use]
    pub const fn labels(&self) -> &[String; 3] {
        &self.labels
    }
}

/// Quotes of one node as they are found; every slot must be filled.
#[derive(Default)]
struct PartialNode {
    expiry: Option<Period>,
    tenor: Option<Period>,
    slots: [Option<(String, f64)>; 3],
}

/// Reads and groups the configured quotes of a SABR surface or cube.
///
/// `with_tenor` selects cube nodes (expiry and tenor) instead of surface
/// nodes (expiry). Nodes are returned in increasing expiry, then tenor.
///
/// # Errors
/// Returns an error when a quote is missing, belongs to another market index,
/// is neither an ATM volatility nor a SABR parameter quote, has a volatility
/// type different from the market's, lacks node coordinates, duplicates a
/// node input, or leaves a node incomplete. Values must be finite, ATM
/// volatilities positive, `|ρ| < 1` and `ν ≥ 0`.
pub fn collect_sabr_nodes(
    quotes: &[String],
    selector: &impl QuoteSelector,
    level: Level,
    market_index: &MarketIndex,
    volatility_type: &VolatilityType,
    with_tenor: bool,
) -> Result<Vec<SabrNodeQuotes>> {
    if quotes.is_empty() {
        return Err(QSError::InvalidValueErr(format!(
            "SABR volatility market for {market_index} requires at least one node"
        )));
    }
    let mut partial: BTreeMap<(F64Key, F64Key), PartialNode> = BTreeMap::new();
    for identifier in quotes {
        let quote = selector
            .select(identifier)
            .ok_or_else(|| QSError::NotFoundErr(format!("Quote not found: {identifier}")))?;
        let value = quote.levels().value(level).map_err(|error| {
            error.context(format!("reading {level:?} SABR quote '{identifier}'"))
        })?;
        let details = quote.details();
        if details.market_index() != Some(market_index) {
            return Err(QSError::InvalidValueErr(format!(
                "Quote {identifier} belongs to {:?}, expected SABR market index {market_index}",
                details.market_index()
            )));
        }
        let slot = node_slot(
            identifier,
            *details.instrument(),
            details.sabr_parameter(),
            details.strike(),
        )?;
        if let Some(quoted_type) = details.vol_type() {
            if quoted_type != volatility_type {
                return Err(QSError::InvalidValueErr(format!(
                    "Quote {identifier} is a {quoted_type:?} volatility, but the SABR market uses {volatility_type:?}"
                )));
            }
        }
        validate_value(identifier, slot, value)?;

        let expiry = details.option_expiry().ok_or_else(|| {
            QSError::InvalidValueErr(format!("Quote {identifier} missing option_expiry"))
        })?;
        let tenor = if with_tenor {
            Some(details.tenor().ok_or_else(|| {
                QSError::InvalidValueErr(format!("Quote {identifier} missing tenor"))
            })?)
        } else {
            None
        };
        let expiry_years = expiry.period_in_year();
        let tenor_years = tenor.map_or(0.0, |tenor| tenor.period_in_year());
        if expiry_years <= 0.0 || (with_tenor && tenor_years <= 0.0) {
            return Err(QSError::InvalidValueErr(format!(
                "Invalid SABR node {identifier}: require positive periods"
            )));
        }
        let entry = partial
            .entry((F64Key::new(expiry_years), F64Key::new(tenor_years)))
            .or_default();
        entry.expiry.get_or_insert(expiry);
        if let Some(tenor) = tenor {
            entry.tenor.get_or_insert(tenor);
        }
        if entry.slots[slot]
            .replace((identifier.clone(), value))
            .is_some()
        {
            return Err(QSError::InvalidValueErr(format!(
                "Duplicate SABR {} quote for the node of {identifier}",
                SLOT_NAMES[slot]
            )));
        }
    }

    let mut nodes = Vec::with_capacity(partial.len());
    for node in partial.into_values() {
        let expiry = node
            .expiry
            .ok_or_else(|| QSError::UnexpectedErr("SABR node without expiry".into()))?;
        if let Some(slot) = node.slots.iter().position(Option::is_none) {
            return Err(QSError::InvalidValueErr(format!(
                "SABR node at expiry {expiry}{} on {market_index} lacks its {} quote",
                node.tenor
                    .map_or_else(String::new, |tenor| format!(" and tenor {tenor}")),
                SLOT_NAMES[slot]
            )));
        }
        let [Some((atm_label, atm)), Some((rho_label, rho)), Some((nu_label, nu))] = node.slots
        else {
            return Err(QSError::UnexpectedErr(
                "SABR node must have three inputs".into(),
            ));
        };
        nodes.push(SabrNodeQuotes {
            expiry,
            tenor: node.tenor,
            node: SabrNode::new(Recorded::from(atm), Recorded::from(rho), Recorded::from(nu)),
            labels: [atm_label, rho_label, nu_label],
        });
    }
    Ok(nodes)
}

/// Slot index of the ATM volatility, `ρ` and `ν` quotes.
const ATM_SLOT: usize = 0;
const RHO_SLOT: usize = 1;
const NU_SLOT: usize = 2;
/// Human-readable slot names used in error messages.
const SLOT_NAMES: [&str; 3] = ["ATM volatility", "rho", "nu"];

/// Classifies a quote as the ATM volatility, `ρ` or `ν` input of its node.
fn node_slot(
    identifier: &str,
    instrument: QuoteInstrument,
    parameter: Option<SabrParameter>,
    strike: Option<Strike>,
) -> Result<usize> {
    match (instrument, parameter, strike) {
        (QuoteInstrument::SabrParameter, Some(SabrParameter::Rho), _) => Ok(RHO_SLOT),
        (QuoteInstrument::SabrParameter, Some(SabrParameter::Nu), _) => Ok(NU_SLOT),
        (
            QuoteInstrument::EuropeanSwaption
            | QuoteInstrument::CapletFloorlet
            | QuoteInstrument::FxCall
            | QuoteInstrument::FxPut
            | QuoteInstrument::EquityCall
            | QuoteInstrument::EquityPut,
            _,
            Some(Strike::Atm),
        ) => Ok(ATM_SLOT),
        _ => Err(QSError::InvalidValueErr(format!(
            "SABR volatility markets accept ATM option volatilities and SabrRho/SabrNu quotes; {identifier} is neither"
        ))),
    }
}

/// Checks the domain of one node input.
fn validate_value(identifier: &str, slot: usize, value: f64) -> Result<()> {
    let valid = value.is_finite()
        && match slot {
            ATM_SLOT => value > 0.0,
            RHO_SLOT => value.abs() < 1.0,
            _ => value >= 0.0,
        };
    if valid {
        return Ok(());
    }
    Err(QSError::InvalidValueErr(format!(
        "Invalid SABR {} {value} in quote {identifier}",
        SLOT_NAMES[slot]
    )))
}

#[cfg(test)]
mod tests {
    use crate::{
        indices::marketindex::MarketIndex,
        quotes::{
            quote::{Level, Quote, QuoteLevels},
            quotestore::QuoteStore,
        },
        time::date::Date,
        utils::errors::Result,
        volatility::volatilityindexing::VolatilityType,
    };

    use super::collect_sabr_nodes;

    fn collect(quotes: &[(&str, f64)], with_tenor: bool) -> Result<Vec<super::SabrNodeQuotes>> {
        let mut store = QuoteStore::new(Date::new(2025, 1, 2));
        for &(identifier, value) in quotes {
            store.add_quote(Quote::new(
                identifier.parse()?,
                QuoteLevels::with_mid(value),
            ));
        }
        let identifiers: Vec<String> = quotes.iter().map(|(id, _)| (*id).to_string()).collect();
        collect_sabr_nodes(
            &identifiers,
            &store,
            Level::Mid,
            &MarketIndex::SOFR,
            &VolatilityType::Normal,
            with_tenor,
        )
    }

    #[test]
    fn groups_cube_quotes_by_expiry_and_tenor() -> Result<()> {
        let nodes = collect(
            &[
                ("SabrNu_Swaption_USD_SOFR_2Y_5Y", 0.3),
                ("Swaption_USD_SOFR_1Y_5Y_ATM_Normal", 0.009),
                ("SabrRho_Swaption_USD_SOFR_12M_5Y", -0.2),
                ("SabrNu_Swaption_USD_SOFR_1Y_5Y", 0.4),
                ("Swaption_USD_SOFR_2Y_5Y_ATM_Normal", 0.0095),
                ("SabrRho_Swaption_USD_SOFR_2Y_5Y", -0.1),
            ],
            true,
        )?;
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].labels()[1], "SabrRho_Swaption_USD_SOFR_12M_5Y");
        assert!((nodes[0].node().atm_volatility().value() - 0.009).abs() < 1e-15);
        assert!((nodes[1].node().nu().value() - 0.3).abs() < 1e-15);
        Ok(())
    }

    #[test]
    fn rejects_incomplete_duplicate_and_foreign_quotes() {
        let incomplete = collect(
            &[
                ("Swaption_USD_SOFR_1Y_5Y_ATM_Normal", 0.009),
                ("SabrRho_Swaption_USD_SOFR_1Y_5Y", -0.2),
            ],
            true,
        );
        assert!(incomplete
            .err()
            .is_some_and(|error| error.to_string().contains("nu")));
        assert!(collect(
            &[
                ("Swaption_USD_SOFR_1Y_5Y_ATM_Normal", 0.009),
                ("Swaption_USD_SOFR_12M_5Y_ATM_Normal", 0.009),
            ],
            true
        )
        .is_err());
        assert!(collect(
            &[("Swaption_USD_SOFR_1Y_5Y_Absolute_0.03_Normal", 0.009)],
            true
        )
        .is_err());
        assert!(collect(&[("Swaption_USD_SOFR_1Y_5Y_ATM_Black", 0.2)], true).is_err());
        assert!(collect(&[("SabrRho_Swaption_USD_SOFR_1Y_5Y", 1.0)], true).is_err());
        assert!(collect(&[("SabrNu_Swaption_USD_SOFR_1Y_5Y", -0.1)], true).is_err());
        assert!(collect(&[("SabrNu_Swaption_EUR_ESTR_1Y_5Y", 0.1)], true).is_err());
    }
}
