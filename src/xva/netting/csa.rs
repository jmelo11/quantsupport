//! Collateral and funding terms for each netting agreement.
//!
//! The [Credit Support Annex (CSA) terms](crate::xva::netting::csa::CSATerms) specify
//! the collateral currency, remuneration index and margin rules. The same
//! JSON configuration holds the credit and funding assumptions for CVA and FVA.

use serde::{Deserialize, Serialize};

use crate::{
    ad::scalar::Scalar,
    core::collateral::SingleCurveCSADiscountPolicy,
    currencies::currency::Currency,
    indices::marketindex::MarketIndex,
    rates::yieldtermstructure::zeroratetermstructure::ZeroRateTermStructure,
    utils::errors::{QSError, Result},
};

/// Collateral, credit and funding terms for one bilateral netting agreement.
///
/// The Credit Support Annex (CSA) sets the collateral currency and remuneration
/// index used for discounting. When variation margin is enabled, the engine
/// applies the agreed thresholds and minimum transfer amount to each simulated
/// path before calculating credit and funding valuation adjustments (CVA and FVA).
///
/// In this USD agreement, each party may leave USD 100,000 unsecured. A change
/// of USD 10,000 or more in the required collateral balance triggers a transfer.
/// The flat annual credit and funding spreads are 100 and 50 basis points.
///
/// ```
/// use quantsupport::prelude::*;
///
/// let terms = CSATerms::new(MarketIndex::SOFR, Currency::USD, 0.01, 0.4)
///     .with_funding_spread(0.005)
///     .with_variation_margin(true)
///     .with_margin_amounts(100_000.0, 100_000.0, 10_000.0);
/// terms.validate()?;
/// # Ok::<(), QSError>(())
/// ```
///
/// The same terms can be loaded from JSON.
///
/// ```json
/// {
///     "collateral_index": "SOFR",
///     "collateral_currency": "USD",
///     "credit_spread": 0.01,
///     "recovery": 0.4,
///     "funding_spread": 0.005,
///     "variation_margin": true,
///     "counterparty_threshold": 100000,
///     "own_threshold": 100000,
///     "minimum_transfer_amount": 10000
/// }
/// ```
///
/// Set `credit_index` to use a calibrated survival curve. For funding, use
/// `funding_index` for the forward spread of a funding curve over the system
/// curve. An optional `funding_spread_curve` supplies the full dated spread
/// by itself or adds a premium to that forward spread when both are supplied.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CSATerms {
    collateral_index: MarketIndex,
    collateral_currency: Currency,
    #[serde(default)]
    variation_margin: bool,
    #[serde(default)]
    counterparty_threshold: f64,
    #[serde(default)]
    own_threshold: f64,
    #[serde(default)]
    minimum_transfer_amount: f64,
    credit_spread: f64,
    recovery: f64,
    #[serde(default)]
    funding_spread: f64,
    #[serde(default)]
    funding_spread_curve: Option<ZeroRateTermStructure>,
    #[serde(default)]
    funding_index: Option<MarketIndex>,
    #[serde(default)]
    credit_index: Option<MarketIndex>,
}

impl CSATerms {
    /// Sets the collateral remuneration index and currency, the annual decimal
    /// credit spread and the fraction recovered on counterparty default.
    /// Variation margin is disabled and the funding spread is zero by default.
    #[must_use]
    pub const fn new(
        collateral_index: MarketIndex,
        collateral_currency: Currency,
        credit_spread: f64,
        recovery: f64,
    ) -> Self {
        Self {
            collateral_index,
            collateral_currency,
            variation_margin: false,
            counterparty_threshold: 0.0,
            own_threshold: 0.0,
            minimum_transfer_amount: 0.0,
            credit_spread,
            recovery,
            funding_spread: 0.0,
            funding_spread_curve: None,
            funding_index: None,
            credit_index: None,
        }
    }

    /// Enables or disables margin calls on every simulation date, keeping the agreed amounts.
    #[must_use]
    pub const fn with_variation_margin(mut self, enabled: bool) -> Self {
        self.variation_margin = enabled;
        self
    }

    /// Sets both unsecured thresholds and the minimum transfer in collateral currency.
    /// All three amounts must be finite and non-negative, even when calls are disabled.
    #[must_use]
    pub const fn with_margin_amounts(
        mut self,
        counterparty_threshold: f64,
        own_threshold: f64,
        minimum_transfer_amount: f64,
    ) -> Self {
        self.counterparty_threshold = counterparty_threshold;
        self.own_threshold = own_threshold;
        self.minimum_transfer_amount = minimum_transfer_amount;
        self
    }

