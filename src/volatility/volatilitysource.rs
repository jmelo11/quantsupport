//! Volatility as a function of time to expiry.
//!
//! Models query a [`TimeDependentVolatility`](crate::volatility::volatilitysource::TimeDependentVolatility)
//! source at a given time in years.
//!
//! - A [constant volatility](crate::volatility::volatilitysource::ConstantVolatility) applies to every expiry.
//! - A [piecewise-constant schedule](crate::volatility::volatilitysource::PiecewiseConstantVolatility)
//!   supplies a volatility for each time interval.
//! - A [surface lookup](crate::volatility::volatilitysource::SurfaceTermVolatility) holds the strike coordinate fixed
//!   and varies the expiry on the [volatility surface](crate::core::elements::volatilitysurfaceelement::VolatilitySurfaceElement).
//! - A [cube lookup](crate::volatility::volatilitysource::CubeTermVolatility) holds both tenor and strike coordinate
//!   fixed on the [volatility cube](crate::core::elements::volatilitycubelement::VolatilityCubeElement).
//!
//! [`VolatilitySourceConfiguration`](crate::volatility::volatilitysource::VolatilitySourceConfiguration)
//! selects a constant, surface or cube.
//! The builder looks up any required surface or cube in the
//! [market data store](crate::core::marketdatahandling::constructedelementstore::ConstructedElementStore) after construction.

use serde::{Deserialize, Serialize};

use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    core::{
        elements::{
            volatilitycubelement::VolatilityCubeElement,
            volatilitysurfaceelement::VolatilitySurfaceElement,
        },
        marketdatahandling::constructedelementstore::ConstructedElementStore,
    },
    indices::marketindex::MarketIndex,
    time::{enums::TimeUnit, period::Period},
    utils::errors::{QSError, Result},
};

/// Supplies a model's annualized volatility as a function of time.
///
/// The model determines the units. Lognormal models use a relative volatility,
/// while short-rate models such as Hull–White use an absolute rate volatility.
pub trait TimeDependentVolatility<T: Scalar> {
    /// Returns the volatility at time `t` in years from the reference date.
    ///
    /// # Errors
    /// Returns an error if the source cannot evaluate volatility at `t`.
    fn vol(&self, t: f64) -> Result<T>;
}

/// Rounds an option expiry in years to the nearest day on the volatility
/// grid, using the same tenor scale as [`Period::period_in_year`].
///
/// # Errors
/// Returns an error if `t` is negative or too large to represent.
pub fn period_from_year_fraction(t: f64) -> Result<Period> {
    let day = Period::new(1, TimeUnit::Days).period_in_year();
    let days = (t / day).round();
    if !(0.0..=f64::from(i32::MAX)).contains(&days) {
        return Err(QSError::InvalidValueErr(format!(
            "Cannot convert year fraction {t} into a period"
        )));
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(Period::new(days as i32, TimeUnit::Days))
}

/// A flat, time-independent volatility. Useful for debugging models without
/// market data, and as a simple configuration option.
#[derive(Clone, Copy, Debug)]
pub struct ConstantVolatility<T: Scalar> {
    value: T,
}

impl<T: Scalar> ConstantVolatility<T> {
    /// Creates a new constant volatility.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self { value }
    }
}

impl<T: Scalar> TimeDependentVolatility<T> for ConstantVolatility<T> {
    fn vol(&self, _t: f64) -> Result<T> {
        Ok(self.value)
    }
}

/// A piecewise-constant time-dependent volatility.
///
/// Each `(year_fraction, sigma)` entry applies from its year fraction onward;
/// the first entry also applies before its year fraction.
#[derive(Clone, Debug)]
pub struct PiecewiseConstantVolatility<T: Scalar> {
    schedule: Vec<(f64, T)>,
}

impl<T: Scalar> PiecewiseConstantVolatility<T> {
    /// Creates a new piecewise-constant volatility from a schedule of
    /// `(year_fraction, sigma)` pairs.
    ///
    /// # Errors
    /// Returns an error if the schedule is empty or not strictly increasing
    /// in time.
    pub fn new(schedule: Vec<(f64, T)>) -> Result<Self> {
        if schedule.is_empty() {
            return Err(QSError::InvalidValueErr(
                "PiecewiseConstantVolatility: schedule cannot be empty".into(),
            ));
        }
        if !schedule.windows(2).all(|w| w[0].0 < w[1].0) {
            return Err(QSError::InvalidValueErr(
                "PiecewiseConstantVolatility: schedule times must be strictly increasing".into(),
            ));
        }
        Ok(Self { schedule })
    }

