//! LGM zero-coupon bond prices for scalar valuation and simulation.
//!
//! The initial discount and the loading H depend only on the curve and the
//! requested time. The variance depends on the observation time. The state
//! and hence the realised price change on every path.

use std::collections::{hash_map::Entry, HashMap};

use crate::{
    ad::{operation::Operation, scalar::Scalar},
    indices::marketindex::MarketIndex,
    simulations::MarketPathPlan,
    utils::errors::Result,
};

use super::lgmcomponents::LGMRateModel;

/// Initial bond price, rate loading and its square at one model time.
#[derive(Clone, Copy)]
pub struct BondFactors<T: Scalar> {
    initial_discount: T,
    loading: T,
    squared_loading: T,
}

impl<T: Scalar> BondFactors<T> {
    /// Evaluates the initial curve and H at a time in model years.
    ///
    /// # Errors
    /// Propagates an unsupported curve observation.
    pub fn new(model: &LGMRateModel<'_, T>, time: f64) -> Result<Self> {
        let initial_discount = model.discount_curve().discount_factor_from_time(time)?;
        let loading = model.H(time);
        Ok(Self {
            initial_discount,
            loading,
            squared_loading: loading.mul_val(loading),
        })
    }

    /// Coefficient of the Gaussian state in the log discount factor.
    fn state_loading(self, maturity: Self) -> T {
        self.loading.sub_val(maturity.loading)
    }

    /// Prices one unit paid at maturity. Variance and state are those of
    /// the observation time. Both points must belong to the same curve.
    pub fn discount(self, maturity: Self, variance: T, state: T) -> T {
        let convexity = maturity.squared_loading.sub_val(self.squared_loading);
        let exponent = self
            .state_loading(maturity)
            .mul_val(state)
            .sub_val(T::scalar(0.5).mul_val(convexity).mul_val(variance));
        maturity
            .initial_discount
            .div_val(self.initial_discount)
            .mul_val(exponent.exp())
    }
}

/// One set of curve observations per plan. Exact model times are keyed by
/// their bits, so nearby irregular dates never share a rounded tenor.
pub type CurvePoints<T> = HashMap<MarketIndex, HashMap<u64, BondFactors<T>>>;

/// Discounts on one simulation date. A forward and a cashflow on the same
/// curve can use the same path operation for a common payment date.
pub struct PlannedDiscounts<'a, T: Scalar> {
    time: f64,
    points: &'a mut CurvePoints<T>,
    variances: HashMap<MarketIndex, T>,
    discounts: HashMap<(MarketIndex, u64), usize>,
}

impl<'a, T: Scalar> PlannedDiscounts<'a, T> {
    /// Borrows the initial curve points for one observation time in model years.
    pub fn new(time: f64, points: &'a mut CurvePoints<T>) -> Self {
        Self {
            time,
            points,
            variances: HashMap::new(),
            discounts: HashMap::new(),
        }
    }

    /// Observation time shared by discounts and instantaneous forwards.
    #[must_use]
    pub const fn observation_time(&self) -> f64 {
        self.time
    }

    /// Records a bond as its price at zero state times the exponential of
    /// its loading times the simulated state. Only the latter varies by path.
    ///
    /// # Errors
    /// Propagates a missing initial discount at either end of the interval.
    pub fn discount(
        &mut self,
        plan: &mut MarketPathPlan<T>,
        model: &LGMRateModel<'_, T>,
        maturity: f64,
        state: usize,
        index: &MarketIndex,
    ) -> Result<usize> {
        let key = (index.clone(), maturity.to_bits());
        if let Some(&discount) = self.discounts.get(&key) {
            return Ok(discount);
        }
        let points = self.points.entry(index.clone()).or_default();
        let mut point = |time: f64| -> Result<BondFactors<T>> {
            match points.entry(time.to_bits()) {
                Entry::Occupied(entry) => Ok(*entry.get()),
                Entry::Vacant(entry) => Ok(*entry.insert(BondFactors::new(model, time)?)),
            }
        };
        let observation = point(self.time)?;
        let payment = point(maturity)?;
        let variance = *self
            .variances
            .entry(index.clone())
            .or_insert_with(|| model.zeta(self.time));
        let base = plan.parameter(observation.discount(payment, variance, T::zero()));
        let loading = plan.parameter(observation.state_loading(payment));
        let exponent = plan.operation(Operation::Mul(loading, state));
        let exponential = plan.operation(Operation::Exp(exponent));
        let discount = plan.operation(Operation::Mul(base, exponential));
        self.discounts.insert(key, discount);
        Ok(discount)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        indices::marketindex::MarketIndex,
        models::lgm::lgmcomponents::LGMRateModel,
        rates::{
            interestrate::RateDefinition,
            yieldtermstructure::flatforwardtermstructure::FlatForwardTermStructure,
        },
        simulations::{MarketPathPlan, PathResponseLayout},
        time::date::Date,
        utils::errors::{QSError, Result},
    };

    use super::{CurvePoints, PlannedDiscounts};

    #[test]
    fn one_maturity_on_two_curves_and_dates_matches_direct_bond_prices() -> Result<()> {
        let cut = Date::new(2026, 1, 15);
        let overnight = FlatForwardTermStructure::new(cut, 0.02, RateDefinition::default());
        let term = FlatForwardTermStructure::new(cut, 0.04, RateDefinition::default());
        let models = [
            (MarketIndex::ESTR, LGMRateModel::new(0.03, 0.01, &overnight)),
            (MarketIndex::EURIBOR3m, LGMRateModel::new(0.04, 0.02, &term)),
        ];
        let dates = [(0.25, 0.01), (0.50, -0.02)];
        let maturity = 2.0;
        let mut plan = MarketPathPlan::new(Vec::new(), Vec::new(), 0);
        let mut points = CurvePoints::new();
        for (time, state) in dates {
            let mut prices = PlannedDiscounts::new(time, &mut points);
            let state = plan.parameter(state);
            let mut responses = Vec::new();
            for (index, model) in &models {
                let mut response = PathResponseLayout::default();
                let price = prices.discount(&mut plan, model, maturity, state, index)?;
                response.set_discounts(Some(price));
                responses.push(response);
            }
            plan.push_responses(responses);
        }
        let path = plan.replay(plan.parameters(), &[])?;
        assert_eq!(path.len(), dates.len());
        for (row, (time, state)) in path.iter().zip(dates) {
            assert_eq!(row.len(), models.len());
            for (response, (_, model)) in row.iter().zip(&models) {
                let actual = response
                    .discounts()
                    .ok_or_else(|| QSError::ValueNotSetErr("Missing planned discount".into()))?;
                let direct = model.P_discount(time, maturity, state)?;
                // Plan replay splits the exponential into a base and a state term.
                assert!((actual - direct).abs() < 1e-14);
            }
        }
        Ok(())
    }
}
