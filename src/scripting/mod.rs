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

//! Payoff scripting language.
//!
//! Scripts are parsed into an event stream, indexed into the library's
//! market-data request types, and evaluated against paths produced by the
//! existing [`MarketModel`](crate::xva::processors::marketmodel::MarketModel)
//! abstraction.

/// Provides the runtime market-data values supplied to scripts.
pub mod data;
/// Executes a prepared native program with the current market binding.
pub mod execution;
/// Builds scripted event schedules from terms resolved against a pricing context.
pub mod makescriptedproduct;
/// Provides the abstract syntax tree nodes and event streams.
pub mod nodes;
/// Tokenizes script source and parses it into an event stream.
pub mod parsing;
/// Converts dated payoff programs into contingent claims for valuation.
pub mod product;
/// Describes the market observations referenced by script events.
pub mod request;
/// Runs script events over market-model paths and reports their values, cashflows and sensitivities.
pub mod runtime;
/// Traverses the script syntax tree to prepare event metadata and evaluate payoffs.
pub mod visitors;
