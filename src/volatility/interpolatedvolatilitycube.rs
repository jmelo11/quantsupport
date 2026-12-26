use crate::core::marketdatahandling::constructedelementstore::SharedElement;
use crate::{
    ad::{scalar::Scalar, Recorded},
    core::{elements::volatilitycubelement::ADVolatilityCubeElement, pillars::Pillars},
    indices::marketindex::MarketIndex,
    math::interpolation::{
        bilinear::BilinearValue, extrapolation::ExtrapolationPolicy, PreparedGrid,
    },
    time::{date::Date, period::Period},
    utils::errors::{QSError, Result},
    volatility::{
        volatilitycube::VolatilityCube,
        volatilityindexing::{F64Key, SmileType, VolatilityType},
    },
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::OnceLock};

type CubeMap<T> = BTreeMap<Period, BTreeMap<Period, BTreeMap<F64Key, T>>>;

type CubeGrid = PreparedGrid<(Period, Period, F64Key), 3>;

/// Concrete implementation of [`VolatilityCube`] backed by trilinear interpolation.
///
/// The three axes are: option expiry (x), underlying tenor/maturity (y), and
/// strike/delta/log-moneyness (z).
/// Smiles are interpolated within each expiry/tenor slice, followed by tenor
/// and expiry interpolation. Slices may have different inner grids.
/// Out-of-range queries are rejected unless [`Self::with_extrapolation_policy`]
/// selects flat extrapolation.
/// Interpolation is linear in volatility, not total variance. Expiry and tenor
/// coordinates use `Period::period_in_year`; date expiries use calendar days/365.
/// Smile-axis metadata does not convert the supplied numeric keys.
#[derive(Clone)]
pub struct InterpolatedVolatilityCube<T: Scalar> {
    reference_date: Date,
    market_index: MarketIndex,
    points: CubeMap<T>,
    grid: OnceLock<Option<CubeGrid>>,
    labels: Option<Vec<String>>,
    calibration_instrument_ids: Option<Vec<String>>,
    volatility_type: VolatilityType,
    smile_type: SmileType,
    extrapolation_policy: ExtrapolationPolicy,
}

