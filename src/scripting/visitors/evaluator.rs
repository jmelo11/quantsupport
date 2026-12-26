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

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use std::{
    cell::RefCell,
    collections::HashMap,
    ops::{Add, AddAssign, Div, Mul, Sub, SubAssign},
};

use crate::{
    currencies::currency::Currency,
    scripting::{
        data::simulationdata::{SimulationData, SimulationPath},
        nodes::{
            event::EventStream,
            node::{
                ForEachData, IfData, IndexData, Node, NodeData, PaysData, SpotUnderlying, VarData,
            },
            traits::NodeConstVisitor,
        },
        NumericType,
    },
    time::{date::Date, daycounter::DayCounter},
};

/// Payment recorded by an evaluator when cashflow capture is enabled:
/// `(payment date, optional payment currency, undiscounted amount,
/// discounted numeraire-deflated value)`.
pub type CapturedCashflow = (Date, Option<Currency>, NumericType, NumericType);

/// A script variable can hold a different type after each assignment.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Boolean script value.
    Bool(bool),
    /// Numeric script value with automatic differentiation.
    Number(NumericType),
    /// String script value.
    String(String),
    /// Dynamically typed array value.
    Array(Vec<Value>),
    /// Uninitialized or invalid value.
    Null,
}

impl Add for Value {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => Value::Number(a + b),
            (Value::String(a), Value::String(b)) => Value::String(a + &b),
            _ => Value::Null,
        }
    }
}

impl AddAssign for Value {
    fn add_assign(&mut self, other: Self) {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => *a += b,
            (Value::String(a), Value::String(b)) => *a += &b,
            _ => (),
        }
    }
}

impl Sub for Value {
    type Output = Self;

    fn sub(self, other: Self) -> Self {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => Value::Number(a - b),
            _ => Value::Null,
        }
    }
}

impl SubAssign for Value {
    fn sub_assign(&mut self, other: Self) {
        if let (Value::Number(a), Value::Number(b)) = (self, other) {
            *a -= b;
        }
    }
}

impl Mul for Value {
    type Output = Self;

    fn mul(self, other: Self) -> Self {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => Value::Number(a * b),
            _ => Value::Null,
        }
    }
}

impl Div for Value {
    type Output = Self;

    fn div(self, other: Self) -> Self {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => Value::Number(a / b),
            _ => Value::Null,
        }
    }
}

/// Evaluates a payoff script along one simulated market path.
pub struct SingleScenarioEvaluator<'a> {
    variables: RefCell<Vec<Value>>,
    digit_stack: RefCell<Vec<NumericType>>,
    boolean_stack: RefCell<Vec<bool>>,
    string_stack: RefCell<Vec<String>>,
    array_stack: RefCell<Vec<Vec<Value>>>,
    is_lhs_variable: RefCell<bool>,
    lhs_variable: RefCell<Option<Node>>,
    simulation_path: Option<&'a SimulationPath>,
    current_event: RefCell<usize>,
    current_event_date: RefCell<Option<Date>>,
    valuation_date: Option<Date>,
    captured_payment_id: Option<usize>,
    captured_payment_value: RefCell<Option<NumericType>>,
    capture_cashflows: bool,
    captured_cashflows: RefCell<Vec<CapturedCashflow>>,
}

impl<'a> SingleScenarioEvaluator<'a> {
    /// Creates an evaluator without variables or a simulation path.
    pub fn new() -> Self {
        SingleScenarioEvaluator {
            variables: RefCell::new(Vec::new()),
            digit_stack: RefCell::new(Vec::new()),
            boolean_stack: RefCell::new(Vec::new()),
            string_stack: RefCell::new(Vec::new()),
            array_stack: RefCell::new(Vec::new()),
            is_lhs_variable: RefCell::new(false),
            lhs_variable: RefCell::new(None),
            simulation_path: None,
            current_event: RefCell::new(0),
            current_event_date: RefCell::new(None),
            valuation_date: None,
            captured_payment_id: None,
            captured_payment_value: RefCell::new(None),
            capture_cashflows: false,
            captured_cashflows: RefCell::new(Vec::new()),
        }
    }

    /// Supplies market observations for financial expressions.
    pub fn with_simulation_path(mut self, simulation_path: &'a SimulationPath) -> Self {
        self.simulation_path = Some(simulation_path);
        self
    }

    /// Initializes `n` runtime variable slots.
    pub fn with_variables(self, n: usize) -> Self {
        self.variables.borrow_mut().resize(n, Value::Null);
        self
    }

    /// Sets the active event index.
    pub fn with_current_event(self, event: usize) -> Self {
        *self.current_event.borrow_mut() = event;
        self
    }

    /// Excludes payments on or before this date while retaining earlier
    /// state-changing events. This is used when a script is valued inside an
    /// exposure simulation rather than priced at its original reference date.
    #[must_use]
    pub const fn with_valuation_date(mut self, valuation_date: Date) -> Self {
        self.valuation_date = Some(valuation_date);
        self
    }

    /// Captures the undiscounted amount produced by the indexed `pays` node.
    #[must_use]
    pub const fn with_payment_capture(mut self, payment_id: usize) -> Self {
        self.captured_payment_id = Some(payment_id);
        self
    }

    /// Returns the amount captured for the selected payment, if its branch ran.
    #[must_use]
    pub fn captured_payment_value(&self) -> Option<NumericType> {
        *self.captured_payment_value.borrow()
    }

    /// Records every executed payment's date, currency, and amounts.
    #[must_use]
    pub const fn with_cashflow_capture(mut self) -> Self {
        self.capture_cashflows = true;
        self
    }

    /// Returns the payments recorded while cashflow capture was enabled.
    #[must_use]
    pub fn captured_cashflows(&self) -> Vec<CapturedCashflow> {
        self.captured_cashflows.borrow().clone()
    }

    /// Returns market data for the active event.
    ///
    /// # Errors
    /// Returns an error if no simulation_path is set or the event index is invalid.
    pub fn current_market_data(&self) -> Result<&SimulationData> {
        let simulation_path = self.simulation_path.ok_or(QSError::ValueNotSetErr(
            "No simulation_path set".to_string(),
        ))?;
        simulation_path
            .get(*self.current_event.borrow())
            .ok_or_else(|| {
                QSError::NotFoundErr(format!(
                    "market data for script event {}; simulation path contains {} events",
                    self.current_event.borrow(),
                    simulation_path.len()
                ))
            })
    }