    /// Selects the counterparty survival curve for CVA and credit sensitivities.
    #[must_use]
    pub fn with_credit_index(mut self, index: MarketIndex) -> Self {
        self.credit_index = Some(index);
        self
    }

    /// Sets the annual decimal funding spread used when no funding curves are specified.
    #[must_use]
    pub const fn with_funding_spread(mut self, spread: f64) -> Self {
        self.funding_spread = spread;
        self
    }

    /// Selects the funding curve whose forward rates are compared with the system curve.
    #[must_use]
    pub fn with_funding_index(mut self, index: MarketIndex) -> Self {
        self.funding_index = Some(index);
        self
    }

    /// Sets annual decimal spreads by date. With a funding index, these spreads
    /// are added to the funding curve's forward spreads over the system curve.
    #[must_use]
    pub fn with_funding_spread_curve(mut self, curve: ZeroRateTermStructure) -> Self {
        self.funding_spread_curve = Some(curve);
        self
    }

    /// Interest rate index that remunerates posted collateral.
    #[must_use]
    pub const fn collateral_index(&self) -> &MarketIndex {
        &self.collateral_index
    }

    /// Currency in which collateral balances and margin calls are measured.
    #[must_use]
    pub const fn collateral_currency(&self) -> Currency {
        self.collateral_currency
    }

    /// Whether the parties exchange variation margin on simulation dates.
    #[must_use]
    pub const fn variation_margin(&self) -> bool {
        self.variation_margin
    }

    /// Positive exposure allowed before the counterparty posts collateral.
    #[must_use]
    pub const fn counterparty_threshold(&self) -> f64 {
        self.counterparty_threshold
    }

    /// Absolute negative exposure allowed before we post collateral.
    #[must_use]
    pub const fn own_threshold(&self) -> f64 {
        self.own_threshold
    }

    /// A transfer occurs when the absolute balance change reaches this amount.
    #[must_use]
    pub const fn minimum_transfer_amount(&self) -> f64 {
        self.minimum_transfer_amount
    }

    /// Annual decimal credit spread used without a survival curve. The flat
    /// default intensity is `credit_spread / (1 - recovery)`.
    #[must_use]
    pub const fn credit_spread(&self) -> f64 {
        self.credit_spread
    }

    /// Fraction of exposure recovered upon counterparty default.
    #[must_use]
    pub const fn recovery(&self) -> f64 {
        self.recovery
    }

    /// Counterparty survival curve used for CVA, when configured.
    #[must_use]
    pub const fn credit_index(&self) -> Option<&MarketIndex> {
        self.credit_index.as_ref()
    }

    /// Annual decimal spread used for FVA when no funding curves are configured.
    #[must_use]
    pub const fn funding_spread(&self) -> f64 {
        self.funding_spread
    }

    /// Funding curve used to calculate forward spreads over the system curve.
    #[must_use]
    pub const fn funding_index(&self) -> Option<&MarketIndex> {
        self.funding_index.as_ref()
    }

    /// Dated funding spreads, measured over the funding index if one is selected.
    #[must_use]
    pub const fn funding_spread_curve(&self) -> Option<&ZeroRateTermStructure> {
        self.funding_spread_curve.as_ref()
    }

    /// Opens a zero-balance account for one simulated path when margin calls are enabled.
    ///
    /// # Errors
    /// Returns an error if an enabled agreement has invalid margin amounts.
    pub fn margin_account<T: Scalar>(&self) -> Result<Option<VariationMarginAccount<T>>> {
        if !self.variation_margin {
            return Ok(None);
        }
        let account = VariationMarginAccount::new(
            self.counterparty_threshold,
            self.own_threshold,
            self.minimum_transfer_amount,
        )?;
        Ok(Some(account))
    }

    /// Validates that variation-margin amounts are finite and non-negative,
    /// including when variation margin is disabled.
    ///
    /// # Errors
    /// Returns an error for negative or non-finite thresholds or MTA.
    pub fn validate(&self) -> Result<()> {
        validate_margin_parameters(
            self.counterparty_threshold,
            self.own_threshold,
            self.minimum_transfer_amount,
        )
    }

