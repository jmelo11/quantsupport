use std::cell::{Ref, RefMut};

use crate::{
    ad::Recorded,
    core::{marketdatahandling::constructedelementstore::SharedElement, pillars::Pillars},
    indices::marketindex::MarketIndex,
    utils::errors::{QSError, Result},
    volatility::volatilitysurface::VolatilitySurface,
};

/// [`ADVolatilitySurfaceElement`] is a trait to identify AD-enable volatility surfaces.
pub trait ADVolatilitySurfaceElement:
    VolatilitySurface<Recorded> + Pillars<Recorded> + Send + Sync
{
    /// Copies numeric inputs into an independent volatility market with detached AD nodes.
    ///
    /// # Errors
    /// Returns an error when the concrete volatility market cannot be copied.
    fn clone_surface(&self) -> Result<SharedElement<dyn ADVolatilitySurfaceElement>> {
        Err(QSError::InvalidValueErr(
            "This volatility market does not support owned copies".into(),
        ))
    }
}

/// [`VolatilitySurfaceElement`] is a handle to a particular [`ADVolatilitySurfaceElement`].
#[derive(Clone)]
pub struct VolatilitySurfaceElement {
    market_index: MarketIndex,
    surface: SharedElement<dyn ADVolatilitySurfaceElement>,
}

impl VolatilitySurfaceElement {
    /// Creates a new [`VolatilitySurfaceElement`] with the specified market index and surface.
    #[must_use]
    pub fn new(
        market_index: MarketIndex,
        surface: SharedElement<dyn ADVolatilitySurfaceElement>,
    ) -> Self {
        Self {
            market_index,
            surface,
        }
    }
    /// Returns the market index associated with the volatility surface element.
    #[must_use]
    pub const fn market_index(&self) -> &MarketIndex {
        &self.market_index
    }

    /// Returns the shared surface. Drop this guard before pricing so the
    /// pricer can register the volatility pillars.
    #[must_use]
    pub fn surface(&self) -> Ref<'_, dyn ADVolatilitySurfaceElement> {
        self.surface.borrow()
    }

    pub(crate) fn try_register_pillars(&self) -> Result<()> {
        super::register_shared_pillars(&self.surface, &self.market_index, "volatility surface")
    }

    /// Returns a mutable reference to the surface associated with the volatility surface element.
    #[must_use]
    pub fn surface_mut(&mut self) -> RefMut<'_, dyn ADVolatilitySurfaceElement> {
        self.surface.borrow_mut()
    }
}
