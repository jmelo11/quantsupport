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

use std::cell::{Cell, RefCell};

use crate::{
    scripting::{
        data::simulationdata::{SimulationData, SimulationPath},
        nodes::{
            node::{
                CompData, ForEachData, IfData, IndexData, Node, NodeData, PaysData, SpotUnderlying,
                VarData,
            },
            traits::NodeConstVisitor,
        },
        visitors::evaluator::{payment_value, CapturedCashflow, NumericVisitor, Value},
        NumericType,
    },
    time::{date::Date, daycounter::DayCounter},
};

const EPS: f64 = 1.0e-12;
const ONE_MINUS_EPS: f64 = 1.0 - EPS;
/// Width of an implicit `if` call spread relative to the values being
/// compared. Two percent keeps pathwise AAD stable for digital payoffs while
/// leaving the transition narrow relative to the underlying level.
const AUTO_SMOOTHING_RELATIVE_WIDTH: f64 = 0.02;
const AUTO_SMOOTHING_MIN_WIDTH: f64 = 1.0e-8;

/// Single-path evaluator that smooths conditional branch transitions.
///
/// By default, continuous comparisons use a width of 2% of the larger absolute
/// operand, floored at 1e-8. Each path fixes that width before differentiating.
/// Revaluation with a fresh automatic width therefore measures a different risk.
/// Use [`Self::with_eps`] or a literal `fif` width for fixed-width comparisons
/// between a base valuation and independently bumped markets.
pub struct FuzzyEvaluator<'a> {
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
    branch_weight: RefCell<NumericType>,

    /// Truth weights produced while evaluating conditions.
    truth_weights: RefCell<Vec<NumericType>>,

    /// Default smoothing width (ε) when a node does not override it.
    eps: f64,
    auto_scale_comparisons: bool,

    /// Original and positive-branch values at each level of nested conditionals.
    /// `[level][var_index]`
    original_values: RefCell<Vec<Vec<NumericType>>>,
    then_values: RefCell<Vec<Vec<NumericType>>>,

    /// Number of active blended conditionals.
    conditional_depth: Cell<usize>,
}

impl<'a> FuzzyEvaluator<'a> {
    /// Creates an evaluator with variable storage for the maximum conditional depth.
    pub fn new(n_vars: usize, max_nested_ifs: usize) -> Self {
        let mut original_values = Vec::with_capacity(max_nested_ifs);
        let mut then_values = Vec::with_capacity(max_nested_ifs);
        for _ in 0..max_nested_ifs {
            original_values.push(vec![NumericType::zero(); n_vars]);
            then_values.push(vec![NumericType::zero(); n_vars]);
        }
        Self {
            variables: RefCell::new(vec![Value::Null; n_vars]),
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
            branch_weight: RefCell::new(NumericType::one()),
            truth_weights: RefCell::new(Vec::new()),
            eps: EPS,
            auto_scale_comparisons: true,
            original_values: RefCell::new(original_values),
            then_values: RefCell::new(then_values),
            conditional_depth: Cell::new(0),
        }
    }

    /// Overrides the smoothing width and disables automatic comparison scaling.
    pub fn with_eps(mut self, eps: f64) -> Self {
        self.eps = eps;
        self.auto_scale_comparisons = false;
        self
    }

    /// Assigns the market-data simulation_path used by financial expressions.
    pub fn with_simulation_path(mut self, simulation_path: &'a SimulationPath) -> Self {
        self.simulation_path = Some(simulation_path);
        self
    }

    #[must_use]
    /// Excludes payments on or before `valuation_date`.
    pub const fn with_valuation_date(mut self, valuation_date: Date) -> Self {
        self.valuation_date = Some(valuation_date);
        self
    }

    #[must_use]
    /// Captures the undiscounted amount produced by one indexed payment.
    pub const fn with_payment_capture(mut self, payment_id: usize) -> Self {
        self.captured_payment_id = Some(payment_id);
        self
    }

    /// Records every executed payment's date, currency, and amounts,
    /// weighted by the smoothed branch probability.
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

    /// Returns a snapshot of runtime variables.
    pub fn variables(&self) -> Vec<Value> {
        self.variables.borrow().clone()
    }

    /// Resizes runtime variable storage to `n` slots.
    pub fn with_variables(self, n: usize) -> Self {
        self.variables.borrow_mut().resize(n, Value::Null);
        self
    }