    /// Returns the active event index.
    pub fn current_event(&self) -> usize {
        *self.current_event.borrow_mut()
    }

    /// Replaces the active event index.
    pub fn set_current_event(&self, event: usize) {
        *self.current_event.borrow_mut() = event;
    }

    /// Returns a snapshot of runtime variables.
    pub fn variables(&self) -> Vec<Value> {
        self.variables.borrow_mut().clone()
    }

    /// Stores `val` in variable slot `idx`, extending storage if required.
    pub fn set_variable(&self, idx: usize, val: Value) {
        let mut vars = self.variables.borrow_mut();
        if idx >= vars.len() {
            vars.resize(idx + 1, Value::Null);
        }
        vars[idx] = val;
    }

    /// Returns a snapshot of the numeric evaluation stack.
    pub fn digit_stack(&self) -> Vec<NumericType> {
        self.digit_stack.borrow_mut().clone()
    }

    /// Returns a snapshot of the Boolean evaluation stack.
    pub fn boolean_stack(&self) -> Vec<bool> {
        self.boolean_stack.borrow_mut().clone()
    }
}

impl Default for SingleScenarioEvaluator<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// Arithmetic shared by ordinary and smoothed evaluation. Each visitor still
/// dispatches its own children so nested conditionals retain their semantics.
pub(super) trait NumericVisitor: NodeConstVisitor<Output = Result<()>> {
    fn numbers(&self) -> &RefCell<Vec<NumericType>>;

    fn market(&self) -> Result<&SimulationData>;

    fn observe(
        &self,
        index: Option<usize>,
        name: &str,
        lookup: impl FnOnce(&SimulationData, usize) -> Result<NumericType>,
    ) -> Result<()> {
        let index = index.ok_or_else(|| QSError::ValueNotSetErr(format!("{name} not indexed")))?;
        let value = lookup(self.market()?, index)?;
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
}

/// Discounts the payment, converts currencies when required, then divides
/// by the numeraire before the evaluator applies the branch weight.
pub(super) fn payment_value(
    data: &PaysData,
    amount: NumericType,
    market: &SimulationData,
) -> Result<NumericType> {
    let discount_index = data
        .df_id
        .ok_or_else(|| QSError::ValueNotSetErr("Pays not indexed".into()))?;
    let discounted = amount * market.get_df(discount_index)?;
    let converted = if data.currency.is_some() {
        let fx_index = data
            .spot_id
            .ok_or_else(|| QSError::ValueNotSetErr("Pays FX not indexed".into()))?;
        discounted * market.get_fx(fx_index)?
    } else {
        discounted
    };
    Ok(converted / market.numeraire())
}

impl NumericVisitor for SingleScenarioEvaluator<'_> {
    fn numbers(&self) -> &RefCell<Vec<NumericType>> {
        &self.digit_stack
    }

    fn market(&self) -> Result<&SimulationData> {
        self.current_market_data()
    }
}

