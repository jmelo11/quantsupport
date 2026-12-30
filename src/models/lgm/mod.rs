mod bondpricing;

/// Defines the Gaussian rate, FX and equity components used by the LGM market model.
pub mod lgmcomponents;
/// Generates correlated market paths and resolves their requested observations.
pub mod lgmmarketmodel;
/// Resolves opening curves and fits Gaussian parameters for a joint rate model.
pub mod lgmmarketmodelbuilder;
