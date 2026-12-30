//! Market observations requested from a simulation model.

use crate::{
    core::marketdatahandling::{
        discountrequest::DiscountRequest, forwardraterequest::ForwardRateRequest,
        fxrequest::FXRequest, pathdependentrequest::PathDependentRequest, spotrequest::SpotRequest,
    },
    time::date::Date,
};

/// Describes the market observations for one response on a simulated path.
///
/// Each category is optional. A consumer can request several observations
/// together and read them from the corresponding
/// [`SimulationResponse`](crate::simulations::SimulationResponse).
/// An optional expiration date limits the request to earlier evaluation dates.
#[derive(Default, Clone, PartialEq, Eq, Hash)]
pub struct SimulationRequest {
    /// The first date on which the request is inactive.
    expiration_date: Option<Date>,
    /// Discount factor request.
    discount_request: Option<DiscountRequest>,
    /// Forward rate request.
    forward_rate_request: Option<ForwardRateRequest>,
    /// FX rate request.
    fx_request: Option<FXRequest>,
    /// Spot observation request.
    spot_request: Option<SpotRequest>,
    /// Path-dependent observation request.
    path_dependent_request: Option<PathDependentRequest>,
}

impl SimulationRequest {
    /// Sets the first inactive simulation date. With `None` the request stays active.
    pub const fn set_expiration_date(&mut self, expiration_date: Option<Date>) {
        self.expiration_date = expiration_date;
    }

    /// Requests the discount factor for a payment date.
    #[must_use]
    pub fn with_discount_request(mut self, request: DiscountRequest) -> Self {
        self.set_discount_request(request);
        self
    }

    /// Sets the discount request once the consumer selects its discount curve.
    pub fn set_discount_request(&mut self, request: DiscountRequest) {
        self.discount_request = Some(request);
    }

    /// Returns the discount request, if specified.
    #[must_use]
    pub const fn discount_request(&self) -> Option<&DiscountRequest> {
        self.discount_request.as_ref()
    }

    /// Requests the forward rate for a fixing and accrual period.
    #[must_use]
    pub fn with_forward_rate_request(mut self, request: ForwardRateRequest) -> Self {
        self.forward_rate_request = Some(request);
        self
    }

    /// Returns the forward-rate request, if specified.
    #[must_use]
    pub const fn forward_rate_request(&self) -> Option<&ForwardRateRequest> {
        self.forward_rate_request.as_ref()
    }

    /// Requests the currency conversion for a payment.
    #[must_use]
    pub const fn with_fx_request(mut self, request: FXRequest) -> Self {
        self.fx_request = Some(request);
        self
    }

    /// Returns the FX request, if specified.
    #[must_use]
    pub const fn fx_request(&self) -> Option<&FXRequest> {
        self.fx_request.as_ref()
    }

    /// Requests the spot value on an observation date.
    #[must_use]
    pub fn with_spot_request(mut self, request: SpotRequest) -> Self {
        self.spot_request = Some(request);
        self
    }

    /// Returns the spot request, if specified.
    #[must_use]
    pub const fn spot_request(&self) -> Option<&SpotRequest> {
        self.spot_request.as_ref()
    }

    /// Requests the observation over a sequence of dates.
    #[must_use]
    pub fn with_path_dependent_request(mut self, request: PathDependentRequest) -> Self {
        self.path_dependent_request = Some(request);
        self
    }

    /// Returns the path-dependent request, if specified.
    #[must_use]
    pub const fn path_dependent_request(&self) -> Option<&PathDependentRequest> {
        self.path_dependent_request.as_ref()
    }

    /// Returns whether the request is needed at `evaluation_date`.
    #[must_use]
    pub fn is_active_on(&self, evaluation_date: Date) -> bool {
        self.expiration_date
            .is_none_or(|expiration| evaluation_date < expiration)
    }
}