    /// Builds the discount policy implied by the collateral terms.
    #[must_use]
    pub fn discount_policy(&self) -> SingleCurveCSADiscountPolicy {
        SingleCurveCSADiscountPolicy::new(self.collateral_index.clone(), self.collateral_currency)
    }
}

/// Signed variation margin for one path and netting set, in collateral currency.
///
/// A positive balance is collateral received from the counterparty. A negative
/// balance is collateral posted to the counterparty. Each call accrues the
/// previous balance before applying the bilateral transfer rules.
pub struct VariationMarginAccount<T: Scalar> {
    balance: T,
    counterparty_threshold: f64,
    own_threshold: f64,
    minimum_transfer_amount: f64,
}

impl<T: Scalar> VariationMarginAccount<T> {
    /// Creates a variation-margin account with an initially zero collateral balance.
    ///
    /// # Errors
    /// Returns an error for negative or non-finite thresholds or transfer amounts.
    pub fn new(
        counterparty_threshold: f64,
        own_threshold: f64,
        minimum_transfer_amount: f64,
    ) -> Result<Self> {
        validate_margin_parameters(
            counterparty_threshold,
            own_threshold,
            minimum_transfer_amount,
        )?;
        Ok(Self {
            balance: T::zero(),
            counterparty_threshold,
            own_threshold,
            minimum_transfer_amount,
        })
    }

    /// Accrues the previous balance by the gross interest factor and settles the call.
    ///
    /// Both the input exposure and the returned unsecured exposure are in
    /// collateral currency. A positive exposure is a receivable. A transfer
    /// equal to the minimum transfer amount settles in full.
    pub fn exposure_after_call(&mut self, exposure: T, accrual_factor: T) -> T {
        self.balance = self.balance.mul_val(accrual_factor);
        let positive = T::scalar(self.counterparty_threshold);
        let negative = T::scalar(-self.own_threshold);
        let target = exposure.select_greater(
            positive,
            exposure.sub_val(positive),
            negative.select_greater(exposure, exposure.sub_val(negative), T::zero()),
        );
        let transfer = target.sub_val(self.balance);
        self.balance = T::scalar(self.minimum_transfer_amount).select_greater(
            transfer.abs(),
            self.balance,
            target,
        );
        exposure.sub_val(self.balance)
    }
}

