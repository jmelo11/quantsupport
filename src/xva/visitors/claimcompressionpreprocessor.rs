//! Claim compression preprocessor.
//!
//! [`ClaimCompressionPreprocessor`](crate::xva::visitors::claimcompressionpreprocessor::ClaimCompressionPreprocessor) merges claims with identical
//! characteristics into single combined claims, reducing the number
//! of evaluations in the Monte Carlo loop.
//!
//! Currently merges:
//! - **Deterministic** claims sharing `(payment_date, currency,
//!   foreign_currency)`: their effective amounts
//!   `notional × side.sign() × amount` are summed into one claim.
//!   The claim retains a shared contractual side. When opposing sides settle
//!   together, the claim takes the side of the net payment.

use std::collections::HashMap;

use crate::{
    core::trade::Side,
    currencies::currency::Currency,
    time::date::Date,
    xva::{claimevaluationstrategy::ClaimEvaluationStrategy, contigentclaim::ContingentClaim},
};

/// Compresses a set of claims by merging those with identical economic
/// characteristics.
pub struct ClaimCompressionPreprocessor;

impl ClaimCompressionPreprocessor {
    /// Compresses claims in-place, merging compatible deterministic
    /// cashflows.
    ///
    /// After compression the vector may be shorter. Global indices are
    /// **not** assigned here — that happens in the
    /// [`PreprocessorExecutor`](super::preprocessorexecutor::PreprocessorExecutor)
    /// visit pass that follows.
    /// Merged claims use trade id `"compressed"` and leg id zero, so original
    /// trade/leg attribution is lost. Use only where that attribution is unnecessary.
    pub fn compress(claims: &mut Vec<ContingentClaim>) {
        type Key = (Date, Currency, Option<Currency>);

        // Partition into deterministic (compressible) and others.
        let (deterministic, others): (Vec<_>, Vec<_>) = claims.drain(..).partition(|claim| {
            matches!(
                claim.evaluation_strategy(),
                ClaimEvaluationStrategy::Deterministic { .. }
            )
        });

        // Group deterministic claims by (payment_date, currency, foreign_currency).
        let mut groups: HashMap<Key, Vec<ContingentClaim>> = HashMap::new();

        for claim in deterministic {
            let key = (
                claim.payment_date(),
                claim.currency(),
                claim.foreign_currency(),
            );
            groups.entry(key).or_default().push(claim);
        }

        // Merge each group.
        for ((payment_date, currency, foreign_currency), group) in groups {
            if group.len() == 1 {
                // No merging needed — keep the original claim.
                claims.extend(group);
            } else {
                // Sum effective amounts: notional × side × amount.
                let mut effective = 0.0_f64;
                for c in &group {
                    if let ClaimEvaluationStrategy::Deterministic { amount } =
                        c.evaluation_strategy()
                    {
                        effective += c.notional() * c.side().sign() * amount;
                    }
                }

                // Keep the contractual side when all claims share one, even for
                // negative rates. Opposing sides settle on the side of the net payment.
                let side = group
                    .first()
                    .map(ContingentClaim::side)
                    .filter(|side| group.iter().all(|claim| claim.side() == *side))
                    .unwrap_or_else(|| Side::from_net_amount(effective));
                let merged = ContingentClaim::new(
                    "compressed".to_string(),
                    0,
                    payment_date,
                    None,
                    None,
                    None,
                    currency,
                    foreign_currency,
                    1.0,
                    side,
                    ClaimEvaluationStrategy::Deterministic {
                        amount: effective * side.sign(),
                    },
                    None,
                );
                claims.push(merged);
            }
        }

        // Append the non-deterministic claims unchanged.
        claims.extend(others);
    }
}

#[cfg(test)]
mod tests {
    use super::ClaimCompressionPreprocessor;
    use crate::{
        core::trade::Side,
        currencies::currency::Currency,
        time::date::Date,
        utils::errors::Result,
        xva::{
            claimevaluationstrategy::ClaimEvaluationStrategy,
            makecontigentclaim::MakeContingentClaim, visitors::marketmodel::SimulationResponse,
        },
    };

    #[test]
    fn compressed_claims_preserve_contractual_or_net_settlement_side() -> Result<()> {
        let payment = Date::new(2027, 1, 17);
        for (second_side, rate, expected_side, expected_value) in [
            (Side::PayShort, -0.5, Side::PayShort, 75.0),
            (Side::LongReceive, 0.5, Side::PayShort, -25.0),
        ] {
            let mut claims = Vec::new();
            for (side, notional) in [(Side::PayShort, 100.0), (second_side, 50.0)] {
                claims.push(
                    MakeContingentClaim::default()
                        .with_trade_id("test".into())
                        .with_leg_id(0)
                        .with_payment_date(payment)
                        .with_currency(Currency::USD)
                        .with_notional(notional)
                        .with_side(side)
                        .with_evaluation_strategy(ClaimEvaluationStrategy::Deterministic {
                            amount: rate,
                        })
                        .build()?,
                );
            }
            ClaimCompressionPreprocessor::compress(&mut claims);
            assert_eq!(claims.len(), 1);
            assert_eq!(claims[0].side(), expected_side);
            assert_eq!(
                claims[0].evaluate(&SimulationResponse::<f64>::new())?,
                expected_value
            );
        }
        Ok(())
    }
}
