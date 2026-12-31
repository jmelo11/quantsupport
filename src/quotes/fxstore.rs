use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::{
    ad::recorded::Recorded,
    core::pillars::Pillars,
    currencies::currency::Currency,
    utils::errors::{QSError, Result},
};

/// Serde-friendly FX spot record: 1 `base` = `rate` `quote`,
/// e.g. `{"base": "CLP", "quote": "USD", "rate": 0.00111}`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FXRateRecord {
    /// Base currency.
    base: Currency,
    /// Quote currency.
    quote: Currency,
    /// 1 unit of base = `rate` units of quote.
    rate: f64,
}

impl FXRateRecord {
    /// Creates a spot observation: one unit of base equals rate units of quote.
    #[must_use]
    pub const fn new(base: Currency, quote: Currency, rate: f64) -> Self {
        Self { base, quote, rate }
    }

    /// Returns the base currency.
    #[must_use]
    pub const fn base(&self) -> Currency {
        self.base
    }

    /// Returns the quote currency.
    #[must_use]
    pub const fn quote(&self) -> Currency {
        self.quote
    }

    /// Returns units of quote currency per unit of base currency.
    #[must_use]
    pub const fn rate(&self) -> f64 {
        self.rate
    }
}

/// Stores FX spot rates as [`Recorded`] values so that sensitivities to exchange
/// rates are captured automatically by the AD capture.
///
/// Rates are stored as directed pairs `(base, quote) → rate` meaning
/// *1 unit of base = rate units of quote*.  Triangulation via BFS is
/// performed when a direct rate is not available.
#[derive(Clone, Debug, Default)]
pub struct FXStore {
    exchange_rate_map: HashMap<(Currency, Currency), Recorded>,
}

impl Pillars<Recorded> for FXStore {
    fn pillar_labels(&self) -> Option<Vec<String>> {
        Some(
            self.exchange_rate_map
                .keys()
                .map(|(base, quote)| format!("{base}/{quote}"))
                .collect(),
        )
    }

    /// Returns the labelled inputs used to report market sensitivities.
    fn pillars(&self) -> Option<Vec<(String, &Recorded)>> {
        Some(
            self.exchange_rate_map
                .iter()
                .map(|((base, quote), rate)| (format!("{base}/{quote}"), rate))
                .collect(),
        )
    }

    /// Registers current labelled market pillars as independent compiler inputs.
    fn register_pillars(&mut self) {
        let mut ordered: Vec<_> = self.exchange_rate_map.iter_mut().collect();
        ordered.sort_by_cached_key(|((base, quote), _)| format!("{base}/{quote}"));
        for (_, rate) in ordered {
            rate.register_input();
        }
    }
}

impl FXStore {
    /// Exports side-independent spot observations without runtime AD state.
    #[must_use]
    pub fn records(&self) -> Vec<FXRateRecord> {
        self.exchange_rate_map
            .iter()
            .map(|(&(base, quote), rate)| FXRateRecord {
                base,
                quote,
                rate: rate.value(),
            })
            .collect()
    }

    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            exchange_rate_map: HashMap::new(),
        }
    }

    /// Creates a store from serde-friendly [`FXRateRecord`]s.
    #[must_use]
    pub fn from_records(records: impl IntoIterator<Item = FXRateRecord>) -> Self {
        let mut store = Self::new();
        for r in records {
            store.add_fx_rate(r.base, r.quote, Recorded::from(r.rate));
        }
        store
    }

    /// Inserts a spot rate: 1 `base` = `rate` `quote`.
    pub fn add_fx_rate(&mut self, base: Currency, quote: Currency, rate: Recorded) {
        self.exchange_rate_map.insert((base, quote), rate);
    }

    /// Returns an explicitly stored spot without inversion or triangulation.
    #[must_use]
    pub fn direct_fx_rate(&self, base: Currency, quote: Currency) -> Option<Recorded> {
        self.exchange_rate_map.get(&(base, quote)).copied()
    }

    /// Removes an explicitly stored spot observation.
    pub fn remove_fx_rate(&mut self, base: Currency, quote: Currency) -> Option<Recorded> {
        self.exchange_rate_map.remove(&(base, quote))
    }

    /// Uses the direct quote, then its reciprocal, then a shortest cross.
    /// Ties follow currency codes in alphabetical order from the lower
    /// endpoint, so reversing a cross uses the same market observations.
    ///
    /// # Errors
    /// Returns an error for a missing route or a nonpositive or nonfinite rate.
    pub fn get_fx_rate(&self, base: Currency, quote: Currency) -> Result<Recorded> {
        if base == quote {
            return Ok(Recorded::one());
        }
        if let Some(rate) = self.direct_fx_rate(base, quote) {
            return checked_rate(rate);
        }
        if let Some(inverse) = self.direct_fx_rate(quote, base) {
            return checked_rate(Recorded::one() / checked_rate(inverse)?);
        }
        if base.as_str() > quote.as_str() {
            return checked_rate(Recorded::one() / self.cross_rate(quote, base)?);
        }
        self.cross_rate(base, quote)
    }

    fn cross_rate(&self, base: Currency, quote: Currency) -> Result<Recorded> {
        let mut queue = VecDeque::from([base]);
        let mut parent = HashMap::from([(base, base)]);
        while let Some(current) = queue.pop_front() {
            let mut neighbors: Vec<_> = self
                .exchange_rate_map
                .keys()
                .filter_map(|&(source, target)| {
                    if source == current {
                        Some(target)
                    } else if target == current {
                        Some(source)
                    } else {
                        None
                    }
                })
                .collect();
            neighbors.sort_unstable_by_key(|currency| currency.as_str());
            for next in neighbors {
                if parent.contains_key(&next) {
                    continue;
                }
                parent.insert(next, current);
                if next == quote {
                    // Record only the selected observations on the sensitivity tape.
                    let mut rate = Recorded::one();
                    let mut target = quote;
                    while target != base {
                        let source = parent[&target];
                        rate = if let Some(direct) = self.direct_fx_rate(source, target) {
                            rate * checked_rate(direct)?
                        } else {
                            rate / checked_rate(self.exchange_rate_map[&(target, source)])?
                        };
                        target = source;
                    }
                    return checked_rate(rate);
                }
                queue.push_back(next);
            }
        }
        Err(QSError::NotFoundErr(format!(
            "No exchange rate path between {base:?} and {quote:?}"
        )))
    }
}

