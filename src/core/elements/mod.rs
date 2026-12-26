/// Provides the curve elements stored in a pricing context.
pub mod curveelement;
/// Provides the Monte Carlo simulation elements stored in a pricing context.
pub mod montecarlosimulationelement;
/// Provides the volatility-cube elements stored in a pricing context.
pub mod volatilitycubelement;
/// Provides the volatility-surface elements stored in a pricing context.
pub mod volatilitysurfaceelement;

use crate::{
    ad::Recorded,
    core::{marketdatahandling::constructedelementstore::SharedElement, pillars::Pillars},
    indices::marketindex::MarketIndex,
    utils::errors::{QSError, Result},
};

fn register_shared_pillars<T: Pillars<Recorded> + ?Sized>(
    market: &SharedElement<T>,
    index: &MarketIndex,
    kind: &str,
) -> Result<()> {
    let mut inputs = market.try_borrow_mut().map_err(|_| {
        QSError::EvaluationErr(format!(
            "Cannot register {kind} pillars for {index} while the market is borrowed. Release the guard before pricing."
        ))
    })?;
    inputs.register_pillars();
    Ok(())
}