impl SingleScenarioEvaluator<'_> {
    fn evaluate_variable(&self, node: &Node, data: &VarData) -> Result<()> {
        if *self.is_lhs_variable.borrow() {
            *self.lhs_variable.borrow_mut() = Some(node.clone());
            return Ok(());
        }
        let index = data.id.ok_or_else(|| {
            QSError::ValueNotSetErr(format!("Variable {} not indexed", data.name))
        })?;
        let variables = self.variables.borrow();
        match variables.get(index) {
            Some(Value::Number(value)) => self.digit_stack.borrow_mut().push(*value),
            Some(Value::Bool(value)) => self.boolean_stack.borrow_mut().push(*value),
            Some(Value::String(value)) => self.string_stack.borrow_mut().push(value.clone()),
            Some(Value::Array(values)) => self.array_stack.borrow_mut().push(values.clone()),
            Some(Value::Null) | None => {
                return Err(QSError::ValueNotSetErr(format!(
                    "Variable {} not initialized",
                    data.name
                )))
            }
        }
        Ok(())
    }

    fn evaluate_payment(&self, data: &PaysData) -> Result<()> {
        self.visit_all(&data.children)?;

        let amount = self.digit_stack.borrow_mut().pop().ok_or_else(|| {
            QSError::EvaluationErr("payment expression produced no numeric value".to_string())
        })?;

        let payment_date = data.date.or(*self.current_event_date.borrow());
        if self
            .valuation_date
            .zip(payment_date)
            .is_some_and(|(valuation_date, payment_date)| payment_date <= valuation_date)
        {
            self.digit_stack.borrow_mut().push(NumericType::zero());
            return Ok(());
        }

        if self.captured_payment_id == data.id {
            let mut captured = self.captured_payment_value.borrow_mut();
            *captured = Some(captured.map_or(amount, |value| value + amount));
        }

        let value = payment_value(data, amount, self.current_market_data()?)?;
        if self.capture_cashflows {
            if let Some(date) = payment_date {
                self.captured_cashflows
                    .borrow_mut()
                    .push((date, data.currency, amount, value));
            }
        }

        self.digit_stack.borrow_mut().push(value);
        Ok(())
    }

    fn evaluate_year_fraction(&self, data: &NodeData) -> Result<()> {
        self.visit_all(&data.children)?;

        let basis_str = self.string_stack.borrow_mut().pop().unwrap();
        let end_str = self.string_stack.borrow_mut().pop().unwrap();
        let start_str = self.string_stack.borrow_mut().pop().unwrap();

        let start = Date::from_str(&start_str, "%Y-%m-%d")?;
        let end = Date::from_str(&end_str, "%Y-%m-%d")?;
        let basis = DayCounter::try_from(basis_str)?;
        let year_fraction = basis.year_fraction(start, end);
        self.digit_stack.borrow_mut().push(year_fraction.into());
        Ok(())
    }

    fn pop_value(&self) -> Result<Value> {
        if let Some(value) = self.boolean_stack.borrow_mut().pop() {
            Ok(Value::Bool(value))
        } else if let Some(value) = self.string_stack.borrow_mut().pop() {
            Ok(Value::String(value))
        } else if let Some(values) = self.array_stack.borrow_mut().pop() {
            Ok(Value::Array(values))
        } else {
            self.pop_number().map(Value::Number)
        }
    }

    fn assignment(&self, data: &NodeData) -> Result<(usize, Value)> {
        let [target, expression] = data.children.as_slice() else {
            return Err(QSError::EvaluationErr(
                "Expected assignment target and value".into(),
            ));
        };
        *self.is_lhs_variable.borrow_mut() = true;
        let target_result = self.const_visit(target);
        *self.is_lhs_variable.borrow_mut() = false;
        target_result?;
        let Some(Node::Variable(variable)) = self.lhs_variable.borrow_mut().take() else {
            return Err(QSError::EvaluationErr("Invalid assignment target".into()));
        };
        let index = variable.id.ok_or_else(|| {
            QSError::ValueNotSetErr(format!("Variable {} not indexed", variable.name))
        })?;
        self.const_visit(expression)?;
        Ok((index, self.pop_value()?))
    }

    fn append_value(&self, data: &NodeData) -> Result<()> {
        let (index, value) = self.assignment(data)?;
        match &mut self.variables.borrow_mut()[index] {
            Value::Array(values) => values.push(value),
            slot @ Value::Null => *slot = Value::Array(vec![value]),
            _ => return Err(QSError::EvaluationErr("Append on non-array".into())),
        }
        Ok(())
    }

    fn evaluate_mean(&self, data: &NodeData) -> Result<()> {
        self.visit_all(&data.children)?;
        let array = self.array_stack.borrow_mut().pop().unwrap_or_default();
        let mut sum = NumericType::new(0.0);
        let mut count = 0.0;
        for value in array {
            if let Value::Number(number) = value {
                sum += number;
                count += 1.0;
            }
        }
        if count == 0.0 {
            return Err(QSError::EvaluationErr("mean of empty array".to_string()));
        }
        self.digit_stack.borrow_mut().push(sum / count);
        Ok(())
    }

    fn evaluate_std(&self, data: &NodeData) -> Result<()> {
        self.visit_all(&data.children)?;
        let array = self.array_stack.borrow_mut().pop().unwrap_or_default();
        let mut sum = NumericType::new(0.0);
        let mut count = 0.0;
        let mut numbers = Vec::new();
        for value in array {
            if let Value::Number(number) = value {
                sum += number;
                numbers.push(number);
                count += 1.0;
            }
        }
        if count == 0.0 {
            return Err(QSError::EvaluationErr("std of empty array".to_string()));
        }
        let mean = sum / count;
        let mut variance = NumericType::new(0.0);
        for number in numbers {
            let difference = number - mean;
            variance += difference * difference;
        }
        let deviation = (variance / count).sqrt();
        self.digit_stack.borrow_mut().push(deviation);
        Ok(())
    }

    fn evaluate_range(&self, data: &NodeData) -> Result<()> {
        let (start, end) = self.operands(&data.children)?;
        let range = (start.value().round() as i64)..=(end.value().round() as i64);
        self.array_stack.borrow_mut().push(
            range
                .map(|value| Value::Number((value as f64).into()))
                .collect(),
        );
        Ok(())
    }

    fn evaluate_list(&self, data: &NodeData) -> Result<()> {
        let mut values = Vec::with_capacity(data.children.len());
        for child in &data.children {
            self.const_visit(child)?;
            values.push(self.pop_value()?);
        }
        self.array_stack.borrow_mut().push(values);
        Ok(())
    }

    fn evaluate_index(&self, data: &IndexData) -> Result<()> {
        self.visit_all(&data.children)?;
        self.const_visit(&data.index)?;
        let index_value = self.digit_stack.borrow_mut().pop().unwrap();
        let array = self.array_stack.borrow_mut().pop().unwrap_or_default();
        let index = index_value.value().round() as usize;
        if index >= array.len() {
            return Err(QSError::EvaluationErr(format!(
                "Array index {index} is out of bounds for {} elements",
                array.len()
            )));
        }
        match array[index].clone() {
            Value::Bool(value) => self.boolean_stack.borrow_mut().push(value),
            Value::Number(value) => self.digit_stack.borrow_mut().push(value),
            Value::String(value) => self.string_stack.borrow_mut().push(value),
            Value::Array(value) => self.array_stack.borrow_mut().push(value),
            Value::Null => self.array_stack.borrow_mut().push(Vec::new()),
        }
        Ok(())
    }

    fn evaluate_loop(&self, data: &ForEachData) -> Result<()> {
        self.const_visit(&data.node)?;
        let array = self.array_stack.borrow_mut().pop().unwrap_or_default();
        let index = data.id.ok_or(QSError::ValueNotSetErr(
            "Loop variable not indexed".to_string(),
        ))?;
        for value in array {
            self.set_variable(index, value);
            self.visit_all(&data.children)?;
        }
        Ok(())
    }

    fn combine_conditions(
        &self,
        children: &[Node],
        operation: impl FnOnce(bool, bool) -> bool,
    ) -> Result<()> {
        self.visit_all(children)?;
        let mut conditions = self.boolean_stack.borrow_mut();
        let right = conditions.pop().unwrap();
        let left = conditions.pop().unwrap();
        conditions.push(operation(left, right));
        Ok(())
    }

    fn compare(
        &self,
        children: &[Node],
        predicate: impl FnOnce(NumericType, NumericType) -> bool,
    ) -> Result<()> {
        let (left, right) = self.operands(children)?;
        self.boolean_stack.borrow_mut().push(predicate(left, right));
        Ok(())
    }

    fn evaluate_conditional(&self, data: &IfData) -> Result<()> {
        self.const_visit(&data.children[0])?;
        let condition = self.boolean_stack.borrow_mut().pop().unwrap();
        let first_else = data.first_else.unwrap_or(data.children.len());
        if condition {
            self.visit_all(&data.children[1..first_else])
        } else {
            self.visit_all(&data.children[first_else..])
        }
    }
}