/// Rejects nonfinite or negative collateral thresholds and minimum transfer amounts.
fn validate_margin_parameters(
    counterparty_threshold: f64,
    own_threshold: f64,
    minimum_transfer_amount: f64,
) -> Result<()> {
    for (name, value) in [
        ("counterparty_threshold", counterparty_threshold),
        ("own_threshold", own_threshold),
        ("minimum_transfer_amount", minimum_transfer_amount),
    ] {
        if !value.is_finite() || value < 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "CSA {name} must be finite and non-negative"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::{CSATerms, VariationMarginAccount};
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
            scalar::Scalar,
        },
        currencies::currency::Currency,
        indices::marketindex::MarketIndex,
        math::interpolation::interpolator::Interpolator,
        rates::{
            interestrate::RateDefinition,
            yieldtermstructure::zeroratetermstructure::ZeroRateTermStructure,
        },
        time::date::Date,
        utils::errors::{QSError, Result},
    };

    #[test]
    fn agreement_preserves_margin_and_curve_choices_in_json(
    ) -> std::result::Result<(), Box<dyn Error>> {
        let reference = Date::new(2026, 9, 7);
        let spreads = ZeroRateTermStructure::new(
            reference,
            vec![reference, Date::new(2030, 9, 7)],
            vec![0.004, 0.006],
            RateDefinition::default(),
            Interpolator::Linear,
            true,
        )?;
        let credit = MarketIndex::Credit("CORPORATE-A".into());
        let terms = CSATerms::new(MarketIndex::SOFR, Currency::USD, 0.01, 0.4)
            .with_credit_index(credit)
            .with_funding_index(MarketIndex::TermSOFR3m)
            .with_funding_spread_curve(spreads)
            .with_margin_amounts(10.0, 20.0, 5.0);
        assert!(terms.margin_account::<f64>()?.is_none());
        let json = serde_json::to_value(terms.with_variation_margin(true))?;
        assert_eq!(json["credit_index"]["Credit"], "CORPORATE-A");
        assert_eq!(json["funding_index"], "TermSOFR3m");
        assert_eq!(json["funding_spread_curve"]["rates"][1], 0.006);
        let agreement: CSATerms = serde_json::from_value(json)?;
        assert_eq!(agreement.discount_policy().base_currency(), Currency::USD);
        let mut margin = agreement
            .margin_account::<f64>()?
            .ok_or("missing margin account")?;
        assert_eq!(margin.exposure_after_call(14.0, 1.0), 14.0);
        assert_eq!(margin.exposure_after_call(15.0, 1.0), 10.0);
        assert_eq!(margin.exposure_after_call(-25.0, 1.0), -20.0);
        Ok(())
    }

    #[test]
    fn variation_margin_thresholds_and_transfer_changes() -> Result<()> {
        let mut account = VariationMarginAccount::<f64>::new(10.0, 20.0, 5.0)?;
        assert_eq!(account.exposure_after_call(14.0, 1.0), 14.0);
        assert_eq!(account.exposure_after_call(15.0, 1.0), 10.0);
        assert_eq!(account.exposure_after_call(18.0, 1.0), 13.0);
        assert_eq!(account.exposure_after_call(20.0, 1.0), 10.0);
        assert_eq!(account.exposure_after_call(-100.0, 1.0), -20.0);
        assert_eq!(account.exposure_after_call(0.0, 1.0), 0.0);
        Ok(())
    }

    #[test]
    fn variation_margin_accrues_retained_balance() -> Result<()> {
        let mut account = VariationMarginAccount::<f64>::new(10.0, 20.0, 5.0)?;
        assert_eq!(account.exposure_after_call(100.0, 1.0), 10.0);
        assert!((account.exposure_after_call(103.0, 1.01) - 12.1).abs() < 1e-12);
        assert_eq!(account.exposure_after_call(110.0, 1.0), 10.0);
        Ok(())
    }

    #[test]
    fn variation_margin_rejects_invalid_parameters() {
        for invalid in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(VariationMarginAccount::<f64>::new(invalid, 0.0, 0.0).is_err());
            assert!(VariationMarginAccount::<f64>::new(0.0, invalid, 0.0).is_err());
            assert!(VariationMarginAccount::<f64>::new(0.0, 0.0, invalid).is_err());
        }
    }

    #[test]
    fn legacy_serde_disables_variation_margin() -> Result<()> {
        let terms: CSATerms = serde_json::from_str(
            r#"{"collateral_index":"SOFR","collateral_currency":"USD","credit_spread":0.01,"recovery":0.4}"#,
        )
        .map_err(|error| QSError::InvalidValueErr(error.to_string()))?;
        assert!(!terms.variation_margin());
        assert_eq!(terms.counterparty_threshold(), 0.0);
        assert_eq!(terms.own_threshold(), 0.0);
        assert_eq!(terms.minimum_transfer_amount(), 0.0);
        terms.validate()
    }

    #[test]
    fn retained_margin_sensitivities_include_accrual_and_both_exposures() -> Result<()> {
        let exposure_after_accrual = |discount: f64| -> Result<f64> {
            let mut account = VariationMarginAccount::<f64>::new(10.0, 20.0, 5.0)?;
            account.exposure_after_call(100.0, 1.0);
            Ok(account.exposure_after_call(103.0, 1.0 / discount))
        };

        // The second call falls below the transfer minimum. The previous
        // balance of 90 remains on account, with or without interest.
        for discount_factor in [1.0, 0.99] {
            let _scope = RecordingScope::new();
            Recording::start();
            let first = Recorded::new(100.0);
            let second = Recorded::new(103.0);
            let discount = Recorded::new(discount_factor);
            let mut account = VariationMarginAccount::new(10.0, 20.0, 5.0)?;
            let capped = account.exposure_after_call(first, Recorded::one());
            assert_eq!(capped.value(), 10.0);
            let residual = account.exposure_after_call(second, Recorded::one().div_val(discount));
            assert!((residual.value() - (103.0 - 90.0 / discount_factor)).abs() < 1e-12);
            residual.differentiate()?;
            assert!((first.derivative()?.value() + 1.0 / discount_factor).abs() < 1e-12);
            assert_eq!(second.derivative()?.value(), 1.0);
            let bump = 1e-6;
            let central = (exposure_after_accrual(discount_factor + bump)?
                - exposure_after_accrual(discount_factor - bump)?)
                / (2.0 * bump);
            assert!((discount.derivative()?.value() - central).abs() < 1e-7);
        }
        Ok(())
    }
}