    /// Iterates over `(year_fraction, sigma)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = &(f64, T)> {
        self.schedule.iter()
    }
}

impl<T: Scalar> TimeDependentVolatility<T> for PiecewiseConstantVolatility<T> {
    fn vol(&self, t: f64) -> Result<T> {
        let mut val = self.schedule[0].1;
        for &(ti, vi) in &self.schedule {
            if ti > t {
                break;
            }
            val = vi;
        }
        Ok(val)
    }
}

/// Term volatility sampled from a constructed volatility surface.
///
/// The surface is evaluated at a fixed smile key (strike, delta, or
/// log-moneyness depending on the surface's
/// [`SmileType`](crate::volatility::volatilityindexing::SmileType)).
///
/// `vol(t)` bilinearly interpolates the surface at expiry `t` (in years) and
/// the configured key.
/// Time is rounded to whole days. This samples implied term volatility;
/// it does not strip instantaneous/forward volatility for path evolution.
#[derive(Clone)]
pub struct SurfaceTermVolatility {
    element: VolatilitySurfaceElement,
    key: f64,
}

impl SurfaceTermVolatility {
    /// Creates a new surface-backed term volatility sampled at `key`.
    #[must_use]
    pub const fn new(element: VolatilitySurfaceElement, key: f64) -> Self {
        Self { element, key }
    }
}

impl TimeDependentVolatility<f64> for SurfaceTermVolatility {
    fn vol(&self, t: f64) -> Result<f64> {
        let period = period_from_year_fraction(t)?;
        Ok(self
            .element
            .surface()
            .volatility_from_period(period, self.key)?
            .value())
    }
}

impl TimeDependentVolatility<Recorded> for SurfaceTermVolatility {
    fn vol(&self, t: f64) -> Result<Recorded> {
        let period = period_from_year_fraction(t)?;
        self.element
            .surface()
            .volatility_from_period(period, self.key)
    }
}

/// Term volatility sampled from a constructed volatility cube at a fixed
/// underlying tenor and smile key.
///
/// `vol(t)` trilinearly interpolates the cube at expiry `t` (in years), the
/// configured tenor, and the configured key.
/// Time is rounded to whole days. This samples implied term volatility,
/// rather than converting total variance into instantaneous volatility.
#[derive(Clone)]
pub struct CubeTermVolatility {
    element: VolatilityCubeElement,
    tenor: Period,
    key: f64,
}

impl CubeTermVolatility {
    /// Creates a new cube-backed term volatility sampled at `tenor` and `key`.
    #[must_use]
    pub const fn new(element: VolatilityCubeElement, tenor: Period, key: f64) -> Self {
        Self {
            element,
            tenor,
            key,
        }
    }
}

impl TimeDependentVolatility<f64> for CubeTermVolatility {
    fn vol(&self, t: f64) -> Result<f64> {
        let period = period_from_year_fraction(t)?;
        Ok(self
            .element
            .cube()
            .volatility_from_period(period, self.tenor, self.key)?
            .value())
    }
}

impl TimeDependentVolatility<Recorded> for CubeTermVolatility {
    fn vol(&self, t: f64) -> Result<Recorded> {
        let period = period_from_year_fraction(t)?;
        self.element
            .cube()
            .volatility_from_period(period, self.tenor, self.key)
    }
}

/// Serde-enabled configuration for a direct volatility adapter.
///
/// ## JSON examples
/// ```json
/// { "Constant": { "value": 0.2 } }
/// { "Surface": { "market_index": "SOFR", "key": 0.03 } }
/// { "Cube": { "market_index": "SOFR", "tenor": "5Y", "key": 0.03 } }
/// ```
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum VolatilitySourceConfiguration {
    /// A flat volatility (useful for debugging).
    Constant {
        /// The constant volatility value.
        value: f64,
    },
    /// Sample a constructed volatility surface at a fixed smile key.
    Surface {
        /// Market index identifying the surface.
        market_index: MarketIndex,
        /// Smile key (strike, delta, or log-moneyness) to sample at.
        key: f64,
    },
    /// Sample a constructed volatility cube at a fixed tenor and smile key.
    Cube {
        /// Market index identifying the cube.
        market_index: MarketIndex,
        /// Underlying tenor to sample at.
        tenor: Period,
        /// Smile key (strike, delta, or log-moneyness) to sample at.
        key: f64,
    },
}