impl NodeConstVisitor for SingleScenarioEvaluator<'_> {
    type Output = Result<()>;

    fn const_visit(&self, node: &Node) -> Self::Output {
        match node {
            Node::Base(data) | Node::UnaryPlus(data) => self.visit_all(&data.children),
            Node::Variable(data) => self.evaluate_variable(node, data),
            Node::Spot(data) => {
                self.observe(data.id, "Spot", |market, index| match &data.underlying {
                    SpotUnderlying::Fx { .. } => market.get_fx(index),
                    SpotUnderlying::Equity(_) => market.get_spot(index),
                })
            }
            Node::Df(data) => self.observe(data.id, "Df", SimulationData::get_df),
            Node::RateIndex(data) => self.observe(data.id, "RateIndex", SimulationData::get_fwd),
            Node::Pays(data) => self.evaluate_payment(data),
            Node::Constant(data) => {
                self.digit_stack.borrow_mut().push(data.const_value.into());
                Ok(())
            }
            Node::String(value) => {
                self.string_stack.borrow_mut().push(value.clone());
                Ok(())
            }
            Node::Add(data) => self.binary(&data.children, |left, right| left + right),
            Node::Subtract(data) => self.binary(&data.children, |left, right| left - right),
            Node::Multiply(data) => self.binary(&data.children, |left, right| left * right),
            Node::Divide(data) => self.binary(&data.children, |left, right| left / right),
            Node::Min(data) => self.binary(&data.children, NumericType::min),
            Node::Max(data) => self.binary(&data.children, NumericType::max),
            Node::Pow(data) => self.binary(&data.children, NumericType::pow_expr),
            Node::UnaryMinus(data) => self.unary(&data.children, |value| -value),
            Node::Exp(data) => self.unary(&data.children, NumericType::exp),
            Node::Ln(data) => self.unary(&data.children, NumericType::ln),
            Node::Fif(data) => self.evaluate_fif(&data.children),
            Node::Cvg(data) => self.evaluate_year_fraction(data),
            Node::Assign(data) => {
                let (index, value) = self.assignment(data)?;
                self.variables.borrow_mut()[index] = value;
                Ok(())
            }
            Node::Append(data) => self.append_value(data),
            Node::Mean(data) => self.evaluate_mean(data),
            Node::Std(data) => self.evaluate_std(data),
            Node::Range(data) => self.evaluate_range(data),
            Node::List(data) => self.evaluate_list(data),
            Node::Index(data) => self.evaluate_index(data),
            Node::ForEach(data) => self.evaluate_loop(data),
            Node::NotEqual(data) => self.compare(&data.children, |left, right| {
                (right - left).abs() >= f64::EPSILON
            }),
            Node::Equal(data) => self.compare(&data.children, |left, right| {
                (right - left).abs() < f64::EPSILON
            }),
            Node::Superior(data) => self.compare(&data.children, |left, right| left > right),
            Node::Inferior(data) => self.compare(&data.children, |left, right| left < right),
            Node::SuperiorOrEqual(data) => {
                self.compare(&data.children, |left, right| left >= right)
            }
            Node::InferiorOrEqual(data) => {
                self.compare(&data.children, |left, right| left <= right)
            }
            Node::And(data) => self.combine_conditions(&data.children, |left, right| left && right),
            Node::Or(data) => self.combine_conditions(&data.children, |left, right| left || right),
            Node::Not(data) => {
                self.visit_all(&data.children)?;

                let value = self.boolean_stack.borrow_mut().pop().unwrap();
                self.boolean_stack.borrow_mut().push(!value);

                Ok(())
            }
            Node::True => {
                self.boolean_stack.borrow_mut().push(true);
                Ok(())
            }
            Node::False => {
                self.boolean_stack.borrow_mut().push(false);
                Ok(())
            }
            Node::If(data) => self.evaluate_conditional(data),
        }
    }
}

impl<'a> SingleScenarioEvaluator<'a> {
    /// Evaluates every event and returns values keyed by variable name.
    ///
    /// # Errors
    /// Returns an error when an event expression cannot be evaluated.
    pub fn visit_events(
        &self,
        event_stream: &EventStream,
        var_indexes: &HashMap<String, usize>,
    ) -> Result<HashMap<String, Value>> {
        event_stream
            .events()
            .iter()
            .enumerate()
            .try_for_each(|(i, event)| -> Result<()> {
                self.set_current_event(i);
                *self.current_event_date.borrow_mut() = Some(event.event_date());
                self.const_visit(event.expr()).map_err(|error| {
                    error.context(format!(
                        "evaluating script event {i} dated {}",
                        event.event_date()
                    ))
                })?;
                Ok(())
            })?;
        let v = self.variables.borrow_mut();
        let mut map = HashMap::new();
        for (name, idx) in var_indexes.iter() {
            if let Some(v) = v.get(*idx) {
                map.insert(name.clone(), v.clone());
            }
        }
        Ok(map)
    }
}

/// Evaluates and averages an event stream over a collection of scenarios.
pub struct Evaluator<'a> {
    n_vars: usize,
    scenarios: &'a Vec<SimulationPath>,
}

impl<'a> Evaluator<'a> {
    /// Creates a multi-simulation_path evaluator with `n_vars` variable slots.
    pub fn new(n_vars: usize, scenarios: &'a Vec<SimulationPath>) -> Self {
        Evaluator { n_vars, scenarios }
    }

    /// Evaluates scenarios serially and averages numeric variables.
    ///
    /// # Errors
    /// Returns an error when any simulation_path cannot be evaluated.
    pub fn visit_events(
        &self,
        event_stream: &EventStream,
        var_indexes: &HashMap<String, usize>,
    ) -> Result<HashMap<String, Value>> {
        let tmp: Result<Vec<HashMap<String, Value>>> = self
            .scenarios
            .iter()
            .map(|simulation_path| {
                let evaluator = SingleScenarioEvaluator::new()
                    .with_variables(self.n_vars)
                    .with_simulation_path(simulation_path);

                evaluator.visit_events(event_stream, var_indexes)
            })
            .collect();

        let results = tmp?;

        // Combine results from all scenarios
        let n_scenarios = self.scenarios.len() as f64;
        let mut combined_results = HashMap::new();
        results.iter().for_each(|result| {
            result.iter().for_each(|(key, value)| {
                let entry = combined_results
                    .entry(key.clone())
                    .or_insert(Value::Number(NumericType::new(0.0)));
                if let (Value::Number(a), Value::Number(b)) = (entry, value) {
                    *a += *b / n_scenarios;
                }
            });
        });
        Ok(combined_results)
    }