    /// Sets the active event index.
    pub fn with_current_event(self, event: usize) -> Self {
        *self.current_event.borrow_mut() = event;
        self
    }

    /// Returns market data for the active event.
    ///
    /// # Errors
    /// Returns an error if no simulation_path is set or the event index is invalid.
    pub fn current_market_data(&self) -> Result<&SimulationData> {
        let simulation_path = self
            .simulation_path
            .ok_or(QSError::ValueNotSetErr("No simulation_path set".into()))?;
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
        *self.current_event.borrow()
    }

    /// Replaces the active event index.
    pub fn set_current_event(&self, event: usize) {
        *self.current_event.borrow_mut() = event;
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
        self.digit_stack.borrow().clone()
    }

    /// Returns a snapshot of the Boolean evaluation stack.
    pub fn boolean_stack(&self) -> Vec<bool> {
        self.boolean_stack.borrow().clone()
    }

    #[must_use]
    /// Returns the selected payment amount if its branch was evaluated.
    pub fn captured_payment_value(&self) -> Option<NumericType> {
        *self.captured_payment_value.borrow()
    }

    /// Call-spread centred on 0, width `eps`.
    fn call_spread(&self, x: NumericType, eps: f64) -> NumericType {
        let half = eps * 0.5;
        if x < -half {
            NumericType::zero()
        } else if x > half {
            NumericType::one()
        } else {
            (x + half) / eps
        }
    }

    /// Call-spread on explicit bounds `[lb, rb]`.
    fn call_spread_bounds(&self, x: NumericType, lb: f64, rb: f64) -> NumericType {
        if x < lb {
            NumericType::zero()
        } else if x > rb {
            NumericType::one()
        } else {
            (x - lb) / (rb - lb)
        }
    }

    /// Butterfly centred on 0, width `eps`.
    fn butterfly(&self, x: NumericType, eps: f64) -> NumericType {
        let half = eps * 0.5;
        if x < -half || x > half {
            NumericType::zero()
        } else {
            (-x.abs() + half) / half
        }
    }

    /// Butterfly with explicit bounds `lb < 0 < rb`.
    fn butterfly_bounds(&self, x: NumericType, lb: f64, rb: f64) -> NumericType {
        if x < lb || x > rb {
            NumericType::zero()
        } else if x < 0.0 {
            NumericType::one() - x / lb
        } else {
            NumericType::one() - x / rb
        }
    }

    /// Evaluate a canonical comparison expression and select its smoothing
    /// width. `IfConditionTransform` rewrites comparisons to `(lhs-rhs) > 0`;
    /// evaluating the two sides separately lets ordinary `if` statements use
    /// a scale-aware band even when the threshold is held in a script variable.
    fn comparison_input(&self, node: &Node) -> Result<(NumericType, f64)> {
        if self.auto_scale_comparisons {
            if let Node::Subtract(data) = node {
                if data.children.len() == 2 {
                    self.const_visit(&data.children[0])?;
                    let left = self.digit_stack.borrow_mut().pop().ok_or_else(|| {
                        QSError::EvaluationErr(
                            "comparison left side produced no numeric value".into(),
                        )
                    })?;
                    self.const_visit(&data.children[1])?;
                    let right = self.digit_stack.borrow_mut().pop().ok_or_else(|| {
                        QSError::EvaluationErr(
                            "comparison right side produced no numeric value".into(),
                        )
                    })?;
                    let scale = left.value().abs().max(right.value().abs());
                    let eps = (scale * AUTO_SMOOTHING_RELATIVE_WIDTH).max(AUTO_SMOOTHING_MIN_WIDTH);
                    return Ok(((left - right), eps));
                }
            }
        }

        self.const_visit(node)?;
        let value =
            self.digit_stack.borrow_mut().pop().ok_or_else(|| {
                QSError::EvaluationErr("comparison produced no numeric value".into())
            })?;
        Ok((value, self.eps))
    }
}

impl NumericVisitor for FuzzyEvaluator<'_> {
    fn numbers(&self) -> &RefCell<Vec<NumericType>> {
        &self.digit_stack
    }

    fn market(&self) -> Result<&SimulationData> {
        self.current_market_data()
    }
}

