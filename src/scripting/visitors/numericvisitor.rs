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

use std::cell::RefCell;

use crate::{
    scripting::{
        data::simulationdata::SimulationData,
        nodes::{
            node::{Node, PaysData},
            traits::NodeConstVisitor,
        },
        NumericType,
    },
    utils::errors::{QSError, Result},
};

/// Arithmetic shared by ordinary and smoothed evaluation. Each visitor still
/// dispatches its own children so nested conditionals retain their semantics.
pub trait NumericVisitor: NodeConstVisitor<Output = Result<()>> {
    fn numbers(&self) -> &RefCell<Vec<NumericType>>;

    fn observe(
        &self,
        index: Option<usize>,
        name: &str,
        lookup: impl FnOnce(usize) -> Result<NumericType>,
    ) -> Result<()> {
        let index = index.ok_or_else(|| QSError::ValueNotSetErr(format!("{name} not indexed")))?;
        let value = lookup(index)?;
        self.numbers().borrow_mut().push(value);
        Ok(())
    }

    fn visit_all(&self, children: &[Node]) -> Result<()> {
        children
            .iter()
            .try_for_each(|child| self.const_visit(child))
    }

    fn pop_number(&self) -> Result<NumericType> {
        self.numbers()
            .borrow_mut()
            .pop()
            .ok_or_else(|| QSError::EvaluationErr("expected a numeric script operand".into()))
    }

    fn unary(
        &self,
        children: &[Node],
        operation: impl FnOnce(NumericType) -> NumericType,
    ) -> Result<()> {
        self.visit_all(children)?;
        let operand = self.pop_number()?;
        self.numbers().borrow_mut().push(operation(operand));
        Ok(())
    }

    fn operands(&self, children: &[Node]) -> Result<(NumericType, NumericType)> {
        self.visit_all(children)?;
        let right = self.pop_number()?;
        let left = self.pop_number()?;
        Ok((left, right))
    }

    fn binary(
        &self,
        children: &[Node],
        operation: impl FnOnce(NumericType, NumericType) -> NumericType,
    ) -> Result<()> {
        let (left, right) = self.operands(children)?;
        self.numbers().borrow_mut().push(operation(left, right));
        Ok(())
    }

    fn evaluate_fif(&self, children: &[Node]) -> Result<()> {
        self.visit_all(children)?;
        let smoothing_width = self.pop_number()?;
        let value_if_negative = self.pop_number()?;
        let value_if_positive = self.pop_number()?;
        let trigger = self.pop_number()?;

        // Observing a path-dependent width also forces strict native traces
        // to fall back to per-path evaluation, preserving this validation.
        let width = smoothing_width.value();
        if !width.is_finite() || width <= 0.0 {
            return Err(QSError::InvalidValueErr(format!(
                "fif requires a finite positive smoothing width, got {width}"
            )));
        }
        let half_width = smoothing_width * 0.5;
        let distance_in_band = (trigger + half_width)
            .min(smoothing_width)
            .max(NumericType::zero());
        let slope = (value_if_positive - value_if_negative) / smoothing_width;
        self.numbers()
            .borrow_mut()
            .push(value_if_negative + slope * distance_in_band);
        Ok(())
    }

    /// Discounts the payment, converts currencies when required, then divides
    /// by the numeraire before the evaluator applies the branch weight.
    fn payment_value(
        data: &PaysData,
        amount: NumericType,
        market: &SimulationData,
    ) -> Result<NumericType> {
        let discount_index = data
            .df_id()
            .ok_or_else(|| QSError::ValueNotSetErr("Pays not indexed".into()))?;
        let discounted = amount * market.get_df(discount_index)?;
        let converted = if data.currency().is_some() {
            let fx_index = data
                .spot_id()
                .ok_or_else(|| QSError::ValueNotSetErr("Pays FX not indexed".into()))?;
            discounted * market.get_fx(fx_index)?
        } else {
            discounted
        };
        Ok(converted / market.numeraire())
    }
}
