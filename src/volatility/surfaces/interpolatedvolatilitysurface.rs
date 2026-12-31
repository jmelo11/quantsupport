//! Interpolates expiry smiles while retaining each quote's sensitivity label.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::OnceLock};

use super::volatilitysurface::VolatilitySurface;
use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    core::{
        elements::volatilitysurfaceelement::ADVolatilitySurfaceElement,
        marketdatahandling::constructedelementstore::SharedElement, pillars::Pillars,
    },
    indices::marketindex::MarketIndex,
    math::interpolation::{
        bilinear::BilinearValue, extrapolation::ExtrapolationPolicy, multilinear::PreparedGrid,
    },
    time::{date::Date, period::Period},
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::{F64Key, SmileType, VolatilityType},
};

/// Volatilities ordered by option expiry and then by smile coordinate.
type SurfaceMap<T> = BTreeMap<Period, BTreeMap<F64Key, T>>;

/// Interpolation coordinates keyed to the corresponding quotes in the surface.
type SurfaceGrid = PreparedGrid<(Period, F64Key), 2>;

/// Interpolates quoted volatility across smile coordinates and expiries.
///
/// Each expiry may have its own smile grid. The surface interpolates linearly
/// in volatility within each smile, then between expiries. Date queries use
/// elapsed calendar days divided by 365. The default policy rejects queries
/// outside the grid. [`Self::with_extrapolation_policy`] can select flat
/// extrapolation instead.
///
/// Supply the key in the same units as the stored smile. For example, an
/// absolute 4% rate strike uses `0.04`. The surface uses the key directly,
/// without converting between strike, delta and log-moneyness.
#[derive(Clone)]
pub struct InterpolatedVolatilitySurface<T: Scalar> {
    reference_date: Date,
    market_index: MarketIndex,
    points: SurfaceMap<T>,
    grid: OnceLock<Option<SurfaceGrid>>,
    labels: Option<Vec<String>>,
    calibration_instrument_ids: Option<Vec<String>>,
    volatility_type: VolatilityType,
    smile_type: SmileType,
    extrapolation_policy: ExtrapolationPolicy,
}

impl<T: Scalar> InterpolatedVolatilitySurface<T> {
    /// Creates a new `VolatilitySurface`.
    #[must_use]
    pub const fn new(
        reference_date: Date,
        market_index: MarketIndex,
        points: SurfaceMap<T>,
        volatility_type: VolatilityType,
        smile_type: SmileType,
    ) -> Self {
        Self {
            reference_date,
            market_index,
            points,
            grid: OnceLock::new(),
            labels: None,
            calibration_instrument_ids: None,
            volatility_type,
            smile_type,
            extrapolation_policy: ExtrapolationPolicy::Reject,
        }
    }

    /// Coordinates and primal values stay fixed when AD inputs are registered.
    fn prepare_grid(&self) -> Option<SurfaceGrid> {
        let mut nodes = Vec::new();
        for (expiry, smile) in &self.points {
            for (strike, value) in smile {
                if !value.value().is_finite() {
                    return None;
                }
                nodes.push((
                    [expiry.period_in_year(), strike.value()],
                    (*expiry, strike.clone()),
                ));
            }
        }
        PreparedGrid::new(nodes)
    }

    /// Sets the policy for queries outside expiry or smile slices.
    #[must_use]
    pub const fn with_extrapolation_policy(mut self, policy: ExtrapolationPolicy) -> Self {
        self.extrapolation_policy = policy;
        self
    }

    /// Returns the policy for queries outside the grid.
    #[must_use]
    pub const fn extrapolation_policy(&self) -> ExtrapolationPolicy {
        self.extrapolation_policy
    }

    /// Attaches one sensitivity label to each differentiable grid value.
    ///
    /// Supply labels in map order, first by expiry and then by smile key.
    /// These labels identify the inputs in sensitivity reports. Calibration
    /// may use separate instrument identifiers.
    #[must_use]
    pub fn with_labels(mut self, labels: &[String]) -> Self {
        self.labels = Some(labels.to_owned());
        self
    }