impl FuzzyEvaluator<'_> {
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
            let weighted_value = *self.branch_weight.borrow() * amount;
            let mut captured = self.captured_payment_value.borrow_mut();
            *captured = Some(captured.map_or(weighted_value, |value| value + weighted_value));
        }

        let value = payment_value(data, amount, self.current_market_data()?)?;
        if self.capture_cashflows {
            if let Some(date) = payment_date {
                let weight = *self.branch_weight.borrow();
                let undiscounted: NumericType = weight * amount;
                let discounted: NumericType = weight * value;
                self.captured_cashflows.borrow_mut().push((
                    date,
                    data.currency,
                    undiscounted,
                    discounted,
                ));
            }
        }
        self.digit_stack.borrow_mut().push(value);
        Ok(())
    }

    fn evaluate_year_fraction(&self, data: &NodeData) -> Result<()> {
        self.visit_all(&data.children)?;
        let basis = self.string_stack.borrow_mut().pop().unwrap();
        let end = self.string_stack.borrow_mut().pop().unwrap();
        let start = self.string_stack.borrow_mut().pop().unwrap();
        let start = Date::from_str(&start, "%Y-%m-%d")?;
        let end = Date::from_str(&end, "%Y-%m-%d")?;
        let basis = DayCounter::try_from(basis)?;
        self.digit_stack
            .borrow_mut()
            .push(basis.year_fraction(start, end).into());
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

    fn evaluate_statistic(&self, node: &Node, data: &NodeData) -> Result<()> {
        self.visit_all(&data.children)?;
        let values = self.array_stack.borrow_mut().pop().unwrap_or_default();
        let numbers: Vec<NumericType> = values
            .into_iter()
            .filter_map(|value| match value {
                Value::Number(number) => Some(number),
                _ => None,
            })
            .collect();
        if numbers.is_empty() {
            return Err(QSError::EvaluationErr(
                "statistic of empty array".to_string(),
            ));
        }
        let count = numbers.len() as f64;
        let mut sum = NumericType::zero();
        for number in &numbers {
            sum += *number;
        }
        let result = if matches!(node, Node::Mean(_)) {
            sum / count
        } else {
            let mean = sum / count;
            let mut variance = NumericType::zero();
            for number in numbers {
                let difference = number - mean;
                variance += difference * difference;
            }
            (variance / count).sqrt()
        };
        self.digit_stack.borrow_mut().push(result);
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
        let index = self.digit_stack.borrow_mut().pop().unwrap().value().round() as usize;
        let values = self.array_stack.borrow_mut().pop().unwrap_or_default();
        let value = values.get(index).cloned().ok_or_else(|| {
            QSError::EvaluationErr(format!(
                "Array index {index} is out of bounds for {} elements",
                values.len()
            ))
        })?;
        match value {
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
        let values = self.array_stack.borrow_mut().pop().unwrap_or_default();
        let id = data
            .id
            .ok_or_else(|| QSError::ValueNotSetErr("Loop variable not indexed".to_string()))?;
        for value in values {
            self.set_variable(id, value);
            self.visit_all(&data.children)?;
        }
        Ok(())
    }

    fn combine_weights(
        &self,
        children: &[Node],
        operation: impl FnOnce(NumericType, NumericType) -> NumericType,
    ) -> Result<()> {
        self.visit_all(children)?;
        let mut weights = self.truth_weights.borrow_mut();
        let right = weights.pop().unwrap();
        let left = weights.pop().unwrap();
        weights.push(operation(left, right));
        Ok(())
    }

    fn evaluate_inequality(&self, data: &CompData) -> Result<()> {
        let (left, right) = self.operands(&data.children)?;
        self.boolean_stack
            .borrow_mut()
            .push((right - left).abs() >= f64::EPSILON);
        Ok(())
    }

    fn evaluate_equal(&self, data: &CompData) -> Result<()> {
        let (difference, width) = self.comparison_input(&data.children[0])?;

        let truth_weight = if data.discrete {
            self.butterfly_bounds(difference, data.lb, data.rb)
        } else {
            self.butterfly(difference, width)
        };
        self.truth_weights.borrow_mut().push(truth_weight);
        Ok(())
    }

    fn evaluate_superior(&self, data: &CompData) -> Result<()> {
        let (difference, width) = self.comparison_input(&data.children[0])?;

        let truth_weight = if data.discrete {
            self.call_spread_bounds(difference, data.lb, data.rb)
        } else {
            self.call_spread(difference, width)
        };
        self.truth_weights.borrow_mut().push(truth_weight);
        Ok(())
    }

    fn evaluate_conditional(&self, data: &IfData) -> Result<()> {
        self.const_visit(&data.children[0])?;
        let weight = self.truth_weights.borrow_mut().pop().unwrap();
        let first_else = data.first_else.unwrap_or(data.children.len());
        let then_nodes = &data.children[1..first_else];
        let else_nodes = &data.children[first_else..];
        if weight.value() > ONE_MINUS_EPS {
            return self.visit_all(then_nodes);
        }
        if weight.value() < EPS {
            return self.visit_all(else_nodes);
        }

        let depth = self.conditional_depth.get();
        let parent_weight = *self.branch_weight.borrow();
        self.conditional_depth.set(depth + 1);
        let result = self.blend_branches(data, weight, depth, parent_weight);
        self.conditional_depth.set(depth);
        *self.branch_weight.borrow_mut() = parent_weight;
        result
    }

    fn numeric_variable(&self, index: usize) -> Result<NumericType> {
        match self.variables.borrow().get(index) {
            Some(Value::Number(value)) => Ok(*value),
            _ => Err(QSError::EvaluationErr(format!(
                "Expected numeric variable at index {index} in smoothed branch"
            ))),
        }
    }

    fn blend_branches(
        &self,
        data: &IfData,
        weight: NumericType,
        depth: usize,
        parent_weight: NumericType,
    ) -> Result<()> {
        let first_else = data.first_else.unwrap_or(data.children.len());
        // Do not hold a mutable store borrow across recursive evaluation.
        for &index in &data.affected_vars {
            self.original_values.borrow_mut()[depth][index] = self.numeric_variable(index)?;
        }

        *self.branch_weight.borrow_mut() = parent_weight * weight;
        self.visit_all(&data.children[1..first_else])?;
        for &index in &data.affected_vars {
            self.then_values.borrow_mut()[depth][index] = self.numeric_variable(index)?;
            self.variables.borrow_mut()[index] =
                Value::Number(self.original_values.borrow()[depth][index]);
        }

        *self.branch_weight.borrow_mut() = parent_weight * (NumericType::one() - weight);
        self.visit_all(&data.children[first_else..])?;
        for &index in &data.affected_vars {
            let then_value = self.then_values.borrow()[depth][index];
            let else_value = self.numeric_variable(index)?;
            self.variables.borrow_mut()[index] =
                Value::Number(weight * then_value + (-weight + 1.0) * else_value);
        }
        Ok(())
    }
}

impl NodeConstVisitor for FuzzyEvaluator<'_> {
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
            Node::Mean(data) | Node::Std(data) => self.evaluate_statistic(node, data),
            Node::Range(data) => self.evaluate_range(data),
            Node::List(data) => self.evaluate_list(data),
            Node::Index(data) => self.evaluate_index(data),
            Node::ForEach(data) => self.evaluate_loop(data),
            Node::NotEqual(data) => self.evaluate_inequality(data),
            Node::True => {
                self.truth_weights.borrow_mut().push(NumericType::one());
                Ok(())
            }
            Node::False => {
                self.truth_weights.borrow_mut().push(NumericType::zero());
                Ok(())
            }
            Node::Equal(data) => self.evaluate_equal(data),
            Node::Superior(data) | Node::SuperiorOrEqual(data) => self.evaluate_superior(data),
            Node::And(data) => self.combine_weights(&data.children, |left, right| left * right),
            Node::Or(data) => {
                self.combine_weights(&data.children, |left, right| left + right - left * right)
            }
            Node::Not(data) => {
                self.const_visit(&data.children[0])?;
                let weight = self.truth_weights.borrow_mut().pop().unwrap();
                let combined: NumericType = NumericType::one() - weight;
                self.truth_weights.borrow_mut().push(combined);
                Ok(())
            }
            Node::If(data) => self.evaluate_conditional(data),
            _ => Err(QSError::EvaluationErr("Node not implemented".into())),
        }
    }
}