impl VolatilitySourceConfiguration {
    /// Resolves the configuration into a [`TimeDependentVolatility`] using the
    /// constructed elements store.
    ///
    /// # Errors
    /// Returns an error if the referenced surface or cube is missing from the
    /// constructed-element store.
    pub fn resolve(
        &self,
        store: &ConstructedElementStore,
    ) -> Result<Box<dyn TimeDependentVolatility<f64>>> {
        match self {
            Self::Constant { value } => Ok(Box::new(ConstantVolatility::new(*value))),
            Self::Surface { market_index, key } => {
                let element = store.volatility_surface(market_index).ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "Volatility surface not found for index {market_index}"
                    ))
                })?;
                Ok(Box::new(SurfaceTermVolatility::new(element.clone(), *key)))
            }
            Self::Cube {
                market_index,
                tenor,
                key,
            } => {
                let element = store.volatility_cube(market_index).ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "Volatility cube not found for index {market_index}"
                    ))
                })?;
                Ok(Box::new(CubeTermVolatility::new(
                    element.clone(),
                    *tenor,
                    *key,
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

    use super::{
        period_from_year_fraction, ConstantVolatility, CubeTermVolatility,
        PiecewiseConstantVolatility, SurfaceTermVolatility, TimeDependentVolatility,
        VolatilitySourceConfiguration,
    };
    use crate::{
        ad::recorded::Recorded,
        core::{
            elements::{
                volatilitycubelement::VolatilityCubeElement,
                volatilitysurfaceelement::VolatilitySurfaceElement,
            },
            marketdatahandling::constructedelementstore::ConstructedElementStore,
        },
        indices::marketindex::MarketIndex,
        time::{date::Date, enums::TimeUnit, period::Period},
        utils::errors::{QSError, Result},
        volatility::{
            cubes::interpolatedvolatilitycube::InterpolatedVolatilityCube,
            surfaces::interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            volatilityindexing::{F64Key, SmileType, VolatilityType},
        },
    };

    fn sample_surface_element() -> VolatilitySurfaceElement {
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
        VolatilitySurfaceElement::new(
            MarketIndex::Equity("SPX".to_string()),
            Rc::new(RefCell::new(surface)),
        )
    }

    fn sample_cube_element() -> VolatilityCubeElement {
        let mut points = BTreeMap::new();
        for (exp_n, exp_v) in [(6, 0.20), (12, 0.24)] {
            let mut tenor_map = BTreeMap::new();
            for ten_n in [1, 5] {
                let smile = BTreeMap::from([
                    (F64Key::new(0.02), Recorded::from(exp_v)),
                    (F64Key::new(0.05), Recorded::from(exp_v)),
                ]);
                tenor_map.insert(Period::new(ten_n, TimeUnit::Years), smile);
            }
            points.insert(Period::new(exp_n, TimeUnit::Months), tenor_map);
        }
        let cube = InterpolatedVolatilityCube::new(
            Date::new(2025, 1, 1),
            MarketIndex::SOFR,
            points,
            VolatilityType::Black,
            SmileType::Strike,
        );
        VolatilityCubeElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(cube)))
    }

    #[test]
    fn period_from_year_fraction_converts_days() -> Result<()> {
        assert_eq!(
            period_from_year_fraction(1.0)?,
            Period::new(365, TimeUnit::Days)
        );
        assert_eq!(
            period_from_year_fraction(0.5)?,
            Period::new(183, TimeUnit::Days)
        );
        assert!(period_from_year_fraction(-0.1).is_err());
        Ok(())
    }

    #[test]
    fn constant_volatility_is_flat() -> Result<()> {
        let vol = ConstantVolatility::new(0.2_f64);
        assert!((vol.vol(0.1)? - 0.2).abs() < 1e-15);
        assert!((vol.vol(10.0)? - 0.2).abs() < 1e-15);
        Ok(())
    }

    #[test]
    fn surface_term_volatility_samples_surface() -> Result<()> {
        let source = SurfaceTermVolatility::new(sample_surface_element(), 100.0);
        // t = 0.75y ≈ 9M: bilinear between 6M (0.25 at key 100) and 12M (0.28).
        let vol: f64 = TimeDependentVolatility::<f64>::vol(&source, 0.75)?;
        assert!((vol - 0.265).abs() < 5e-3, "got {vol}");
        let vol_ad: Recorded = TimeDependentVolatility::<Recorded>::vol(&source, 0.75)?;
        assert!((vol_ad.value() - vol).abs() < 1e-15);
        Ok(())
    }

    #[test]
    fn cube_term_volatility_samples_cube() -> Result<()> {
        let source = CubeTermVolatility::new(
            sample_cube_element(),
            Period::new(3, TimeUnit::Years),
            0.035,
        );
        // Flat 0.20 at 6M and 0.24 at 12M → ~0.22 at 9M.
        let vol: f64 = TimeDependentVolatility::<f64>::vol(&source, 0.75)?;
        assert!((vol - 0.22).abs() < 5e-3, "got {vol}");
        Ok(())
    }

    #[test]
    fn configuration_resolves_constant_surface_and_cube() -> Result<()> {
        let mut store = ConstructedElementStore::default();
        store.volatility_surfaces_mut().insert(
            MarketIndex::Equity("SPX".to_string()),
            sample_surface_element(),
        );
        store
            .volatility_cubes_mut()
            .insert(MarketIndex::SOFR, sample_cube_element());

        let constant = VolatilitySourceConfiguration::Constant { value: 0.3 };
        assert!((constant.resolve(&store)?.vol(1.0)? - 0.3).abs() < 1e-15);

        let surface = VolatilitySourceConfiguration::Surface {
            market_index: MarketIndex::Equity("SPX".to_string()),
            key: 100.0,
        };
        assert!((surface.resolve(&store)?.vol(0.75)? - 0.265).abs() < 5e-3);

        let cube = VolatilitySourceConfiguration::Cube {
            market_index: MarketIndex::SOFR,
            tenor: Period::new(3, TimeUnit::Years),
            key: 0.035,
        };
        assert!((cube.resolve(&store)?.vol(0.75)? - 0.22).abs() < 5e-3);
        Ok(())
    }

    #[test]
    fn configuration_resolve_errors() {
        let store = ConstructedElementStore::default();
        let missing = VolatilitySourceConfiguration::Surface {
            market_index: MarketIndex::SOFR,
            key: 0.03,
        };
        assert!(missing.resolve(&store).is_err());
    }

    #[test]
    fn configuration_serde_round_trip() -> Result<()> {
        let configs = [
            VolatilitySourceConfiguration::Constant { value: 0.2 },
            VolatilitySourceConfiguration::Surface {
                market_index: MarketIndex::SOFR,
                key: 0.03,
            },
            VolatilitySourceConfiguration::Cube {
                market_index: MarketIndex::SOFR,
                tenor: Period::new(5, TimeUnit::Years),
                key: 0.03,
            },
        ];
        for config in configs {
            let json = serde_json::to_string(&config)
                .map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
            let parsed: VolatilitySourceConfiguration =
                serde_json::from_str(&json).map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
            let round_trip = serde_json::to_string(&parsed)
                .map_err(|e| QSError::InvalidValueErr(e.to_string()))?;
            assert_eq!(json, round_trip);
        }
        Ok(())
    }

    #[test]
    fn piecewise_constant_volatility_lookup() -> Result<()> {
        let vol = PiecewiseConstantVolatility::new(vec![(0.0, 0.2_f64), (1.0, 0.3)])?;
        assert!((vol.vol(0.5)? - 0.2).abs() < 1e-15);
        assert!((vol.vol(1.0)? - 0.3).abs() < 1e-15);
        assert!((vol.vol(5.0)? - 0.3).abs() < 1e-15);
        assert!(PiecewiseConstantVolatility::<f64>::new(vec![]).is_err());
        assert!(PiecewiseConstantVolatility::new(vec![(1.0, 0.2_f64), (1.0, 0.3)]).is_err());
        Ok(())
    }
}
