use crate::{
    core::{
        collateral::{DiscountPolicy, FixedIncomeDiscountPolicy, SingleCurveCSADiscountPolicy},
        instrument::AssetClass,
    },
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    instruments::cashflows::leg::Leg,
    utils::errors::{QSError, Result},
};

/// Discount-curve resolution policy used during the bootstrap.
pub struct BootstrapDiscountPolicy {
    fixed_income_discount_policy: FixedIncomeDiscountPolicy,
    csa_discount_policy: SingleCurveCSADiscountPolicy,
}

impl BootstrapDiscountPolicy {
    /// Creates a new bootstrap discount policy.
    ///
    /// `csa_index` and `csa_currency` describe the primary collateral curve.
    #[must_use]
    pub fn new(csa_index: MarketIndex, csa_currency: Currency) -> Self {
        Self::from_csa_policy(SingleCurveCSADiscountPolicy::new(csa_index, csa_currency))
    }

    /// Creates a bootstrap policy that discounts swap and FX legs with `policy`,
    /// including its per-currency collateral curves.
    #[must_use]
    pub fn from_csa_policy(policy: SingleCurveCSADiscountPolicy) -> Self {
        Self {
            fixed_income_discount_policy: FixedIncomeDiscountPolicy::new(true),
            csa_discount_policy: policy,
        }
    }

    /// Returns the primary CSA curve index.
    ///
    /// # Panics
    /// Panics if the underlying CSA discount policy contains no discount indices.
    #[allow(clippy::unwrap_used)]
    #[must_use]
    pub fn csa_index(&self) -> MarketIndex {
        self.csa_discount_policy
            .discount_indices()
            .first()
            .cloned()
            .unwrap()
    }

    /// Resolves the discount curve index for the given leg.
    ///
    /// # Errors
    /// Returns an error if the leg's asset class is unsupported or if the appropriate discount index
    /// cannot be resolved based on the leg's characteristics and the policy configuration.
    pub fn discount_index(&self, leg: &Leg<f64>) -> Result<MarketIndex> {
        match leg.asset_class() {
            AssetClass::FixedIncome => self.fixed_income_discount_policy.accept(leg),
            AssetClass::InterestRate | AssetClass::Fx => self.csa_discount_policy.accept(leg),
            _ => Err(QSError::InvalidValueErr(format!(
                "Unsupported asset class for discounting: {:?}",
                leg.asset_class()
            ))),
        }
    }

    /// Resolves the discount curve index for a given currency under the FX
    /// asset class, using the CSA policy and its per-currency collateral curves.
    ///
    /// # Errors
    /// Kept fallible for callers that propagate policy resolution failures.
    pub fn discount_index_for_currency(&self, currency: Currency) -> Result<MarketIndex> {
        Ok(self
            .csa_discount_policy
            .discount_index_for_currency(currency))
    }
}