impl FuzzyEvaluator<'_> {
    /// Evaluates every event and returns values keyed by variable name.
    ///
    /// # Errors
    /// Returns an error when an event expression cannot be evaluated.
    pub fn visit_events(
        &self,
        event_stream: &crate::scripting::nodes::event::EventStream,
        var_indexes: &std::collections::HashMap<String, usize>,
    ) -> Result<std::collections::HashMap<String, Value>> {
        event_stream
            .events()
            .iter()
            .enumerate()
            .try_for_each(|(event_index, event)| {
                self.set_current_event(event_index);
                *self.current_event_date.borrow_mut() = Some(event.event_date());
                self.const_visit(event.expr()).map_err(|error| {
                    error.context(format!(
                        "evaluating script event {event_index} dated {}",
                        event.event_date()
                    ))
                })
            })?;

        let variables = self.variables.borrow();
        Ok(var_indexes
            .iter()
            .filter_map(|(name, index)| {
                variables
                    .get(*index)
                    .cloned()
                    .map(|value| (name.clone(), value))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ad::Recording,
        scripting::{
            nodes::traits::NodeVisitor,
            parsing::{lexer::Lexer, parser::Parser},
            visitors::{
                domainprocessor::DomainProcessor, ifprocessor::IfProcessor, varindexer::VarIndexer,
            },
        },
    };

    #[test]
    fn test_basic_assignment() {
        let script = "x = 1; y = x + 2;".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let mut nodes = Parser::new(tokens).parse().unwrap();

        let indexer = VarIndexer::new();
        indexer.visit(&mut nodes).unwrap();

        let processor = IfProcessor::new();
        processor.visit(&mut nodes).unwrap();

        let evaluator =
            FuzzyEvaluator::new(indexer.get_variables_size(), processor.max_nested_ifs());
        evaluator.const_visit(&nodes).unwrap();

        assert_eq!(
            evaluator.variables(),
            vec![
                Value::Number(NumericType::new(1.0)),
                Value::Number(NumericType::new(3.0)),
            ]
        );
    }

    #[test]
    fn test_simple_if_condition() {
        let script = "x = 1; if x > 0 { x = 2; }".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let mut nodes = Parser::new(tokens).parse().unwrap();

        let indexer = VarIndexer::new();
        indexer.visit(&mut nodes).unwrap();

        let processor = IfProcessor::new();
        processor.visit(&mut nodes).unwrap();

        let evaluator =
            FuzzyEvaluator::new(indexer.get_variables_size(), processor.max_nested_ifs());

        evaluator.const_visit(&nodes).unwrap();

        assert_eq!(
            evaluator.variables(),
            vec![Value::Number(NumericType::new(2.0))]
        );
    }

    #[test]
    fn test_simple_if_condition2() {
        let script = "x = 0; if x-1 > 0 { x = 2; }".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let mut nodes = Parser::new(tokens).parse().unwrap();

        let indexer = VarIndexer::new();
        indexer.visit(&mut nodes).unwrap();

        let processor = IfProcessor::new();
        processor.visit(&mut nodes).unwrap();

        let evaluator =
            FuzzyEvaluator::new(indexer.get_variables_size(), processor.max_nested_ifs());

        evaluator.const_visit(&nodes).unwrap();

        assert_eq!(
            evaluator.variables(),
            vec![Value::Number(NumericType::new(0.0))]
        );
    }

    #[test]
    fn test_fuzzy_case() {
        Recording::start();

        let script1 = "x = 0; y = 0; if x > 0 { y = 1; }".to_string();
        let tokens = Lexer::new(script1).tokenize().unwrap();
        let mut script1_nodes = Parser::new(tokens).parse().unwrap();

        let indexer = VarIndexer::new();
        indexer.visit(&mut script1_nodes).unwrap();

        let if_processor = IfProcessor::new();
        if_processor.visit(&mut script1_nodes).unwrap();
        let domain_processor = DomainProcessor::new(indexer.get_variables_size());
        domain_processor.visit(&mut script1_nodes).unwrap();

        let fuzzy_evaluator =
            FuzzyEvaluator::new(indexer.get_variables_size(), if_processor.max_nested_ifs())
                .with_eps(1.0);

        // x is an independent market input; the literal assignment is setup only.
        if let Node::Base(data) = &mut script1_nodes {
            data.children.remove(0);
        }
        fuzzy_evaluator.set_variable(0, Value::Number(NumericType::new(0.0)));
        fuzzy_evaluator.const_visit(&script1_nodes).unwrap();

        let eval_vars = fuzzy_evaluator.variables();
        let y = match eval_vars.get(1).unwrap() {
            Value::Number(n) => {
                n.differentiate().unwrap();
                n.value()
            }
            _ => panic!("Expected y to be a number"),
        };

        let result = match eval_vars.get(0).unwrap() {
            Value::Number(n) => n.derivative().unwrap(),
            _ => panic!("Expected x to be a number"),
        };

        assert!((result - 1.0).abs() < 1e-12, "Results do not match");
        assert!((y - 0.5).abs() < 1e-12, "y should be 0.5");

        Recording::stop();
    }
}
