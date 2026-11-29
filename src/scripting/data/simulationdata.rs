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

use crate::utils::errors::{QSError, Result};

use crate::scripting::NumericType;
#[derive(Debug, Clone, PartialEq, Default)]
/// Market observations available while evaluating one scripted event.
pub struct SimulationData {
    numeraire: NumericType,
    dfs: Vec<NumericType>,
    fwds: Vec<NumericType>,
    fxs: Vec<NumericType>,
    spots: Vec<NumericType>,
    reporting_fx: Option<NumericType>,
}

impl SimulationData {
    /// Creates an event data set from its numeraire and indexed observations.
    pub fn new(
        numeraire: NumericType,
        dfs: Vec<NumericType>,
        fwds: Vec<NumericType>,
        fxs: Vec<NumericType>,
        spots: Vec<NumericType>,
    ) -> SimulationData {
        SimulationData {
            numeraire,
            dfs,
            fwds,
            fxs,
            spots,
            reporting_fx: None,
        }
    }

    /// Attaches the event's local-to-reporting conversion to captured payment PVs.
    pub fn with_reporting_fx(mut self, slot: Option<usize>) -> Result<Self> {
        self.reporting_fx = slot.map(|index| self.get_fx(index)).transpose()?;
        Ok(self)
    }

    /// Converts a local-currency payment PV into reporting currency at this event.
    pub fn reporting_value(&self, local: NumericType) -> NumericType {
        self.reporting_fx.map_or(local, |fx| local * fx)
    }

    /// Returns the event numeraire.
    pub fn numeraire(&self) -> NumericType {
        self.numeraire
    }

    /// Returns all indexed discount factors.
    pub fn dfs(&self) -> &[NumericType] {
        &self.dfs
    }

    /// Returns all indexed forward rates.
    pub fn fwds(&self) -> &[NumericType] {
        &self.fwds
    }

    /// Returns all indexed FX rates.
    pub fn fxs(&self) -> &[NumericType] {
        &self.fxs
    }

    /// Returns the discount factor at `index`.
    ///
    /// # Errors
    /// Returns an error when the index is outside the discount-factor vector.
    pub fn get_df(&self, index: usize) -> Result<NumericType> {
        self.dfs.get(index).cloned().ok_or_else(|| {
            QSError::NotFoundErr(format!(
                "discount factor at index {index}; scenario contains {} discount factor observations",
                self.dfs.len()
            ))
        })
    }

    /// Returns the forward rate at `index`.
    ///
    /// # Errors
    /// Returns an error when the index is outside the forward-rate vector.
    pub fn get_fwd(&self, index: usize) -> Result<NumericType> {
        self.fwds.get(index).cloned().ok_or_else(|| {
            QSError::NotFoundErr(format!(
                "forward rate at index {index}; scenario contains {} forward rate observations",
                self.fwds.len()
            ))
        })
    }
    /// Returns the FX rate at `index`.
    ///
    /// # Errors
    /// Returns an error when the index is outside the FX-rate vector.
    pub fn get_fx(&self, index: usize) -> Result<NumericType> {
        self.fxs.get(index).cloned().ok_or_else(|| {
            QSError::NotFoundErr(format!(
                "FX rate at index {index}; scenario contains {} FX rate observations",
                self.fxs.len()
            ))
        })
    }

    /// Returns all indexed spot observations.
    pub fn spots(&self) -> &[NumericType] {
        &self.spots
    }

    /// Returns the spot observation at `index`.
    ///
    /// # Errors
    /// Returns an error when the index is outside the spot vector.
    pub fn get_spot(&self, index: usize) -> Result<NumericType> {
        self.spots.get(index).cloned().ok_or_else(|| {
            QSError::NotFoundErr(format!(
                "spot at index {index}; scenario contains {} spot observations",
                self.spots.len()
            ))
        })
    }
}

/// Chronological market data supplied to every event in one simulated path.
pub type SimulationPath = Vec<SimulationData>;