    /// Evaluates scenarios with Rayon and averages numeric variables.
    ///
    /// # Errors
    /// Returns an error when any simulation_path cannot be evaluated.
    pub fn par_visit_events(
        &self,
        event_stream: &EventStream,
        var_indexes: &HashMap<String, usize>,
    ) -> Result<HashMap<String, Value>> {
        let tmp: Result<Vec<HashMap<String, Value>>> = self
            .scenarios
            .par_iter()
            .map(|simulation_path| {
                let evaluator = SingleScenarioEvaluator::new()
                    .with_variables(self.n_vars)
                    .with_simulation_path(simulation_path);

                evaluator.visit_events(event_stream, var_indexes)
            })
            .collect();

        let results = tmp?;

        // Combine results from all scenarios
        let n_scenarios = self.scenarios.len() as f64;
        let mut combined_results = HashMap::new();
        results.iter().for_each(|result| {
            result.iter().for_each(|(key, value)| {
                let entry = combined_results
                    .entry(key.clone())
                    .or_insert(Value::Number(NumericType::new(0.0)));
                if let (Value::Number(a), Value::Number(b)) = (entry, value) {
                    *a += *b / n_scenarios;
                }
            });
        });
        Ok(combined_results)
    }
}

#[cfg(test)]
use crate::scripting::{
    nodes::event::Event, nodes::traits::NodeVisitor, visitors::varindexer::VarIndexer,
};

#[cfg(test)]
mod node_tests {

    use super::*;

    #[test]
    fn binary_arithmetic_preserves_operand_order() {
        for (mut operation, left, right, expected) in [
            (Node::new_add(), 1.0, 1.0, 2.0),
            (Node::new_subtract(), 1.0, 1.0, 0.0),
            (Node::new_subtract(), 3.0, 5.0, -2.0),
            (Node::new_multiply(), 1.0, 2.0, 2.0),
            (Node::new_divide(), 4.0, 2.0, 2.0),
            (Node::new_min(), 1.0, 2.0, 1.0),
            (Node::new_max(), 1.0, 2.0, 2.0),
            (Node::new_pow(), 2.0, 3.0, 8.0),
        ] {
            operation.add_child(Node::new_constant(left));
            operation.add_child(Node::new_constant(right));
            let mut expression = Node::new_base();
            expression.add_child(operation);
            let evaluator = SingleScenarioEvaluator::new();
            evaluator.const_visit(&expression).unwrap();
            let result = evaluator.digit_stack().pop().unwrap().value();
            assert!(
                (result - expected).abs() < 1e-12,
                "{expression:?} gave {result}"
            );
        }
    }

    #[test]
    fn test_variable_assign_node() {
        let mut base = Node::new_base();

        let c1 = Node::new_constant(1.0);
        let v1 = Node::new_variable_with_id("x".to_string(), 0);

        let mut assign = Node::new_assign();
        assign.add_child(v1);
        assign.add_child(c1);

        base.add_child(assign);

        let evaluator = SingleScenarioEvaluator::new().with_variables(1);
        evaluator.const_visit(&base).unwrap();
        assert_eq!(
            evaluator.variables().pop().unwrap(),
            Value::Number(NumericType::new(1.0))
        );
    }

    #[test]
    fn test_assign_boolean() {
        let mut base = Node::new_base();

        let mut assign_x = Node::new_assign();
        assign_x.add_child(Node::new_variable_with_id("x".to_string(), 0));
        assign_x.add_child(Node::True);

        let mut assign_y = Node::new_assign();
        assign_y.add_child(Node::new_variable_with_id("y".to_string(), 1));
        assign_y.add_child(Node::False);

        let mut and_node = Node::new_and();
        and_node.add_child(Node::new_variable_with_id("x".to_string(), 0));
        and_node.add_child(Node::new_variable_with_id("y".to_string(), 1));

        let mut assign_z = Node::new_assign();
        assign_z.add_child(Node::new_variable_with_id("z".to_string(), 2));
        assign_z.add_child(and_node);

        base.add_child(assign_x);
        base.add_child(assign_y);
        base.add_child(assign_z);

        let evaluator = SingleScenarioEvaluator::new().with_variables(3);
        evaluator.const_visit(&base).unwrap();

        assert_eq!(evaluator.variables().get(0).unwrap(), &Value::Bool(true));
    }

    #[test]
    fn test_variable_use_node() {
        let mut base = Node::new_base();

        let c1 = Node::new_constant(1.0);
        let v1 = Node::new_variable_with_id("x".to_string(), 0);

        let mut add = Node::new_add();
        add.add_child(v1);
        add.add_child(c1);

        base.add_child(add);

        let evaluator = SingleScenarioEvaluator::new().with_variables(1);
        assert!(evaluator.const_visit(&base).is_err());
    }

    #[test]
    fn test_nested_expression() {
        let mut base = Node::new_base();

        let c1 = Node::new_constant(1.0);
        let c2 = Node::new_constant(2.0);

        let mut assign_x = Node::new_assign();
        assign_x.add_child(Node::new_variable_with_id("x".to_string(), 0));
        assign_x.add_child(c1);

        let mut assign_y = Node::new_assign();
        assign_y.add_child(Node::new_variable_with_id("y".to_string(), 1));
        assign_y.add_child(c2);

        let mut add = Node::new_add();
        add.add_child(Node::new_variable_with_id("x".to_string(), 0));
        add.add_child(Node::new_variable_with_id("y".to_string(), 1));

        let mut assign_z = Node::new_assign();
        assign_z.add_child(Node::new_variable_with_id("z".to_string(), 2));
        assign_z.add_child(add);

        base.add_child(assign_x);
        base.add_child(assign_y);
        base.add_child(assign_z);

        let evaluator = SingleScenarioEvaluator::new().with_variables(3);
        evaluator.const_visit(&base).unwrap();
        assert_eq!(
            evaluator.variables().pop().unwrap(),
            Value::Number(NumericType::new(3.0))
        );
    }

