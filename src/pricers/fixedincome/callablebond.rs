//! Common model preparation for bond engines with issuer exercise.

use super::bondpricer::BondState;
use crate::{
    ad::{recorded::Recorded, scalar::Scalar},
    core::{
        marketdatahandling::{
            constructedelementrequest::ConstructedElementRequest,
            marketdata::{MarketData, MarketDataProvider, MarketDataRequest},
        },
        pricerconfiguration::{InstrumentType, PricerConfiguration, TimeGridConfiguration},
    },
    indices::marketindex::MarketIndex,
    instruments::fixedincome::bondterms::BondTerms,
    models::hullwhite::parameters::HullWhiteParameters,
    utils::errors::{QSError, Result},
    volatility::calibration::modelcalibration::CalibrationSource,
};

/// Short-rate dynamics and time discretization for issuer exercise.
pub(super) struct CallableBondModel<T: Scalar> {
    parameters: HullWhiteParameters<T>,
    time_grid: TimeGridConfiguration,
}

impl<T: Scalar> CallableBondModel<T> {
    /// Returns the mean reversion and calibrated volatility schedule.
    pub const fn parameters(&self) -> &HullWhiteParameters<T> {
        &self.parameters
    }

    /// Returns the time grid aligned to the model's calibration convention.
    pub const fn time_grid(&self) -> TimeGridConfiguration {
        self.time_grid
    }
}

impl CallableBondModel<f64> {
    /// Rebuilds Hull-White parameters from market pillars for differentiable callable-bond valuation.
    pub fn ad_model(&self, market: &MarketData) -> Result<CallableBondModel<Recorded>> {
        Ok(CallableBondModel {
            parameters: self.parameters.ad_parameters(market)?,
            time_grid: self.time_grid,
        })
    }

    /// Loads and validates the context pricer configuration for the bond family.
    pub fn pricer_configuration(
        instrument_type: InstrumentType,
        context: &impl MarketDataProvider,
    ) -> Result<PricerConfiguration> {
        let market = context.handle_request(
            &MarketDataRequest::default().with_pricer_configuration_request(vec![instrument_type]),
        )?;
        let configuration = market
            .pricer_configurations()
            .get(&instrument_type)
            .cloned()
            .ok_or_else(|| {
                QSError::NotFoundErr(format!(
                    "Pricer configuration not found for {instrument_type:?}"
                ))
            })?;
        configuration.validate()?;
        Ok(configuration)
    }

    /// Loads contractual and calibration data, resolves Hull-White parameters and aligns the time grid.
    pub fn prepare(
        trade: &impl BondTerms<Recorded>,
        index: &MarketIndex,
        context: &impl MarketDataProvider,
        configuration: &PricerConfiguration,
        mut time_grid: TimeGridConfiguration,
    ) -> Result<(MarketData, Self)> {
        let model = configuration.model(index).cloned().ok_or_else(|| {
            QSError::NotFoundErr(format!("Bond pricing model not found for index {index}"))
        })?;
        let mut parameters = HullWhiteParameters::new(model)?;
        let mut request = BondState::contractual_market_request(
            trade,
            Some(index),
            context.evaluation_date(),
            context.anchor_fixings(),
            None,
        )?
        .with_pricer_configuration_request(vec![configuration.instrument_type()]);
        if let Some(calibration) = parameters.calibration_request() {
            let mut elements = request
                .constructed_elements_request()
                .cloned()
                .unwrap_or_default();
            let (index, volatility) = match calibration.source() {
                CalibrationSource::Surface { market_index } => (
                    market_index,
                    ConstructedElementRequest::VolatilitySurface {
                        market_index: market_index.clone(),
                    },
                ),
                CalibrationSource::Cube { market_index } => (
                    market_index,
                    ConstructedElementRequest::VolatilityCube {
                        market_index: market_index.clone(),
                    },
                ),
            };
            elements.push(volatility);
            let curve_requested = elements.iter().any(|element| {
                matches!(
                    element,
                    ConstructedElementRequest::DiscountCurve { market_index }
                        if market_index == index
                )
            });
            if !curve_requested {
                elements.push(ConstructedElementRequest::DiscountCurve {
                    market_index: index.clone(),
                });
            }
            request = request
                .with_constructed_elements_request(elements)
                .with_calibration_request(calibration);
        }
        let market = context.handle_request(&request)?;
        parameters.resolve_calibration(&market, index)?;
        if let Some(day_counter) = parameters.day_counter() {
            time_grid = TimeGridConfiguration::new(
                time_grid.steps_per_year(),
                time_grid.max_steps(),
                day_counter,
            );
        }
        Ok((
            market,
            Self {
                parameters,
                time_grid,
            },
        ))
    }
}
