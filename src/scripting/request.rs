/*
This file is part of QuantSupport's Rust rewrite and adaptation of the
derivatives scripting code written by Antoine Savine in 2018.

The original code is the strict intellectual property of Antoine Savine.

A license to use and alter the original code for personal and commercial
applications is freely granted to any person or company that purchased a copy
of the book:

Modern Computational Finance: Scripting for Derivatives and XVA
Jesper Andreasen and Antoine Savine
Wiley, 2018

This attribution and license notice must be preserved at the top of this file.
*/

//! Per-event market-data requests collected from a script.

use crate::core::marketdatahandling::marketrequesttypes::{
    discountrequest::DiscountRequest, forwardraterequest::ForwardRateRequest, fxrequest::FXRequest,
    spotrequest::SpotRequest,
};

/// Market data required to evaluate one scripted event.
///
/// The vectors preserve expression indexing order so generated responses can
/// be read directly by the scripting evaluators.
#[derive(Clone, Default)]
pub struct SimulationDataRequest {
    discounts: Vec<DiscountRequest>,
    forwards: Vec<ForwardRateRequest>,
    fx: Vec<FXRequest>,
    spots: Vec<SpotRequest>,
    requires_numeraire: bool,
}

impl SimulationDataRequest {
    /// Creates an empty request.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            discounts: Vec::new(),
            forwards: Vec::new(),
            fx: Vec::new(),
            spots: Vec::new(),
            requires_numeraire: false,
        }
    }

    /// Creates an empty request with capacity for each request category.
    #[must_use]
    pub fn with_capacity(discounts: usize, forwards: usize, fx: usize) -> Self {
        Self {
            discounts: Vec::with_capacity(discounts),
            forwards: Vec::with_capacity(forwards),
            fx: Vec::with_capacity(fx),
            spots: Vec::new(),
            requires_numeraire: false,
        }
    }

    /// Adds a discount-factor request.
    pub fn push_df(&mut self, request: DiscountRequest) {
        self.discounts.push(request);
    }

    /// Adds a forward-rate request.
    pub fn push_fwd(&mut self, request: ForwardRateRequest) {
        self.forwards.push(request);
    }

    /// Adds an FX request.
    pub fn push_fx(&mut self, request: FXRequest) {
        self.fx.push(request);
    }

    /// Adds an equity/asset spot request.
    pub fn push_spot(&mut self, request: SpotRequest) {
        self.spots.push(request);
    }

    /// Discount-factor requests in expression-index order.
    #[must_use]
    pub fn dfs(&self) -> &[DiscountRequest] {
        &self.discounts
    }

    /// Forward-rate requests in expression-index order.
    #[must_use]
    pub fn fwds(&self) -> &[ForwardRateRequest] {
        &self.forwards
    }

    /// FX requests in expression-index order.
    #[must_use]
    pub fn fxs(&self) -> &[FXRequest] {
        &self.fx
    }

    /// Spot requests in expression-index order.
    #[must_use]
    pub fn spots(&self) -> &[SpotRequest] {
        &self.spots
    }

    /// Marks the event as requiring reference-date discounting.
    pub const fn require_numeraire(&mut self) {
        self.requires_numeraire = true;
    }

    /// Returns whether the event contains a `pays` expression.
    #[must_use]
    pub const fn requires_numeraire(&self) -> bool {
        self.requires_numeraire
    }
}