    #[test]
    fn comparisons_distinguish_strict_and_inclusive_boundaries() {
        for (mut comparison, left, right, expected) in [
            (Node::new_equal(), 1.0, 1.0, true),
            (Node::new_equal(), 1.0, 2.0, false),
            (Node::new_not_equal(), 1.0, 2.0, true),
            (Node::new_not_equal(), 1.0, 1.0, false),
            (Node::new_superior(), 2.0, 1.0, true),
            (Node::new_superior(), 1.0, 1.0, false),
            (Node::new_superior_or_equal(), 2.0, 1.0, true),
            (Node::new_superior_or_equal(), 1.0, 1.0, true),
            (Node::new_inferior(), 1.0, 2.0, true),
            (Node::new_inferior(), 1.0, 1.0, false),
            (Node::new_inferior_or_equal(), 1.0, 2.0, true),
            (Node::new_inferior_or_equal(), 1.0, 1.0, true),
        ] {
            comparison.add_child(Node::new_constant(left));
            comparison.add_child(Node::new_constant(right));
            let mut expression = Node::new_base();
            expression.add_child(comparison);
            let evaluator = SingleScenarioEvaluator::new();
            evaluator.const_visit(&expression).unwrap();
            assert_eq!(evaluator.boolean_stack(), [expected], "{expression:?}");
        }
    }

    #[test]
    fn test_and() {
        let mut base = Node::new_base();

        let c1 = Node::new_constant(1.0);
        let c2 = Node::new_constant(1.0);

        let mut equal_1 = Node::new_equal();
        equal_1.add_child(c1.clone());
        equal_1.add_child(c2.clone());

        let mut equal_2 = Node::new_equal();
        equal_2.add_child(c1.clone());
        equal_2.add_child(c2.clone());

        let mut and = Node::new_and();
        and.add_child(equal_1.clone());
        and.add_child(equal_2.clone());

        base.add_child(equal_1.clone());
        base.add_child(equal_2.clone());
        base.add_child(and);

        let evaluator = SingleScenarioEvaluator::new();
        evaluator.const_visit(&base).unwrap();
        assert_eq!(evaluator.boolean_stack().pop().unwrap(), true);
    }

    #[test]
    fn test_or() {
        let mut base = Node::new_base();

        let c1 = Node::new_constant(1.0);
        let c2 = Node::new_constant(1.0);

        let mut equal_1 = Node::new_equal();
        equal_1.add_child(c1.clone());
        equal_1.add_child(c2.clone());

        let mut equal_2 = Node::new_equal();
        equal_2.add_child(c1.clone());
        equal_2.add_child(c2.clone());

        let mut or = Node::new_or();
        or.add_child(equal_1.clone());
        or.add_child(equal_2.clone());

        base.add_child(equal_1.clone());
        base.add_child(equal_2.clone());
        base.add_child(or);

        let evaluator = SingleScenarioEvaluator::new();
        evaluator.const_visit(&base).unwrap();
        assert_eq!(evaluator.boolean_stack().pop().unwrap(), true);
    }

    #[test]
    fn test_not() {
        let mut base = Node::new_base();

        let c1 = Node::new_constant(1.0);
        let c2 = Node::new_constant(1.0);

        let mut equal = Node::new_equal();
        equal.add_child(c1);
        equal.add_child(c2);

        let mut not = Node::new_not();
        not.add_child(equal.clone());

        base.add_child(equal);
        base.add_child(not);

        let evaluator = SingleScenarioEvaluator::new();
        evaluator.const_visit(&base).unwrap();
        assert_eq!(evaluator.boolean_stack().pop().unwrap(), false);
    }

    #[test]
    fn test_if() {
        let mut base = Node::new_base();

        let x = Node::new_variable_with_id("x".to_string(), 0);
        let c1 = Node::new_constant(1.0);

        let mut assing_x = Node::new_assign();
        assing_x.add_child(x.clone());
        assing_x.add_child(c1.clone());

        let mut if_node = Node::new_if();

        let mut equal = Node::new_equal();

        equal.add_child(x.clone());
        equal.add_child(c1.clone());

        if_node.add_child(equal);

        let mut add = Node::new_add();
        add.add_child(x.clone());
        add.add_child(c1.clone());
        let mut assing_x_2 = Node::new_assign();
        assing_x_2.add_child(x);
        assing_x_2.add_child(add);

        if_node.add_child(assing_x_2);

        base.add_child(assing_x);
        base.add_child(if_node);

        let evaluator = SingleScenarioEvaluator::new().with_variables(1);
        evaluator.const_visit(&base).unwrap();
        assert_eq!(
            evaluator.variables().pop().unwrap(),
            Value::Number(NumericType::new(2.0))
        );
    }

    #[test]
    fn test_if_new_variable() {
        let mut base = Node::new_base();

        // x = 2
        let mut assign_x = Node::new_assign();
        assign_x.add_child(Node::new_variable_with_id("x".to_string(), 0));
        assign_x.add_child(Node::new_constant(2.0));

        // if x == 1 { z = 3; w = 4; }
        let mut if_node = Node::new_if();

        // x == 1 condition
        let mut equal = Node::new_equal();
        equal.add_child(Node::new_variable_with_id("x".to_string(), 0));
        equal.add_child(Node::new_constant(1.0));
        if_node.add_child(equal);

        // z = 3
        let mut assign_z = Node::new_assign();
        assign_z.add_child(Node::new_variable_with_id("z".to_string(), 1));
        assign_z.add_child(Node::new_constant(3.0));
        if_node.add_child(assign_z);

        // w = 4
        let mut assign_w = Node::new_assign();
        assign_w.add_child(Node::new_variable_with_id("w".to_string(), 2));
        assign_w.add_child(Node::new_constant(4.0));
        if_node.add_child(assign_w);

        base.add_child(assign_x);
        base.add_child(if_node);

        let evaluator = SingleScenarioEvaluator::new().with_variables(3);
        evaluator.const_visit(&base).unwrap();

        assert_eq!(
            evaluator.variables().get(0).unwrap(),
            &Value::Number(NumericType::new(2.0))
        );
        assert_eq!(evaluator.variables().get(1).unwrap(), &Value::Null);
        assert_eq!(evaluator.variables().get(2).unwrap(), &Value::Null);
    }
}

#[cfg(test)]
mod script_tests {
    use super::*;

    fn number(value: f64) -> Value {
        Value::Number(NumericType::new(value))
    }

