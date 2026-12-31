//! Calibrates a forward volatility schedule to Black implied volatilities.

use std::str::FromStr;

use super::modelcalibration::{CalibrationSource, ModelCalibrationConfiguration};
use crate::{
    core::marketdatahandling::constructedelementstore::ConstructedElementStore,
    quotes::quote::QuoteDetails,
    time::{date::Date, daycounter::DayCounter, period::Period},
    utils::errors::{QSError, Result},
    volatility::{
        volatilityindexing::{Strike, VolatilityType},
        volatilitysource::PiecewiseConstantVolatility,
    },
};

/// Bootstraps a piecewise-constant forward volatility from Black implied vols.
///
/// The vols are read off a constructed surface or cube so that the total
/// variance at each quoted expiry is reproduced:
/// `∫₀^{T_i} σ(s)² ds = σ_impl(T_i)² T_i`.
///
/// The configuration's calibration basket selects surface or cube pillars
/// according to expiry, tenor, and strike. A common strike rule creates one
/// pillar for each selected expiry and tenor. This bootstrap receives no
/// forward curve, so it supports [`Strike::Absolute`] values. Curve-aware
/// calibrators such as Hull-White and LGM also resolve ATM and relative
/// moneyness against forward rates. This function supplies calibrated
/// volatility to lognormal models such as
/// [`BrownianMotion`](crate::models::brownianmotion::brownianmotionmodel::BrownianMotion).
///
/// # Errors
/// Returns an error if the surface/cube has not been constructed, if a quote
/// identifier lacks an option expiry or absolute strike, or if a forward
/// variance is negative (arbitrageable term structure).
pub fn bootstrap_black_term_volatility(
    configuration: &ModelCalibrationConfiguration,
    store: &ConstructedElementStore,
    reference_date: Date,
    day_counter: DayCounter,
) -> Result<PiecewiseConstantVolatility<f64>> {
    let quote_ids = configuration.resolve_instrument_ids(store)?;
    let mut seen_pillars: Vec<(Option<Period>, Option<Period>)> = Vec::new();
    let mut pillars: Vec<(f64, f64)> = Vec::with_capacity(quote_ids.len());
    for id in &quote_ids {
        let details = QuoteDetails::from_str(id)?;
        if matches!(details.vol_type(), Some(VolatilityType::Normal)) {
            return Err(QSError::InvalidValueErr(format!(
                "Black term-vol bootstrap requires Black (lognormal) vols, got a Normal \
                 quote: {id}"
            )));
        }
        let expiry = details.option_expiry().ok_or_else(|| {
            QSError::InvalidValueErr(format!("Calibration quote {id} has no option expiry"))
        })?;
        if configuration.strike().is_some() {
            let pillar = (details.option_expiry(), details.tenor());
            if seen_pillars.contains(&pillar) {
                continue;
            }
            seen_pillars.push(pillar);
        }
        let strike_spec = configuration.strike().or_else(|| details.strike());
        let key = match strike_spec {
            Some(Strike::Absolute(k)) => k,
            other => {
                return Err(QSError::InvalidValueErr(format!(
                    "Black term-vol bootstrap requires absolute strikes (no forward curve \
                     available to resolve moneyness), got {other:?} for {id}"
                )));
            }
        };
        let implied = match configuration.source() {
            CalibrationSource::Surface { market_index } => {
                let element = store.volatility_surface(market_index).ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "Volatility surface not found for index {market_index}"
                    ))
                })?;
                let surface = element.surface();
                if surface.volatility_type() == VolatilityType::Normal {
                    return Err(QSError::InvalidValueErr(format!(
                        "Black term-vol bootstrap requires a Black (lognormal) surface, but \
                         the surface for {market_index} is Normal"
                    )));
                }
                surface.volatility_from_period(expiry, key)?.value()
            }
            CalibrationSource::Cube { market_index } => {
                let tenor = details.tenor().ok_or_else(|| {
                    QSError::InvalidValueErr(format!(
                        "Calibration quote {id} has no tenor (required for cube lookup)"
                    ))
                })?;
                let element = store.volatility_cube(market_index).ok_or_else(|| {
                    QSError::NotFoundErr(format!(
                        "Volatility cube not found for index {market_index}"
                    ))
                })?;
                let cube = element.cube();
                if cube.volatility_type() == VolatilityType::Normal {
                    return Err(QSError::InvalidValueErr(format!(
                        "Black term-vol bootstrap requires a Black (lognormal) cube, but \
                         the cube for {market_index} is Normal"
                    )));
                }
                cube.volatility_from_period(expiry, tenor, key)?.value()
            }
        };
        let t = day_counter.year_fraction(reference_date, reference_date + expiry);
        if t <= 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "Calibration quote {id} has non-positive expiry {t}"
            )));
        }
        pillars.push((t, implied));
    }
    pillars.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut schedule = Vec::with_capacity(pillars.len());
    let mut prev_t = 0.0_f64;
    let mut prev_var = 0.0_f64;
    for (t, implied) in pillars {
        let dt = t - prev_t;
        if dt <= 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "Duplicate calibration expiry at t = {t}"
            )));
        }
        let total_var = implied * implied * t;
        let forward_var = total_var - prev_var;
        if forward_var < 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "Negative forward variance {forward_var} on ({prev_t}, {t}]"
            )));
        }
        schedule.push((prev_t, (forward_var / dt).sqrt()));
        prev_t = t;
        prev_var = total_var;
    }
    PiecewiseConstantVolatility::new(schedule)
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

    use super::bootstrap_black_term_volatility;
    use crate::{
        ad::recorded::Recorded,
        core::{
            elements::volatilitysurfaceelement::VolatilitySurfaceElement,
            marketdatahandling::constructedelementstore::ConstructedElementStore,
        },
        indices::marketindex::MarketIndex,
        time::{date::Date, daycounter::DayCounter, enums::TimeUnit, period::Period},
        utils::errors::Result,
        volatility::{
            calibration::modelcalibration::{CalibrationSource, ModelCalibrationConfiguration},
            surfaces::interpolatedvolatilitysurface::InterpolatedVolatilitySurface,
            volatilityindexing::{F64Key, SmileType, Strike, VolatilityType},
            volatilitysource::TimeDependentVolatility,
        },
    };

    fn term_surface_store_with_labels(
        six_month_volatility: f64,
        annual_volatility: f64,
        labels: &[String],
    ) -> ConstructedElementStore {
        let smile = |v: f64| {
            BTreeMap::from([
                (F64Key::new(0.0), Recorded::from(v)),
                (F64Key::new(0.10), Recorded::from(v)),
            ])
        };
        let mut points = BTreeMap::new();
        points.insert(
            Period::new(6, TimeUnit::Months),
            smile(six_month_volatility),
        );
        points.insert(Period::new(1, TimeUnit::Years), smile(annual_volatility));
        points.insert(Period::new(2, TimeUnit::Years), smile(annual_volatility));
        let surface = InterpolatedVolatilitySurface::new(
            Date::new(2025, 1, 1),
            MarketIndex::SOFR,
            points,
            VolatilityType::Black,
            SmileType::Strike,
        )
        .with_calibration_instrument_ids(labels);
        let mut store = ConstructedElementStore::default();
        store.volatility_surfaces_mut().insert(
            MarketIndex::SOFR,
            VolatilitySurfaceElement::new(MarketIndex::SOFR, Rc::new(RefCell::new(surface))),
        );
        store
    }

    fn term_surface_store(
        six_month_volatility: f64,
        annual_volatility: f64,
    ) -> ConstructedElementStore {
        let labels = vec![
            "CapletFloorlet_USD_SOFR_3M_6M_Absolute_0.045_Straddle_Black".to_string(),
            "CapletFloorlet_USD_SOFR_3M_1Y_Absolute_0.045_Straddle_Black".to_string(),
        ];
        term_surface_store_with_labels(six_month_volatility, annual_volatility, &labels)
    }

    fn bootstrap_configuration() -> ModelCalibrationConfiguration {
        ModelCalibrationConfiguration::new(CalibrationSource::Surface {
            market_index: MarketIndex::SOFR,
        })
    }

    #[test]
    fn bootstrap_flat_surface_gives_flat_forward_vol() -> Result<()> {
        let store = term_surface_store(0.20, 0.20);
        let vol = bootstrap_black_term_volatility(
            &bootstrap_configuration(),
            &store,
            Date::new(2025, 1, 1),
            DayCounter::Actual365,
        )?;
        assert!((vol.vol(0.25)? - 0.20).abs() < 1e-12);
        assert!((vol.vol(0.9)? - 0.20).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn bootstrap_reproduces_total_variance() -> Result<()> {
        let reference_date = Date::new(2025, 1, 1);
        let day_counter = DayCounter::Actual365;
        let store = term_surface_store(0.20, 0.25);
        let vol = bootstrap_black_term_volatility(
            &bootstrap_configuration(),
            &store,
            reference_date,
            day_counter,
        )?;

        let t1 = day_counter.year_fraction(
            reference_date,
            reference_date + Period::new(6, TimeUnit::Months),
        );
        let t2 = day_counter.year_fraction(
            reference_date,
            reference_date + Period::new(1, TimeUnit::Years),
        );

        // Cumulative variance from the piecewise forward vols must match the
        // implied total variance at each pillar.
        let sigma_1 = vol.vol(t1 / 2.0)?;
        let sigma_2 = vol.vol(f64::midpoint(t1, t2))?;
        let var_t1 = sigma_1 * sigma_1 * t1;
        let var_t2 = f64::mul_add(sigma_2 * sigma_2, t2 - t1, var_t1);
        assert!(f64::mul_add(0.20 * 0.20, -t1, var_t1).abs() < 1e-12);
        assert!(f64::mul_add(0.25 * 0.25, -t2, var_t2).abs() < 1e-12);
        assert!(sigma_2 > 0.25, "forward vol must exceed implied: {sigma_2}");
        Ok(())
    }

    #[test]
    fn bootstrap_rejects_negative_forward_variance() {
        let store = term_surface_store(0.30, 0.10);
        let result = bootstrap_black_term_volatility(
            &bootstrap_configuration(),
            &store,
            Date::new(2025, 1, 1),
            DayCounter::Actual365,
        );
        assert!(result.is_err());
    }

    #[test]
    fn bootstrap_strike_override_dedupes_pillars() -> Result<()> {
        // All available market quotes: several strikes per expiry.
        let all_ids: Vec<String> = ["6M", "1Y"]
            .iter()
            .flat_map(|expiry| {
                ["0.035", "0.045", "0.055"].iter().map(move |k| {
                    format!("CapletFloorlet_USD_SOFR_3M_{expiry}_Absolute_{k}_Straddle_Black")
                })
            })
            .collect();
        let store = term_surface_store_with_labels(0.20, 0.20, &all_ids);
        let source = CalibrationSource::Surface {
            market_index: MarketIndex::SOFR,
        };

        // Without a strike override, duplicate expiries are ambiguous.
        let ambiguous = ModelCalibrationConfiguration::new(source.clone());
        assert!(bootstrap_black_term_volatility(
            &ambiguous,
            &store,
            Date::new(2025, 1, 1),
            DayCounter::Actual365,
        )
        .is_err());

        // An absolute strike override collapses to one pillar per expiry.
        let config =
            ModelCalibrationConfiguration::new(source.clone()).with_strike(Strike::Absolute(0.045));
        let vol = bootstrap_black_term_volatility(
            &config,
            &store,
            Date::new(2025, 1, 1),
            DayCounter::Actual365,
        )?;
        assert_eq!(vol.iter().count(), 2);
        assert!((vol.vol(0.25)? - 0.20).abs() < 1e-12);

        // ATM/relative moneyness cannot be resolved without a forward curve.
        let atm_config = ModelCalibrationConfiguration::new(source).with_strike(Strike::ATM);
        assert!(bootstrap_black_term_volatility(
            &atm_config,
            &store,
            Date::new(2025, 1, 1),
            DayCounter::Actual365,
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn bootstrap_rejects_normal_vol_quotes() {
        let ids = vec![
            "CapletFloorlet_USD_SOFR_3M_6M_Absolute_0.045_Straddle_Normal".to_string(),
            "CapletFloorlet_USD_SOFR_3M_1Y_Absolute_0.045_Straddle_Normal".to_string(),
        ];
        let store = term_surface_store_with_labels(0.20, 0.20, &ids);
        let config = ModelCalibrationConfiguration::new(CalibrationSource::Surface {
            market_index: MarketIndex::SOFR,
        });
        let result = bootstrap_black_term_volatility(
            &config,
            &store,
            Date::new(2025, 1, 1),
            DayCounter::Actual365,
        );
        assert!(
            result.is_err(),
            "Normal vol quotes must be rejected by the Black bootstrap"
        );
    }
}
