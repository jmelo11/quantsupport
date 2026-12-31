//! Contingent payments and their valuation on simulated market paths.

/// Defines how a claim computes its payoff from market observations.
pub mod claimevaluationstrategy;
/// Describes a dated payment and the observations required to value it.
pub mod contingentclaim;
/// Builds individual claims and converts financial instruments into collections of claims.
pub mod makecontingentclaim;
