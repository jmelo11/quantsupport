//! Accumulates completed trade valuations into portfolio totals for one evaluation date.

use std::collections::BTreeMap;

use crate::{
    core::{
        evaluation::{
            cashflowstable::CashflowsTable, evaluationresults::EvaluationResults,
            sensitivitymap::SensitivityMap,
        },
        request::Request,
    },
    math::compensatedsum::CompensatedSum,
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// Combines the results of trades priced individually in the same reporting currency.
///
/// Pass [`Self::requests`] to each pricer and add its completed result. If any trade
/// omits a measure, the portfolio omits that measure. Signed payments retain their
/// original currencies and follow the order in which the trades were added.
pub struct PortfolioAccumulator {
    requests: Vec<Request>,
    evaluation_date: Option<Date>,
    value: Option<CompensatedSum>,
    accrued_amount: Option<CompensatedSum>,
    sensitivities: Option<BTreeMap<String, CompensatedSum>>,
    cashflows: Option<CashflowsTable>,
}

impl PortfolioAccumulator {
    /// Selects value, accrued interest, sensitivities and cashflows in request order.
    ///
    /// # Errors
    /// Rejects reversed accrual dates or conflicting accrual or payment windows.
    pub fn new(requests: &[Request]) -> Result<Self> {
        let mut totals = Self {
            requests: Vec::new(),
            evaluation_date: None,
            value: None,
            accrued_amount: None,
            sensitivities: None,
            cashflows: None,
        };
        for &request in Request::distinct(requests) {
            match request {
                Request::Value => totals.value = Some(CompensatedSum::default()),
                Request::AccruedAmount(_, _) => {
                    totals.accrued_amount = Some(CompensatedSum::default());
                }
                Request::Sensitivities => totals.sensitivities = Some(BTreeMap::new()),
                Request::Cashflows(_) => totals.cashflows = Some(CashflowsTable::new()),
                _ => continue,
            }
            totals.requests.push(request);
        }
        Request::validate(&totals.requests)?;
        Ok(totals)
    }

    /// Returns each selected measure once, in order of first occurrence.
    #[must_use]
    pub fn requests(&self) -> &[Request] {
        &self.requests
    }

    /// Adds one trade's measures, combining raw derivatives with the same pillar label.
    ///
    /// # Errors
    /// Rejects inconsistent evaluation dates, mismatched sensitivity columns,
    /// nonfinite amounts and overflow. Discard the accumulator after an error
    /// because earlier measures may have been added.
    pub fn accumulate_trade_result(&mut self, result: &EvaluationResults) -> Result<()> {
        let date = result.evaluation_date();
        let expected = self.evaluation_date.get_or_insert(date);
        if *expected != date {
            return Err(QSError::InvalidValueErr(format!(
                "Trade {} was evaluated on {date}, expected {expected}",
                result.identifier()
            )));
        }
        for (total, amount) in [
            (&mut self.value, result.price()),
            (&mut self.accrued_amount, result.accrued_amount()),
        ] {
            if let (Some(sum), Some(value)) = (total.as_mut(), amount) {
                sum.add(value)?;
            } else {
                *total = None;
            }
        }
        if let (Some(totals), Some(risk)) = (&mut self.sensitivities, result.sensitivities()) {
            let labels = risk.instrument_keys();
            let exposures = risk.exposure();
            if labels.len() != exposures.len() {
                return Err(QSError::InvalidValueErr(format!(
                    "Trade {} has {} risk labels for {} exposures",
                    result.identifier(),
                    labels.len(),
                    exposures.len()
                )));
            }
            for (label, &exposure) in labels.iter().zip(exposures) {
                totals.entry(label.clone()).or_default().add(exposure)?;
            }
        } else {
            self.sensitivities = None;
        }
        if let (Some(report), Some(flows)) = (&mut self.cashflows, result.cashflows()) {
            report.append_report(flows)?;
        } else {
            self.cashflows = None;
        }
        Ok(())
    }

    /// Returns the completed portfolio measures with sensitivities in label order.
    ///
    /// # Errors
    /// Requires at least one result to establish the evaluation date.
    pub fn into_evaluation_results(self, identifier: String) -> Result<EvaluationResults> {
        let date = self.evaluation_date.ok_or_else(|| {
            QSError::ValueNotSetErr("A portfolio total requires a trade valuation".into())
        })?;
        let mut result = EvaluationResults::new(date, identifier);
        if let Some(value) = self.value {
            result = result.with_price(value.total());
        }
        if let Some(accrual) = self.accrued_amount {
            result = result.with_accrued_amount(accrual.total());
        }
        if let Some(risk) = self.sensitivities {
            let (labels, exposures): (Vec<_>, Vec<_>) = risk
                .into_iter()
                .map(|(label, sum)| (label, sum.total()))
                .unzip();
            result = result.with_sensitivities(
                SensitivityMap::default()
                    .with_instrument_keys(&labels)
                    .with_exposure(&exposures),
            );
        }
        if let Some(flows) = self.cashflows {
            result = result.with_cashflows(flows);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::PortfolioAccumulator;
    use crate::{
        core::{
            evaluation::{
                cashflowstable::{CashflowKind, CashflowsTable},
                evaluationresults::EvaluationResults,
                sensitivitymap::SensitivityMap,
            },
            request::Request,
        },
        currencies::currency::Currency,
        time::date::Date,
        utils::errors::{QSError, Result},
    };

    #[test]
    fn selects_distinct_additive_measures_before_checking_windows() -> Result<()> {
        let totals = PortfolioAccumulator::new(&[
            Request::Sensitivities,
            Request::FairRate(0),
            Request::Value,
            Request::FairRate(1),
            Request::Sensitivities,
        ])?;
        assert_eq!(totals.requests(), [Request::Sensitivities, Request::Value]);
        assert!(matches!(
            totals.into_evaluation_results("EMPTY".into()),
            Err(QSError::ValueNotSetErr(_))
        ));
        let start = Date::new(2026, 1, 1);
        let end = Date::new(2026, 4, 1);
        assert!(PortfolioAccumulator::new(&[Request::AccruedAmount(end, start)]).is_err());
        assert!(
            PortfolioAccumulator::new(&[Request::Cashflows(false), Request::Cashflows(true)])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn preserves_small_positions_and_sums_repeated_pillar_labels() -> Result<()> {
        let date = Date::new(2026, 1, 5);
        let mut totals = PortfolioAccumulator::new(&[
            Request::Value,
            Request::Sensitivities,
            Request::Value,
            Request::Sensitivities,
        ])?;
        // The middle position is smaller than the spacing between floats at 1e16.
        for value in [1e16, 1.0, -1e16] {
            let risk = SensitivityMap::default()
                .with_instrument_keys(&["SOFR_2Y".into(), "SOFR_1Y".into(), "SOFR_2Y".into()])
                .with_exposure(&[2.0, value, -0.5]);
            let member = EvaluationResults::new(date, "SWAP".into())
                .with_price(value)
                .with_sensitivities(risk);
            totals.accumulate_trade_result(&member)?;
        }
        let result = totals.into_evaluation_results("SWAPS".into())?;
        assert_eq!(result.price(), Some(1.0));
        let risk = result
            .sensitivities()
            .ok_or_else(|| QSError::ValueNotSetErr("Portfolio sensitivities".into()))?;
        assert_eq!(risk.instrument_keys(), ["SOFR_1Y", "SOFR_2Y"]);
        assert_eq!(risk.exposure(), [1.0, 4.5]);
        Ok(())
    }

    #[test]
    fn keeps_signed_payments_in_trade_order_and_original_currency() -> Result<()> {
        let date = Date::new(2026, 1, 5);
        let mut totals = PortfolioAccumulator::new(&[Request::Cashflows(true); 2])?;
        for (day, currency, fee) in [(7, Currency::USD, -4.0), (6, Currency::EUR, 7.0)] {
            let mut payments = CashflowsTable::new();
            payments.add_cashflow(
                Date::new(2026, 1, day),
                CashflowKind::ConstantAmount,
                fee,
                None,
                0.0,
                currency,
                None,
                None,
                0,
            );
            let member = EvaluationResults::new(date, "FEE".into()).with_cashflows(payments);
            totals.accumulate_trade_result(&member)?;
        }
        let result = totals.into_evaluation_results("FEES".into())?;
        let payments = result
            .cashflows()
            .ok_or_else(|| QSError::ValueNotSetErr("Portfolio payments".into()))?;
        assert_eq!(payments.amounts(), [-4.0, 7.0]);
        assert_eq!(payments.currencies(), [Currency::USD, Currency::EUR]);
        Ok(())
    }

    #[test]
    fn keeps_only_measures_supplied_by_every_trade() -> Result<()> {
        let date = Date::new(2026, 1, 5);
        let mut totals = PortfolioAccumulator::new(&[
            Request::Value,
            Request::AccruedAmount(date, Date::new(2026, 2, 5)),
            Request::Sensitivities,
            Request::Cashflows(false),
        ])?;
        let complete = EvaluationResults::new(date, "COMPLETE".into())
            .with_price(12.0)
            .with_sensitivities(SensitivityMap::default())
            .with_cashflows(CashflowsTable::new())
            .with_accrued_amount(3.0);
        let partial = EvaluationResults::new(date, "PARTIAL".into()).with_accrued_amount(-1.0);
        for member in [&complete, &partial, &complete] {
            totals.accumulate_trade_result(member)?;
        }
        let result = totals.into_evaluation_results("BOOK".into())?;
        assert_eq!(result.accrued_amount(), Some(5.0));
        assert!(result.price().is_none());
        assert!(result.cashflows().is_none());
        assert!(result.sensitivities().is_none());
        Ok(())
    }

    #[test]
    fn rejects_inconsistent_dates_nonfinite_prices_and_unlabelled_exposures() -> Result<()> {
        let date = Date::new(2026, 1, 5);
        let first = EvaluationResults::new(date, "FIRST".into())
            .with_price(0.0)
            .with_sensitivities(SensitivityMap::default());
        for invalid in [
            EvaluationResults::new(Date::new(2026, 1, 6), "LATER".into()),
            EvaluationResults::new(date, "PRICE".into()).with_price(f64::NAN),
            EvaluationResults::new(date, "RISK".into())
                .with_sensitivities(SensitivityMap::default().with_exposure(&[1.0])),
        ] {
            let mut totals = PortfolioAccumulator::new(&[Request::Value, Request::Sensitivities])?;
            totals.accumulate_trade_result(&first)?;
            assert!(matches!(
                totals.accumulate_trade_result(&invalid),
                Err(QSError::InvalidValueErr(_))
            ));
        }
        Ok(())
    }
}
