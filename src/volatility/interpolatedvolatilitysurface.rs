use crate::core::marketdatahandling::constructedelementstore::SharedElement;
use crate::{
    ad::{scalar::Scalar, Recorded},
    core::{elements::volatilitysurfaceelement::ADVolatilitySurfaceElement, pillars::Pillars},
    indices::marketindex::MarketIndex,
    math::interpolation::{
        bilinear::BilinearValue, extrapolation::ExtrapolationPolicy, PreparedGrid,
    },
    time::{date::Date, period::Period},
    utils::errors::{QSError, Result},
    volatility::{
        volatilityindexing::{F64Key, SmileType, VolatilityType},
        volatilitysurface::VolatilitySurface,
    },
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::OnceLock};

type SurfaceMap<T> = BTreeMap<Period, BTreeMap<F64Key, T>>;

type SurfaceGrid = PreparedGrid<(Period, F64Key), 2>;

/// Represents an interpolated volatility surface.
///
/// Interpolates each expiry's smile before interpolating along expiry. Smiles
/// may have different strike grids. Out-of-range queries are rejected unless
/// [`Self::with_extrapolation_policy`] selects flat extrapolation.
/// Interpolation is linear in volatility, not total variance. Expiry coordinates
/// use `Period::period_in_year`; date queries consequently use calendar days/365.
/// Smile keys are used as supplied: metadata does not convert strikes to delta
/// or log-moneyness.
///
/// ## Generics
/// - `T`: Numeric type for the volatility values (e.g., `f64`, `Recorded`).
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
    /// These labels identify adjoints returned by automatic differentiation.
    /// They may differ from the source option identifiers used to select
    /// calibration instruments.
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

    use crate::{
        ad::{Recorded, Recording},
        core::pillars::Pillars,
        indices::marketindex::MarketIndex,
        math::interpolation::extrapolation::ExtrapolationPolicy,
        time::{date::Date, enums::TimeUnit, period::Period},
        volatility::{
            interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            volatilityindexing::{F64Key, SmileType, VolatilityType},
            volatilitysurface::VolatilitySurface,
        },
    };

    #[test]
    fn interpolated_surface_returns_bilinear_value_for_f64() {
        let mut points = BTreeMap::new();

        points.insert(
            Period::new(6, TimeUnit::Months),
            BTreeMap::from([(F64Key::new(90.0), 0.20), (F64Key::new(110.0), 0.30)]),
        );
        points.insert(
            Period::new(12, TimeUnit::Months),
            BTreeMap::from([(F64Key::new(90.0), 0.22), (F64Key::new(110.0), 0.34)]),
        );

        let surface = InterpolatedVolatilitySurface::new(
            Date::new(2025, 1, 1),
            MarketIndex::Equity("SPX".to_string()),
            points,
            VolatilityType::Black,
            SmileType::Strike,
        );

        let vol = surface
            .volatility_from_period(Period::new(9, TimeUnit::Months), 100.0)
            .expect("surface interpolation should work");

        assert!((vol - 0.265).abs() < 1e-12);
    }

    #[test]
    fn interpolated_surface_returns_bilinear_value_for_adreal() {
        Recording::start();

        let mut points = BTreeMap::new();
        points.insert(
            Period::new(6, TimeUnit::Months),
            BTreeMap::from([
                (F64Key::new(90.0), Recorded::from(0.20)),
                (F64Key::new(110.0), Recorded::from(0.30)),
            ]),
        );
        points.insert(
            Period::new(12, TimeUnit::Months),
            BTreeMap::from([
                (F64Key::new(90.0), Recorded::from(0.22)),
                (F64Key::new(110.0), Recorded::from(0.34)),
            ]),
        );

        let surface = InterpolatedVolatilitySurface::new(
            Date::new(2025, 1, 1),
            MarketIndex::Equity("SPX".to_string()),
            points,
            VolatilityType::Black,
            SmileType::Strike,
        );

        let vol = surface
            .volatility_from_period(Period::new(9, TimeUnit::Months), 100.0)
            .expect("surface interpolation should work");

        assert!((vol.value() - 0.265).abs() < 1e-12);
    }

    #[test]
    fn interpolated_surface_out_of_grid_returns_error() {
        let mut points = BTreeMap::new();
        points.insert(
            Period::new(6, TimeUnit::Months),
            BTreeMap::from([(F64Key::new(90.0), 0.20), (F64Key::new(110.0), 0.30)]),
        );
        points.insert(
            Period::new(12, TimeUnit::Months),
            BTreeMap::from([(F64Key::new(90.0), 0.22), (F64Key::new(110.0), 0.34)]),
        );

        let surface = InterpolatedVolatilitySurface::new(
            Date::new(2025, 1, 1),
            MarketIndex::Equity("SPX".to_string()),
            points,
            VolatilityType::Black,
            SmileType::Strike,
        );

        let vol = surface.volatility_from_period(Period::new(3, TimeUnit::Months), 100.0);
        assert!(vol.is_err());
    }

    #[test]
    fn surface_supports_single_expiry_single_strike_and_single_node() {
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
            let value = surface
                .volatility_from_period(expiry, strike)
                .expect("degenerate surface");
            assert!((value - expected).abs() < 1e-12);
        }
    }

    #[test]
    fn prepared_surface_rejects_sparse_gaps_and_applies_flat_policy_per_smile() {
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
        let knot = surface
            .volatility_from_period(six_months, 90.0)
            .expect("exact knot");
        assert!((knot - 0.20).abs() < 1e-12);
        let surface = surface.with_extrapolation_policy(ExtrapolationPolicy::Flat);
        let midpoint = surface
            .volatility_from_period(nine_months, 100.0)
            .expect("flat smiles");
        assert!((midpoint - 0.25).abs() < 1e-12);
        assert!(surface
            .volatility_from_period(nine_months, f64::NAN)
            .is_err());
    }

    #[test]
    fn sparse_surface_preserves_quote_weights_after_input_registration() {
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
        let warmup = surface
            .volatility_from_period(Period::new(9, TimeUnit::Months), 100.0)
            .expect("warm grid");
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
            let value = surface
                .volatility_from_period(expiry, key)
                .expect("sparse surface query");
            assert!((value.value() - expected_value).abs() < 1e-12);
            value.differentiate().expect("surface differentiate sweep");
            for ((_, pillar), weight) in surface
                .pillars()
                .expect("labelled pillars")
                .iter()
                .zip(expected_weights)
            {
                assert!(
                    (pillar.derivative().expect("quote derivative").value() - weight).abs() < 1e-12
                );
            }
        }
        Recording::stop();
    }
}