    fn evaluate(script: &str) -> (VarIndexer, Vec<Value>) {
        let mut expression = Node::try_from(script).unwrap();
        let indexer = VarIndexer::new();
        indexer.visit(&mut expression).unwrap();
        let evaluator = SingleScenarioEvaluator::new().with_variables(indexer.get_variables_size());
        evaluator.const_visit(&expression).unwrap();
        (indexer, evaluator.variables())
    }

    fn variable(script: &str, name: &str) -> Value {
        let (indexer, values) = evaluate(script);
        let index = indexer.get_variable_index(name).expect("declared variable");
        values[index].clone()
    }

    #[test]
    fn arithmetic_reads_prior_assignments() {
        let (_, values) = evaluate("x = 1; y = 2; z = x + y;");
        assert_eq!(values, [number(1.0), number(2.0), number(3.0)]);
    }

    #[test]
    fn branches_change_only_the_selected_variables() {
        for (branch, expected) in [
            ("if x == 1 { z = 3; }", 4.0),
            ("if x == 1 { z = 3; } else { z = 4; }", 4.0),
            ("if x == 1 { z = 3; } else { z = 6; }", 6.0),
            (
                "if x == 1 { z = 3; } else { if y == 1 { z = 4; } else { z = 5; } }",
                5.0,
            ),
            (
                "if x == 1 { z = 3; } if y == 1 { z = 4; } else { z = 5; }",
                5.0,
            ),
        ] {
            let script = format!("x = 2; y = 2; z = x + y; {branch}");
            let (_, values) = evaluate(&script);
            assert_eq!(
                values,
                [number(2.0), number(2.0), number(expected)],
                "{branch}"
            );
        }
    }

    #[test]
    fn variable_declared_in_a_skipped_branch_stays_null() {
        for (threshold, sum, extra) in [(1, 4.0, Value::Null), (2, 3.0, number(4.0))] {
            let script =
                format!("x = 2; y = 2; z = x + y; if x == {threshold} {{ z = 3; w = 4; }}");
            let (_, values) = evaluate(&script);
            assert_eq!(
                values,
                [number(2.0), number(2.0), number(sum), extra],
                "{script}"
            );
        }
    }