    /// Attaches source option identifiers for calibration-basket selection.
    ///
    /// The identifiers provide expiry, tenor, and strike metadata to model
    /// calibrators. [`Pillars`] defines the differentiable values reported by
    /// the risk system.
    #[must_use]
    pub fn with_calibration_instrument_ids(mut self, identifiers: &[String]) -> Self {
        self.calibration_instrument_ids = Some(identifiers.to_owned());
        self
    }

    /// Returns the market index associated with the volatility surface.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }
}

impl<T: BilinearValue> VolatilitySurface<T> for InterpolatedVolatilitySurface<T> {
    fn volatility_from_period(&self, expiry: Period, key: f64) -> Result<T> {
        let grid = self.grid.get_or_init(|| self.prepare_grid());
        let volatility = grid.as_ref().and_then(|grid| {
            grid.interpolate(
                [expiry.period_in_year(), key],
                self.extrapolation_policy,
                |(expiry, strike)| self.points.get(expiry)?.get(strike).copied(),
            )
        });
        volatility.ok_or_else(|| {
            QSError::InterpolationErr(format!(
                "Could not bilinearly interpolate volatility for expiry {expiry} and key {key} on {}",
                self.market_index
            ))
        })
    }

    fn volatility_type(&self) -> VolatilityType {
        self.volatility_type.clone()
    }

    fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    fn reference_date(&self) -> Date {
        self.reference_date
    }

    fn smile_type(&self) -> SmileType {
        self.smile_type
    }

    fn calibration_instrument_ids(&self) -> Option<Vec<String>> {
        self.calibration_instrument_ids.clone()
    }
}

impl Pillars<Recorded> for InterpolatedVolatilitySurface<Recorded> {
    /// Returns the labelled inputs used to report market sensitivities.
    fn pillars(&self) -> Option<Vec<(String, &Recorded)>> {
        self.labels.as_ref().map(|labels| {
            labels
                .iter()
                .zip(self.points.values().flat_map(|m| m.values()))
                .map(|(label, value)| (label.clone(), value))
                .collect()
        })
    }

    fn pillar_labels(&self) -> Option<Vec<String>> {
        self.labels.clone()
    }

    /// Registers current labelled market pillars as independent compiler inputs.
    fn register_pillars(&mut self) {
        for m in self.points.values_mut() {
            for value in m.values_mut() {
                value.register_input();
            }
        }
    }
}

