//! Shared market objects and the order in which their pillars enter a recording.

use std::{cell::RefCell, collections::HashMap};

use crate::{
    ad::Recorded,
    core::{
        marketdatahandling::constructedelementstore::ConstructedElementStore, pillars::Pillars,
    },
    indices::marketindex::MarketIndex,
    utils::errors::{QSError, Result},
};

/// Provides the curve elements stored in a pricing context.
pub mod curveelement;
/// Provides the Monte Carlo simulation elements stored in a pricing context.
pub mod montecarlosimulationelement;
/// Provides the volatility-cube elements stored in a pricing context.
pub mod volatilitycubelement;
/// Provides the volatility-surface elements stored in a pricing context.
pub mod volatilitysurfaceelement;

/// Keeps the underlying mutable market private to the elements that own it.
trait PillarSource {
    fn pillar_source(&self) -> (&MarketIndex, &'static str, &RefCell<dyn Pillars<Recorded>>);
}

fn register_in_order(elements: &HashMap<MarketIndex, impl PillarSource>) -> Result<()> {
    let mut ordered: Vec<_> = elements.iter().collect();
    ordered.sort_by_cached_key(|(index, _)| index.to_string());
    for (_, element) in ordered {
        let (index, kind, market) = element.pillar_source();
        let mut inputs = market.try_borrow_mut().map_err(|_| {
            QSError::EvaluationErr(format!(
                "Cannot register {kind} pillars for {index} while the market is borrowed. Release the guard before pricing."
            ))
        })?;
        inputs.register_pillars();
    }
    Ok(())
}

impl ConstructedElementStore {
    /// Registers discount, dividend and credit curves followed by volatility surfaces.
    /// Each group is sorted by market index to keep input positions stable across recordings.
    ///
    /// # Errors
    /// Returns an evaluation error if a curve or surface is still borrowed through any handle.
    pub fn register_pillars(&self) -> Result<()> {
        register_in_order(self.discount_curves())?;
        register_in_order(self.dividend_curves())?;
        register_in_order(self.credit_curves())?;
        register_in_order(self.volatility_surfaces())
    }
}
