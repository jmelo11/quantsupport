//! Oriented FX volatility surface adapter.
//!
//! Wraps a [`VolatilitySurfaceElement`](crate::core::elements::volatilitysurfaceelement::VolatilitySurfaceElement) and transparently applies the standard
//! FX parity transform when the requested pair orientation differs from the
//! stored (canonical) one.
//!
//! ## Vol-surface inversion symmetry
//!
//! Under the standard Black-76 / Garman–Kohlhagen framework the implied
//! volatility satisfies:
//!
//! ```text
//! σ_{Y/X}(T, K) = σ_{X/Y}(T, 1/K)
//! ```
//!
//! The adapter applies `K → 1/K` when the pair orientation is inverted with
//! respect to storage. Callers (instruments, pricers) never see the inversion.
//!
//! For a model smile such as SABR the forward is inverted too: the request
//! `(K, F)` on the reversed pair reads the stored surface at `(1/K, 1/F)`.
//!
//! This parity applies to unshifted Black absolute-strike surfaces.
//! [`OrientedFxVolSurface::volatility_with_forward`](crate::volatility::orientedfxvolsurface::OrientedFxVolSurface::volatility_with_forward)
//! rejects inverted queries on normal or shifted surfaces. The adapter does
//! not convert delta or log-moneyness grids; those conventions require
//! separate treatment.

use std::cell::Ref;

use crate::{
    ad::Recorded,
    core::elements::volatilitysurfaceelement::{
        ADVolatilitySurfaceElement, VolatilitySurfaceElement,
    },
    time::date::Date,
    utils::errors::{QSError, Result},
    volatility::volatilityindexing::VolatilityType,
};

/// An oriented view of an FX volatility surface.
///
/// When `inverted` is false this behaves as a transparent pass-through.
/// When `inverted` is true, strikes are reciprocated before querying the
/// underlying surface.
pub struct OrientedFxVolSurface<'a> {
    element: &'a VolatilitySurfaceElement,
    inverted: bool,
}

impl<'a> OrientedFxVolSurface<'a> {
    /// Creates a new oriented view.
    ///
    /// * `element` — the stored volatility surface element.
    /// * `inverted` — `true` when the requested pair orientation is the
    ///   inverse of the canonical (stored) one.
    #[must_use]
    pub const fn new(element: &'a VolatilitySurfaceElement, inverted: bool) -> Self {
        Self { element, inverted }
    }

    /// Returns the underlying element (in case callers need raw access).
    #[must_use]
    pub const fn element(&self) -> &'a VolatilitySurfaceElement {
        self.element
    }

    /// Whether the view applies the parity inversion.
    #[must_use]
    pub const fn is_inverted(&self) -> bool {
        self.inverted
    }

    /// Borrows the raw stored surface without applying the orientation transform.
    #[must_use]
    pub fn surface(&self) -> Ref<'_, dyn ADVolatilitySurfaceElement> {
        self.element.surface()
    }

    /// Returns the volatility for a given expiry date and strike,
    /// applying the parity transform when inverted.
    ///
    /// # Errors
    /// Propagates errors from the underlying surface.
    pub fn volatility_from_date(&self, expiry: Date, strike: f64) -> Result<Recorded> {
        let key = if self.inverted { 1.0 / strike } else { strike };
        self.element.surface().volatility_from_date(expiry, key)
    }

    /// Returns the volatility at `strike` for the requested pair, whose
    /// forward is `forward` at `expiry`, applying the parity transform to
    /// both strike and forward when inverted.
    ///
    /// # Errors
    /// Propagates errors from the underlying surface, and rejects inverted
    /// queries on surfaces that are not unshifted Black surfaces.
    pub fn volatility_with_forward(
        &self,
        expiry: Date,
        strike: f64,
        forward: Recorded,
    ) -> Result<Recorded> {
        let surface = self.element.surface();
        if !self.inverted {
            return surface.volatility_with_forward(expiry, strike, forward);
        }
        if surface.volatility_type() != VolatilityType::Black || surface.volatility_shift() != 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "FX volatility surface {} can be read for the inverted pair only when it holds unshifted Black volatilities",
                surface.market_index()
            )));
        }
        surface.volatility_with_forward(expiry, 1.0 / strike, 1.0 / forward)
    }

    /// Returns the volatility convention of the stored surface.
    #[must_use]
    pub fn volatility_type(&self) -> VolatilityType {
        self.element.surface().volatility_type()
    }

    /// Returns the Black displacement of the stored surface.
    #[must_use]
    pub fn volatility_shift(&self) -> f64 {
        self.element.surface().volatility_shift()
    }
}
