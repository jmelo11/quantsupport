//! Contractual positions grouped by their collateral and netting agreements.

use std::collections::{HashMap, HashSet};

use crate::{
    core::marketdatahandling::constructedelementrequest::ConstructedElementRequest,
    utils::errors::{QSError, Result},
    xva::{
        contigentclaim::ContingentClaim, csa::CsaTerms, makecontigentclaim::IntoContingentClaims,
        nettingset::NettingSet,
    },
};

/// A portfolio of uniquely identified positions under named netting agreements.
/// Each evaluation starts with the original claims before resolving market fixings.
pub struct NettingPortfolio {
    identifier: String,
    sets: HashMap<String, (CsaTerms, Vec<ContingentClaim>)>,
    trade_ids: HashSet<String>,
}

impl NettingPortfolio {
    /// Creates an empty portfolio with a reporting identifier.
    #[must_use]
    pub fn new(identifier: impl Into<String>) -> Self {
        Self {
            identifier: identifier.into(),
            sets: HashMap::new(),
            trade_ids: HashSet::new(),
        }
    }

    /// Registers the collateral, credit and funding terms of a netting agreement.
    ///
    /// # Errors
    /// Rejects invalid CSA terms and empty or duplicate agreement identifiers.
    pub fn add_netting_set(&mut self, id: &str, terms: CsaTerms) -> Result<()> {
        terms.validate()?;
        if id.trim().is_empty() || self.sets.contains_key(id) {
            return Err(QSError::InvalidValueErr(format!(
                "Empty or repeated netting set '{id}'"
            )));
        }
        self.sets.insert(id.to_owned(), (terms, Vec::new()));
        Ok(())
    }

    /// Adds a supported position with its own trade identifier to an agreement.
    ///
    /// # Errors
    /// Rejects an unknown agreement, empty or repeated trade IDs, or failed claim conversion.
    pub fn add_trade(
        &mut self,
        agreement: &str,
        trade_id: &str,
        trade: &(impl IntoContingentClaims + ?Sized),
    ) -> Result<()> {
        let (_, claims) = self
            .sets
            .get_mut(agreement)
            .ok_or_else(|| QSError::NotFoundErr(format!("Unknown netting set '{agreement}'")))?;
        if trade_id.trim().is_empty() || self.trade_ids.contains(trade_id) {
            return Err(QSError::InvalidValueErr(format!(
                "Empty or repeated trade ID '{trade_id}'"
            )));
        }
        let additions = trade.into_contingent_claims(trade_id)?;
        if additions.is_empty() {
            return Err(QSError::InvalidValueErr(format!(
                "Trade '{trade_id}' has no exposure claims"
            )));
        }
        claims.extend(additions);
        self.trade_ids.insert(trade_id.to_owned());
        Ok(())
    }

    /// Returns the portfolio identifier used in valuation results.
    #[must_use]
    pub fn identifier(&self) -> &str {
        &self.identifier
    }

    /// Returns the credit and funding curves selected by the portfolio's agreements.
    #[must_use]
    pub fn curve_requests(&self) -> Vec<ConstructedElementRequest> {
        let mut curves = Vec::new();
        for (terms, _) in self.sets.values() {
            if let Some(market_index) = &terms.credit_index {
                curves.push(ConstructedElementRequest::CreditCurve {
                    market_index: market_index.clone(),
                });
            }
            if let Some(market_index) = &terms.funding_index {
                curves.push(ConstructedElementRequest::DiscountCurve {
                    market_index: market_index.clone(),
                });
            }
        }
        curves
    }

    /// Builds independent working sets for one exposure calculation.
    ///
    /// # Errors
    /// Rejects a portfolio without positions.
    pub fn netting_sets(&self) -> Result<HashMap<String, NettingSet>> {
        if self.trade_ids.is_empty() {
            return Err(QSError::InvalidValueErr(
                "XVA requires at least one trade".into(),
            ));
        }
        Ok(self
            .sets
            .iter()
            .map(|(id, (terms, claims))| {
                (
                    id.clone(),
                    NettingSet::with_csa_terms(claims.clone(), terms.clone()),
                )
            })
            .collect())
    }
}