fn checked_rate(rate: Recorded) -> Result<Recorded> {
    if !rate.value().is_finite() || rate.value() <= 0.0 {
        return Err(QSError::InvalidValueErr(
            "FX rate must be finite and positive".into(),
        ));
    }
    Ok(rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::currencies::currency::Currency::{CLP, EUR, USD};

    #[test]
    fn shortest_cross_is_stable_in_both_directions() -> Result<()> {
        use Currency::{CHF, GBP};
        let mut quotes = [
            (EUR, GBP, 0.9),
            (GBP, USD, 1.3),
            (EUR, CHF, 1.0),
            (CHF, USD, 1.1),
        ];
        for _ in 0..quotes.len() {
            quotes.rotate_left(1);
            let store = FXStore::from_records(
                quotes.map(|(base, quote, rate)| FXRateRecord::new(base, quote, rate)),
            );
            assert!((store.get_fx_rate(EUR, USD)?.value() - 1.1).abs() < 1e-12);
            assert!((store.get_fx_rate(USD, EUR)?.value() - 1.0 / 1.1).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn invalid_spots_cannot_enter_direct_inverse_or_cross_rates() {
        for rate in [0.0, -0.5, f64::NAN, f64::INFINITY] {
            let store = FXStore::from_records([
                FXRateRecord::new(EUR, USD, rate),
                FXRateRecord::new(USD, CLP, 900.0),
            ]);
            for (base, quote) in [(EUR, USD), (USD, EUR), (EUR, CLP)] {
                assert!(store.get_fx_rate(base, quote).is_err());
            }
        }
    }

    #[test]
    fn test_same_currency() -> crate::TestResult {
        let store = FXStore::new();
        let rate = store.get_fx_rate(USD, USD)?;
        assert!((rate.value() - 1.0).abs() < f64::EPSILON);
        Ok(())
    }

    #[test]
    fn test_direct_rate() -> crate::TestResult {
        let mut store = FXStore::new();
        store.add_fx_rate(USD, EUR, Recorded::from(0.85));

        let rate = store.get_fx_rate(USD, EUR)?;
        assert!((rate.value() - 0.85).abs() < f64::EPSILON);
        Ok(())
    }

    #[test]
    fn test_inverse_rate() -> crate::TestResult {
        let mut store = FXStore::new();
        store.add_fx_rate(USD, EUR, Recorded::from(0.85));

        let rate = store.get_fx_rate(EUR, USD)?;
        assert!((rate.value() - 1.0 / 0.85).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn test_nonexistent_rate() {
        let store = FXStore::new();
        assert!(store.get_fx_rate(USD, EUR).is_err());
    }

    #[test]
    fn test_triangulation() -> crate::TestResult {
        let mut store = FXStore::new();
        store.add_fx_rate(CLP, USD, Recorded::from(800.0));
        store.add_fx_rate(USD, EUR, Recorded::from(1.1));

        let clp_eur = store.get_fx_rate(CLP, EUR)?;
        assert!(1.1f64.mul_add(-800.0, clp_eur.value()).abs() < 1e-6);

        let eur_clp = store.get_fx_rate(EUR, CLP)?;
        assert!((eur_clp.value() - 1.0 / (1.1 * 800.0)).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn test_pillars_labels() {
        let mut store = FXStore::new();
        store.add_fx_rate(USD, EUR, Recorded::from(0.92));
        store.add_fx_rate(USD, CLP, Recorded::from(950.0));

        let mut labels = store
            .pillars()
            .into_iter()
            .flatten()
            .map(|(label, _)| label)
            .collect::<Vec<String>>();
        labels.sort();
        assert_eq!(labels.len(), 2);
        assert!(labels.contains(&"USD/CLP".to_string()));
        assert!(labels.contains(&"USD/EUR".to_string()));
    }
}