    #[test]
    fn string_assignments_can_replace_a_numeric_value() {
        for (script, expected) in [
            (r#"x = "Hello world";"#, "Hello world"),
            (r#"x = 1; x = "String";"#, "String"),
        ] {
            assert_eq!(
                variable(script, "x"),
                Value::String(expected.into()),
                "{script}"
            );
        }
    }

    #[test]
    fn comparisons_assign_boolean_values() {
        assert_eq!(variable("x = 1 < 2;", "x"), Value::Bool(true));
    }

    #[test]
    fn loops_sum_an_inclusive_range_or_list() {
        for (script, target) in [
            (
                "total = 0; for i in range(1,3) { total = total + i; }",
                "total",
            ),
            ("sum = 0; for x in [1,2,3] { sum = sum + x; }", "sum"),
            (
                "arr = [1,2,3]; sum = 0; for v in arr { sum = sum + v; }",
                "sum",
            ),
        ] {
            assert_eq!(variable(script, target), number(6.0), "{script}");
        }
    }

    #[test]
    fn list_assignment_evaluates_literals_and_variables_in_order() {
        for script in ["a = [1,2];", "x = 1; a = [x, 2];"] {
            assert_eq!(
                variable(script, "a"),
                Value::Array(vec![number(1.0), number(2.0)]),
                "{script}"
            );
        }
    }

    #[test]
    fn list_indexes_start_at_zero() {
        assert_eq!(variable("arr = [1,2,3]; x = arr[1];", "x"), number(2.0));
    }

    #[test]
    fn compound_assignments_apply_in_order() {
        let script = "x = 1; x += 2; x -= 1; x *= 3; x /= 2;";
        assert_eq!(variable(script, "x"), number(3.0));
    }

    #[test]
    fn literal_list_mean_uses_all_elements() {
        assert_eq!(variable("avg = [1,2,3].mean();", "avg"), number(2.0));
    }

    #[test]
    fn test_array_indexing_out_of_bounds() {
        let script = "arr = [1,2,3]; x = arr[5];";
        let mut expr = Node::try_from(script).unwrap();
        let indexer = VarIndexer::new();
        indexer.visit(&mut expr).unwrap();
        let evaluator = SingleScenarioEvaluator::new().with_variables(indexer.get_variables_size());
        let result = evaluator.const_visit(&expr);
        assert!(result.is_err());
    }

    #[test]
    fn append_updates_mean_and_population_standard_deviation() {
        let script = "arr = [1,2]; arr.append(3); mean_val = arr.mean(); std_val = arr.std();";
        let (indexer, values) = evaluate(script);
        let lookup = |name| &values[indexer.get_variable_index(name).expect("declared variable")];
        assert_eq!(
            lookup("arr"),
            &Value::Array(vec![number(1.0), number(2.0), number(3.0)])
        );
        for (name, expected) in [("mean_val", 2.0), ("std_val", (2.0_f64 / 3.0).sqrt())] {
            let Value::Number(actual) = lookup(name) else {
                panic!("expected a number for {name}");
            };
            assert!((actual.value() - expected).abs() < 1e-8, "{name}");
        }
    }
}

#[cfg(test)]
mod evaluator_tests {

    use super::*;
    #[test]
    fn unary_operators_and_inverse_functions() {
        for (mut operation, input, expected) in [
            (Node::new_unary_plus(), 1.0, 1.0),
            (Node::new_unary_minus(), 1.0, -1.0),
            (Node::new_ln(), std::f64::consts::E, 1.0),
            (Node::new_exp(), 1.0, std::f64::consts::E),
        ] {
            operation.add_child(Node::new_constant(input));
            let mut expression = Node::new_base();
            expression.add_child(operation);
            let evaluator = SingleScenarioEvaluator::new();
            evaluator.const_visit(&expression).unwrap();
            let result = evaluator.digit_stack().pop().unwrap().value();
            assert!((result - expected).abs() < f64::EPSILON, "{expression:?}");
        }
    }

    #[test]
    fn test_fif_node() {
        let mut base = Node::new_base();
        let mut fif = Node::new_fif();

        fif.add_child(Node::new_constant(0.0));
        fif.add_child(Node::new_constant(1.0));
        fif.add_child(Node::new_constant(0.0));
        fif.add_child(Node::new_constant(1.0));

        base.add_child(fif);

        let evaluator = SingleScenarioEvaluator::new();
        evaluator.const_visit(&base).unwrap();

        let res = evaluator.digit_stack().pop().unwrap();
        assert!((res - 0.5).abs() < 1e-12);
    }

    #[test]
    fn test_cvg_node() {
        let mut base = Node::new_base();
        let mut cvg = Node::new_cvg();
        cvg.add_child(Node::String("2020-01-01".to_string()));
        cvg.add_child(Node::String("2020-06-01".to_string()));
        cvg.add_child(Node::String("Actual360".to_string()));
        base.add_child(cvg);

        let evaluator = SingleScenarioEvaluator::new();
        evaluator.const_visit(&base).unwrap();

        assert!((evaluator.digit_stack().pop().unwrap() - (152.0 / 360.0)).abs() < f64::EPSILON);
    }

    #[test]
    fn test_pays_node_discount() {
        // Pays should apply the discount factor fetched from the simulation_path
        let mut base = Node::new_base();
        let mut pays = Node::new_pays();
        pays.add_child(Node::new_constant(100.0));
        base.add_child(pays);

        let event_date = Date::new(2024, 1, 1);
        let simulation_path = vec![SimulationData::new(
            NumericType::new(1.0),
            vec![NumericType::new(0.5)],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )];

        let indexer = VarIndexer::new().with_event_date(event_date);
        let event = Event::new(event_date, base.clone());
        let mut events = EventStream::new().with_events(vec![event]);
        indexer.visit_events(&mut events).unwrap();

        let evaluator = SingleScenarioEvaluator::new()
            .with_simulation_path(&simulation_path)
            .with_variables(indexer.get_variables_size());
        let expr = events.events().first().unwrap().expr();
        evaluator.const_visit(&expr).unwrap();

        assert!((evaluator.digit_stack().pop().unwrap() - 50.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_pays_node_discount_and_fx() {
        // Pays should apply discount and fx conversion
        let mut base = Node::new_base();
        let mut pays = Node::new_pays();
        pays.add_child(Node::new_constant(100.0));
        // set currency EUR
        if let Node::Pays(ref mut data) = pays {
            data.date = Some(Date::new(2024, 1, 1));
            data.currency = Some(Currency::EUR);
        }
        base.add_child(pays);

        let event_date = Date::new(2024, 1, 1);
        let simulation_path = vec![SimulationData::new(
            NumericType::new(2.0),
            vec![NumericType::new(0.5)],
            Vec::new(),
            vec![NumericType::new(0.8)],
            Vec::new(),
        )];

        let indexer = VarIndexer::new()
            .with_event_date(event_date)
            .with_local_currency(Currency::USD);
        let event = Event::new(event_date, base.clone());
        let mut events = EventStream::new().with_events(vec![event]);
        indexer.visit_events(&mut events).unwrap();

        let evaluator = SingleScenarioEvaluator::new()
            .with_simulation_path(&simulation_path)
            .with_variables(indexer.get_variables_size());
        let expr = events.events().first().unwrap().expr();
        evaluator.const_visit(&expr).unwrap();

        // 100 * 0.5 * 0.8 / 2 = 20
        assert!((evaluator.digit_stack().pop().unwrap() - 20.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_add_assign_number() {
        let mut a = Value::Number(NumericType::new(3.0));
        let b = Value::Number(NumericType::new(1.0));
        a += b;
        assert_eq!(a, Value::Number(NumericType::new(4.0)));
    }

    #[test]
    fn test_add_assign_string() {
        let mut a = Value::String("Hello".to_string());
        let b = Value::String(" World".to_string());
        a += b;
        assert_eq!(a, Value::String("Hello World".to_string()));
    }

    #[test]
    fn test_sub_assign_number() {
        let mut a = Value::Number(NumericType::new(3.0));
        let b = Value::Number(NumericType::new(1.0));
        a -= b;
        assert_eq!(a, Value::Number(NumericType::new(2.0)));
    }

    #[test]
    fn arithmetic_with_incompatible_values_returns_null() {
        let number = Value::Number(NumericType::new(1.0));
        for (left, right) in [
            (number.clone(), Value::String("Hello".into())),
            (Value::Bool(true), number.clone()),
            (Value::Null, number),
        ] {
            assert_eq!(
                left.clone() + right.clone(),
                Value::Null,
                "{left:?} + {right:?}"
            );
            assert_eq!(
                left.clone() - right.clone(),
                Value::Null,
                "{left:?} - {right:?}"
            );
            assert_eq!(
                left.clone() * right.clone(),
                Value::Null,
                "{left:?} * {right:?}"
            );
            assert_eq!(
                left.clone() / right.clone(),
                Value::Null,
                "{left:?} / {right:?}"
            );
        }
    }

    #[test]
    fn test_expr_evaluator_with_variables() {
        let evaluator = SingleScenarioEvaluator::new().with_variables(3);
        assert_eq!(evaluator.variables().len(), 3);
        assert_eq!(
            evaluator.variables(),
            vec![Value::Null, Value::Null, Value::Null]
        );
    }

    #[test]
    fn test_expr_evaluator_boolean_stack() {
        let evaluator = SingleScenarioEvaluator::new();
        evaluator.boolean_stack.borrow_mut().push(true);
        assert_eq!(evaluator.boolean_stack(), vec![true]);
    }

    #[test]
    fn assignment_clears_the_target_before_a_variable_read() {
        let evaluator = SingleScenarioEvaluator::new().with_variables(1);
        let variable = Node::new_variable_with_id("amount".into(), 0);
        let assignment = Node::new_asign_with_values(variable.clone(), Node::new_constant(3.0));
        evaluator.const_visit(&assignment).unwrap();
        assert!(!*evaluator.is_lhs_variable.borrow());
        assert!(evaluator.lhs_variable.borrow().is_none());
        evaluator.const_visit(&variable).unwrap();
        assert_eq!(evaluator.digit_stack().pop().unwrap(), 3.0);
    }

    #[test]
    fn test_expr_evaluator_with_simulation_path_none() {
        let evaluator = SingleScenarioEvaluator::new();
        assert!(evaluator.simulation_path.is_none());
    }
}