impl<T: Scalar> InterpolatedVolatilityCube<T> {
    /// Creates a new `InterpolatedVolatilityCube`.
    #[must_use]
    pub const fn new(
        reference_date: Date,
        market_index: MarketIndex,
        points: CubeMap<T>,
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
    fn prepare_grid(&self) -> Option<CubeGrid> {
        let mut nodes = Vec::new();
        for (expiry, tenors) in &self.points {
            for (tenor, smile) in tenors {
                for (strike, value) in smile {
                    if !value.value().is_finite() {
                        return None;
                    }
                    nodes.push((
                        [
                            expiry.period_in_year(),
                            tenor.period_in_year(),
                            strike.value(),
                        ],
                        (*expiry, *tenor, strike.clone()),
                    ));
                }
            }
        }
        PreparedGrid::new(nodes)
    }

    /// Sets the policy for queries outside expiry, tenor, or smile slices.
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

    /// Returns the market index associated with the volatility cube.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }
}

impl<T: BilinearValue> VolatilityCube<T> for InterpolatedVolatilityCube<T> {
    fn volatility_from_period(&self, expiry: Period, maturity: Period, key: f64) -> Result<T> {
        let grid = self.grid.get_or_init(|| self.prepare_grid());
        let volatility = grid.as_ref().and_then(|grid| {
            grid.interpolate(
                [expiry.period_in_year(), maturity.period_in_year(), key],
                self.extrapolation_policy,
                |(expiry, tenor, strike)| self.points.get(expiry)?.get(tenor)?.get(strike).copied(),
            )
        });
        volatility.ok_or_else(|| {
            QSError::InterpolationErr(format!(
                "Could not trilinearly interpolate volatility for expiry {expiry}, maturity {maturity} and key {key} on {}",
                self.market_index,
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

impl Pillars<Recorded> for InterpolatedVolatilityCube<Recorded> {
    /// Returns the labelled inputs used to report market sensitivities.
    fn pillars(&self) -> Option<Vec<(String, &Recorded)>> {
        self.labels.as_ref().map(|labels| {
            labels
                .iter()
                .zip(
                    self.points
                        .values()
                        .flat_map(|t| t.values().flat_map(|m| m.values())),
                )
                .map(|(label, value)| (label.clone(), value))
                .collect()
        })
    }

    fn pillar_labels(&self) -> Option<Vec<String>> {
        self.labels.clone()
    }

    /// Registers current labelled market pillars as independent compiler inputs.
    fn register_pillars(&mut self) {
        for t in self.points.values_mut() {
            for m in t.values_mut() {
                for value in m.values_mut() {
                    value.register_input();
                }
            }
        }
    }
}

impl ADVolatilityCubeElement for InterpolatedVolatilityCube<Recorded> {
    fn clone_cube(&self) -> Result<SharedElement<dyn ADVolatilityCubeElement>> {
        let mut market = self.clone();
        for value in market
            .points
            .values_mut()
            .flat_map(|values| values.values_mut())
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
        ad::Recorded,
        indices::marketindex::MarketIndex,
        math::interpolation::extrapolation::ExtrapolationPolicy,
        time::{date::Date, enums::TimeUnit, period::Period},
        volatility::{
            volatilitycube::VolatilityCube,
            volatilityindexing::{F64Key, SmileType, VolatilityType},
        },
    };

    use super::InterpolatedVolatilityCube;

    fn build_cube_f64() -> InterpolatedVolatilityCube<f64> {
        // 2 expiries × 2 tenors × 2 strikes
        let mut points = BTreeMap::new();
        for (exp_n, exp_unit) in [(6, TimeUnit::Months), (12, TimeUnit::Months)] {
            let mut tenor_map = BTreeMap::new();
            for (ten_n, ten_unit) in [(1, TimeUnit::Years), (5, TimeUnit::Years)] {
                let exp_y = Period::new(exp_n, exp_unit).period_in_year();
                let ten_y = Period::new(ten_n, ten_unit).period_in_year();
                // v = 0.20 + 0.02*exp_y + 0.01*ten_y + 0.001*strike
                let smile = BTreeMap::from([
                    (
                        F64Key::new(0.02),
                        0.20 + 0.02 * exp_y + 0.01 * ten_y + 0.001 * 0.02,
                    ),
                    (
                        F64Key::new(0.05),
                        0.20 + 0.02 * exp_y + 0.01 * ten_y + 0.001 * 0.05,
                    ),
                ]);
                tenor_map.insert(Period::new(ten_n, ten_unit), smile);
            }
            points.insert(Period::new(exp_n, exp_unit), tenor_map);
        }

        InterpolatedVolatilityCube::new(
            Date::new(2025, 1, 1),
            MarketIndex::SOFR,
            points,
            VolatilityType::Black,
            SmileType::Strike,
        )
    }

    #[test]
    fn cube_interpolates_interior_f64() {
        let cube = build_cube_f64();
        let vol = cube
            .volatility_from_period(
                Period::new(9, TimeUnit::Months),
                Period::new(3, TimeUnit::Years),
                0.035,
            )
            .expect("cube interpolation should work");
        // v = 0.20 + 0.02*0.75 + 0.01*3.0 + 0.001*0.035 = 0.245035
        assert!((vol - 0.245_035).abs() < 1e-10, "got {vol}");
    }

    /// Checks cube interpolates interior recorded.
    #[test]
    fn cube_interpolates_interior_recorded() {
        let f64_cube = build_cube_f64();
        // rebuild with Recorded values
        let mut points = BTreeMap::new();
        for (exp, tenor_map) in f64_cube.points.iter() {
            let mut dm = BTreeMap::new();
            for (tenor, smile) in tenor_map {
                let ds: BTreeMap<F64Key, Recorded> = smile
                    .iter()
                    .map(|(k, v)| (k.clone(), Recorded::from(*v)))
                    .collect();
                dm.insert(*tenor, ds);
            }
            points.insert(*exp, dm);
        }

        let cube = InterpolatedVolatilityCube::new(
            Date::new(2025, 1, 1),
            MarketIndex::SOFR,
            points,
            VolatilityType::Black,
            SmileType::Strike,
        );

        let vol = cube
            .volatility_from_period(
                Period::new(9, TimeUnit::Months),
                Period::new(3, TimeUnit::Years),
                0.035,
            )
            .expect("cube interpolation Recorded");
        assert!((vol.value() - 0.245_035).abs() < 1e-10);
    }

    #[test]
    fn cube_out_of_grid_returns_error() {
        let cube = build_cube_f64();
        let vol = cube.volatility_from_period(
            Period::new(3, TimeUnit::Months),
            Period::new(3, TimeUnit::Years),
            0.035,
        );
        assert!(vol.is_err());
    }

    #[test]
    fn cube_reproduces_quoted_nodes_including_upper_boundaries() {
        let cube = build_cube_f64();
        for (expiry, tenors) in &cube.points {
            for (tenor, smile) in tenors {
                for (key, expected) in smile {
                    let actual = cube
                        .volatility_from_period(*expiry, *tenor, key.value())
                        .expect("quoted cube node");
                    assert!((actual - expected).abs() < 1e-12);
                }
            }
        }
    }

    #[test]
    fn cube_supports_single_tenor_and_strike_with_explicit_flat_extrapolation() {
        let cube = InterpolatedVolatilityCube::new(
            Date::new(2025, 1, 1),
            MarketIndex::SOFR,
            BTreeMap::from([
                (
                    Period::new(6, TimeUnit::Months),
                    BTreeMap::from([(
                        Period::new(5, TimeUnit::Years),
                        BTreeMap::from([(F64Key::new(0.03), 0.20)]),
                    )]),
                ),
                (
                    Period::new(1, TimeUnit::Years),
                    BTreeMap::from([(
                        Period::new(5, TimeUnit::Years),
                        BTreeMap::from([(F64Key::new(0.03), 0.30)]),
                    )]),
                ),
            ]),
            VolatilityType::Black,
            SmileType::Strike,
        );
        let expiry = Period::new(9, TimeUnit::Months);
        let tenor = Period::new(5, TimeUnit::Years);
        assert!(
            (cube
                .volatility_from_period(expiry, tenor, 0.03)
                .expect("single tenor/strike cube")
                - 0.25)
                .abs()
                < 1e-12
        );
        assert!(cube.volatility_from_period(expiry, tenor, 0.04).is_err());
        let cube = cube.with_extrapolation_policy(ExtrapolationPolicy::Flat);
        assert!(
            (cube
                .volatility_from_period(expiry, Period::new(10, TimeUnit::Years), 0.04)
                .expect("flat singleton axes")
                - 0.25)
                .abs()
                < 1e-12
        );
        assert!(
            (cube
                .volatility_from_period(Period::new(2, TimeUnit::Years), tenor, 0.03)
                .expect("flat expiry")
                - 0.30)
                .abs()
                < 1e-12
        );
    }
}