impl ADVolatilitySurfaceElement for InterpolatedVolatilitySurface<Recorded> {
    fn clone_surface(&self) -> Result<SharedElement<dyn ADVolatilitySurfaceElement>> {
        let mut market = self.clone();
        for value in market
            .points
            .values_mut()
            .flat_map(|values| values.values_mut())
        {
            *value = Recorded::constant(value.value());
        }
        Ok(Rc::new(RefCell::new(market)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::InterpolatedVolatilitySurface;
    use crate::{
        ad::{
            recorded::Recorded,
            recording::{Recording, RecordingScope},
            scalar::Scalar,
        },
        core::pillars::Pillars,
        indices::marketindex::MarketIndex,
        math::interpolation::extrapolation::ExtrapolationPolicy,
        time::{date::Date, enums::TimeUnit, period::Period},
        utils::errors::{QSError, Result},
        volatility::{
            surfaces::volatilitysurface::VolatilitySurface,
            volatilityindexing::{F64Key, SmileType, VolatilityType},
        },
    };

    fn equity_surface<T: Scalar>() -> InterpolatedVolatilitySurface<T> {
        let smile = |lower, upper| {
            BTreeMap::from([
                (F64Key::new(90.0), T::scalar(lower)),
                (F64Key::new(110.0), T::scalar(upper)),
            ])
        };
        InterpolatedVolatilitySurface::new(
            Date::new(2025, 1, 1),
            MarketIndex::Equity("SPX".into()),
            BTreeMap::from([
                (Period::new(6, TimeUnit::Months), smile(0.20, 0.30)),
                (Period::new(12, TimeUnit::Months), smile(0.22, 0.34)),
            ]),
            VolatilityType::Black,
            SmileType::Strike,
        )
    }

    #[test]
    fn interpolated_surface_returns_bilinear_value_for_f64() -> Result<()> {
        let surface = equity_surface::<f64>();
        let midpoint = surface.volatility_from_period(Period::new(9, TimeUnit::Months), 100.0)?;
        assert!((midpoint - 0.265).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn recorded_midpoint_assigns_equal_risk_to_all_four_quotes() -> crate::TestResult {
        let _scope = RecordingScope::new();
        let labels = ["SPX.6M.90", "SPX.6M.110", "SPX.12M.90", "SPX.12M.110"].map(str::to_owned);
        let mut surface = equity_surface::<Recorded>().with_labels(&labels);
        Recording::start();
        surface.register_pillars();

        // Nine months and a strike of 100 lie halfway along both axes.
        let midpoint = surface.volatility_from_period(Period::new(9, TimeUnit::Months), 100.0)?;
        assert!((midpoint.value() - 0.265).abs() < 1e-12);
        midpoint.differentiate()?;
        let pillars = surface.pillars().ok_or("labelled SPX quotes")?;
        assert_eq!(pillars.len(), labels.len());
        let quotes = labels.into_iter().zip([0.20, 0.30, 0.22, 0.34]);
        for ((label, input), (expected_label, quoted_vol)) in pillars.into_iter().zip(quotes) {
            assert_eq!(label, expected_label);
            assert_eq!(input.value(), quoted_vol, "{label}");
            let weight = input.derivative()?.value();
            assert!((weight - 0.25).abs() < 1e-12, "{label} weight {weight}");
        }
        Ok(())
    }

    #[test]
    fn interpolated_surface_out_of_grid_returns_error() {
        let surface = equity_surface::<f64>();
        for (months, strike) in [(3, 100.0), (15, 100.0), (9, 80.0), (9, 120.0)] {
            let expiry = Period::new(months, TimeUnit::Months);
            assert!(
                matches!(
                    surface.volatility_from_period(expiry, strike),
                    Err(QSError::InterpolationErr(_))
                ),
                "expiry {expiry}, strike {strike}"
            );
        }
    }

    #[test]
    fn surface_supports_single_expiry_single_strike_and_single_node() -> crate::TestResult {
        let six_months = Period::new(6, TimeUnit::Months);
        let one_year = Period::new(1, TimeUnit::Years);
        for (points, expiry, strike, expected) in [
            (
                BTreeMap::from([(
                    six_months,
                    BTreeMap::from([(F64Key::new(90.0), 0.20), (F64Key::new(110.0), 0.30)]),
                )]),
                six_months,
                100.0,
                0.25,
            ),
            (
                BTreeMap::from([
                    (six_months, BTreeMap::from([(F64Key::new(100.0), 0.20)])),
                    (one_year, BTreeMap::from([(F64Key::new(100.0), 0.30)])),
                ]),
                Period::new(9, TimeUnit::Months),
                100.0,
                0.25,
            ),
            (
                BTreeMap::from([(six_months, BTreeMap::from([(F64Key::new(100.0), 0.20)]))]),
                six_months,
                100.0,
                0.20,
            ),
        ] {
            let surface = InterpolatedVolatilitySurface::new(
                Date::new(2025, 1, 1),
                MarketIndex::SOFR,
                points,
                VolatilityType::Black,
                SmileType::Strike,
            );
            let value = surface.volatility_from_period(expiry, strike)?;
            assert!((value - expected).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn prepared_surface_rejects_sparse_gaps_and_applies_flat_policy_per_smile() -> crate::TestResult
    {
        let six_months = Period::new(6, TimeUnit::Months);
        let nine_months = Period::new(9, TimeUnit::Months);
        let one_year = Period::new(1, TimeUnit::Years);
        let surface = InterpolatedVolatilitySurface::new(
            Date::new(2025, 1, 1),
            MarketIndex::SOFR,
            BTreeMap::from([
                (six_months, BTreeMap::from([(F64Key::new(90.0), 0.20)])),
                (one_year, BTreeMap::from([(F64Key::new(110.0), 0.30)])),
            ]),
            VolatilityType::Black,
            SmileType::Strike,
        );
        assert!(surface.volatility_from_period(nine_months, 100.0).is_err());
        let knot = surface.volatility_from_period(six_months, 90.0)?;
        assert!((knot - 0.20).abs() < 1e-12);
        let surface = surface.with_extrapolation_policy(ExtrapolationPolicy::Flat);
        let midpoint = surface.volatility_from_period(nine_months, 100.0)?;
        assert!((midpoint - 0.25).abs() < 1e-12);
        assert!(surface
            .volatility_from_period(nine_months, f64::NAN)
            .is_err());
        Ok(())
    }

    #[test]
    fn sparse_surface_preserves_quote_weights_after_input_registration() -> crate::TestResult {
        let _scope = RecordingScope::new();
        Recording::start();
        let mut surface = InterpolatedVolatilitySurface::new(
            Date::new(2025, 1, 1),
            MarketIndex::SOFR,
            BTreeMap::from([
                (
                    Period::new(6, TimeUnit::Months),
                    BTreeMap::from([
                        (F64Key::new(90.0), Recorded::from(0.20)),
                        (F64Key::new(110.0), Recorded::from(0.30)),
                    ]),
                ),
                (
                    Period::new(12, TimeUnit::Months),
                    BTreeMap::from([
                        (F64Key::new(95.0), Recorded::from(0.22)),
                        (F64Key::new(115.0), Recorded::from(0.34)),
                    ]),
                ),
            ]),
            VolatilityType::Black,
            SmileType::Strike,
        )
        .with_labels(&[
            "6M_low".into(),
            "6M_high".into(),
            "1Y_low".into(),
            "1Y_high".into(),
        ])
        .with_extrapolation_policy(ExtrapolationPolicy::Flat);
        // Warm the grid with constants, then bind fresh inputs in a new recording.
        let warmup = surface.volatility_from_period(Period::new(9, TimeUnit::Months), 100.0)?;
        assert!((warmup.value() - 0.25).abs() < 1e-12);
        Recording::stop();
        Recording::start();
        surface.register_pillars();
        for (expiry, key, expected_value, expected_weights) in [
            (
                Period::new(9, TimeUnit::Months),
                100.0,
                0.25,
                [0.25, 0.25, 0.375, 0.125],
            ),
            (
                Period::new(12, TimeUnit::Months),
                115.0,
                0.34,
                [0.0, 0.0, 0.0, 1.0],
            ),
            (
                Period::new(18, TimeUnit::Months),
                120.0,
                0.34,
                [0.0, 0.0, 0.0, 1.0],
            ),
        ] {
            Recording::reset_derivatives();
            let value = surface.volatility_from_period(expiry, key)?;
            assert!((value.value() - expected_value).abs() < 1e-12);
            value.differentiate()?;
            let pillars = surface.pillars().ok_or("labelled pillars")?;
            assert_eq!(pillars.len(), expected_weights.len());
            for ((label, pillar), weight) in pillars.into_iter().zip(expected_weights) {
                let actual = pillar.derivative()?.value();
                assert!(
                    (actual - weight).abs() < 1e-12,
                    "{label} weight {actual}, expected {weight}"
                );
            }
        }
        Recording::stop();
        Ok(())
    }
}
