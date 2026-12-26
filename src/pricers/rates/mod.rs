/// Provides the Black model caplet pricer.
pub mod closedformblackcapletpricer;
/// Provides the Black model cap pricer.
pub mod closedformblackcappricer;
/// Provides the closed-form Hull-White caplet pricer.
pub mod closedformhullwhitecapletpricer;
/// Provides the closed-form Hull-White cap pricer.
pub mod closedformhullwhitecappricer;
/// Provides the closed-form Hull-White European swaption pricer.
pub mod closedformhullwhiteswaptionpricer;
/// Provides the pricer for rate futures quotes.
pub mod ratefuturespricer;

mod optionlet;

/// A bond ratio represents one plus the simple index rate times accrual.
/// Compound or continuous index quotes do not satisfy that payoff identity.
fn simple_index_definition(
    index: &crate::indices::marketindex::MarketIndex,
) -> crate::utils::errors::Result<crate::rates::interestrate::RateDefinition> {
    use crate::{rates::compounding::Compounding, utils::errors::QSError};
    let definition = index.rate_index_details()?.rate_definition();
    if definition.compounding() != Compounding::Simple {
        return Err(QSError::InvalidValueErr(format!(
            "Hull-White bond options require a simple interest index, received {index}"
        )));
    }
    Ok(definition)
}
