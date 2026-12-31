//! Combining deterministic cashflows before simulating exposure.
//!
//! The [claim preprocessor](crate::xva::processors::claimcompressionpreprocessor::ClaimCompressionPreprocessor) groups deterministic
//! claims by payment date, payment currency and foreign currency. It sums
//! `notional × side.sign() × amount` within each group so each path needs
//! only one valuation per group.

use std::collections::HashMap;

use crate::{
    core::trade::Side,
    currencies::currency::Currency,
    time::date::Date,
    xva::claims::{
        claimevaluationstrategy::ClaimEvaluationStrategy, contingentclaim::ContingentClaim,
    },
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
        /// Deterministic payments can be netted only on a common date and currency pair.
        type Key = (Date, Currency, Option<Currency>);

        // Partition into deterministic (compressible) and others.
        let (deterministic, others): (Vec<_>, Vec<_>) = claims.drain(..).partition(|claim| {
            matches!(
                claim.evaluation_strategy(),
                ClaimEvaluationStrategy::Deterministic { .. }
            )
        });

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

                // Create a single merged claim.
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
                    Side::LongReceive,
                    ClaimEvaluationStrategy::Deterministic { amount: effective },
                    None,
                );
                claims.push(merged);
            }
        }

        // Append the non-deterministic claims unchanged.
        claims.extend(others);
    }
}
