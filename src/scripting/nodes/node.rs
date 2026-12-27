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

//! Expressions and statements that describe a financial payoff at an event date.
//!
//! A script groups market observations, accrued amounts and settlement instructions
//! into a tree of [`Node`](crate::scripting::nodes::node::Node) values. Pricing
//! resolves variables and market requests once, then evaluates the same
//! instructions along each simulated path.

use crate::{
    currencies::currency::Currency,
    scripting::nodes::traits::{ConstVisitable, NodeConstVisitor, NodeVisitor, Visitable},
    time::date::Date,
    utils::errors::{QSError, Result},
};

/// Mutable access to expressions when indexing or transforming a payoff.
pub trait HasChildren {
    /// Returns the expressions in evaluation order.
    fn children(&mut self) -> &mut Vec<Node>;
}

/// Ordered expressions for a calculation or statements for one script event.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct NodeData {
    children: Vec<Node>,
}

impl NodeData {
    /// Collects expressions in the order in which the payoff evaluates them.
    #[must_use]
    pub const fn new(children: Vec<Node>) -> Self {
        Self { children }
    }

    /// Returns the ordered operands or event statements.
    #[must_use]
    pub fn operands(&self) -> &[Node] {
        &self.children
    }
}

impl HasChildren for NodeData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

/// Conditions joined by `and`, `or` or `not` in a conditional payoff.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct BoolData {
    children: Vec<Node>,
}

impl BoolData {
    /// Returns the logical conditions in script order.
    #[must_use]
    pub fn operands(&self) -> &[Node] {
        &self.children
    }
}

impl HasChildren for BoolData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

/// Comparison of two payoff expressions, such as a fixing against a strike.
///
/// For a discrete observation the nearest values below and above the threshold
/// determine the width of the call spread or butterfly used to smooth the payoff.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct CompData {
    children: Vec<Node>,
    discrete_bounds: Option<(f64, f64)>,
}

impl CompData {
    /// Returns the expressions on the two sides of the comparison.
    #[must_use]
    pub fn operands(&self) -> &[Node] {
        &self.children
    }

    /// Returns the lower and upper differences from the comparison threshold.
    #[must_use]
    pub const fn discrete_bounds(&self) -> Option<(f64, f64)> {
        self.discrete_bounds
    }

    /// Sets the lower and upper differences used to smooth a discrete comparison.
    ///
    /// # Errors
    /// Rejects nonfinite bounds and intervals that do not strictly contain zero.
    pub fn set_discrete_bounds(&mut self, lower: f64, upper: f64) -> Result<()> {
        if !lower.is_finite() || !upper.is_finite() || lower >= 0.0 || upper <= 0.0 {
            return Err(QSError::InvalidValueErr(
                "Discrete comparison bounds must be finite and straddle zero".into(),
            ));
        }
        self.discrete_bounds = Some((lower, upper));
        Ok(())
    }
}

impl HasChildren for CompData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

/// Arithmetic expression with an optional value known before market simulation.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct ExprData {
    children: Vec<Node>,
    constant: Option<f64>,
}

impl ExprData {
    /// Pairs the operands with their value if it is independent of the market path.
    #[must_use]
    pub const fn new(children: Vec<Node>, constant: Option<f64>) -> Self {
        Self { children, constant }
    }

    /// Returns the value known before simulation, including a known zero.
    #[must_use]
    pub const fn constant(&self) -> Option<f64> {
        self.constant
    }

    /// Returns the expressions used in the calculation.
    #[must_use]
    pub fn operands(&self) -> &[Node] {
        &self.children
    }
}

impl HasChildren for ExprData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

/// Named payoff variable or numeric literal such as a strike or notional.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct VarData {
    name: String,
    id: Option<usize>,
    children: Vec<Node>,
    const_value: f64,
}

impl VarData {
    /// Variable name or decimal representation of a numeric literal.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Value of a [`Node::Constant`] expression.
    #[must_use]
    pub const fn const_value(&self) -> f64 {
        self.const_value
    }

    /// Position of this variable in the values kept for one path.
    #[must_use]
    pub const fn id(&self) -> Option<usize> {
        self.id
    }

    /// Associates all evaluations of this variable with its position on the path.
    pub const fn bind_variable(&mut self, id: usize) {
        self.id = Some(id);
    }
}

impl HasChildren for VarData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

/// Conditional payoff and the variables that may change in either branch.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct IfData {
    children: Vec<Node>,
    first_else: Option<usize>,
    affected_vars: Vec<usize>,
}

impl IfData {
    /// Stores the condition before its two branches, retaining the order of statements.
    #[must_use]
    pub fn new(condition: Node, then_branch: Vec<Node>, else_branch: Option<Vec<Node>>) -> Self {
        let mut children = vec![condition];
        children.extend(then_branch);
        let first_else = else_branch.as_ref().map(|_| children.len());
        if let Some(statements) = else_branch {
            children.extend(statements);
        }
        Self {
            children,
            first_else,
            affected_vars: Vec::new(),
        }
    }

    /// Returns the condition followed by the statements in both branches.
    #[must_use]
    pub fn statements(&self) -> &[Node] {
        &self.children
    }

    /// Position of the first statement executed if the condition is false.
    #[must_use]
    pub const fn first_else(&self) -> Option<usize> {
        self.first_else
    }

    /// Returns the condition, the true branch and the false branch in that order.
    ///
    /// # Errors
    /// Rejects an incomplete conditional or an invalid branch boundary.
    pub fn branches(&self) -> Result<(&Node, &[Node], &[Node])> {
        let split = self.first_else.unwrap_or(self.children.len());
        let (conditional, otherwise) = self
            .children
            .split_at_checked(split)
            .ok_or_else(|| QSError::EvaluationErr("Invalid else branch in payoff".into()))?;
        let (condition, then_branch) = conditional
            .split_first()
            .ok_or_else(|| QSError::EvaluationErr("Missing condition in payoff".into()))?;
        Ok((condition, then_branch, otherwise))
    }

    /// Variables whose values may differ between the two branches.
    #[must_use]
    pub fn affected_vars(&self) -> &[usize] {
        &self.affected_vars
    }

    /// Records each variable once so smoothed evaluation blends its two values once.
    pub fn set_affected_vars(&mut self, mut variables: Vec<usize>) {
        variables.sort_unstable();
        variables.dedup();
        self.affected_vars = variables;
    }
}

impl HasChildren for IfData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

/// Financial underlying observed by a `Spot` expression.
#[derive(Debug, Clone, PartialEq)]
pub enum SpotUnderlying {
    /// Price of one unit of the first currency in units of the second.
    FX {
        /// Base currency.
        first: Currency,
        /// Quote currency.
        second: Currency,
    },
    /// Equity spot identified by ticker or index name.
    Equity(String),
}

/// Observation of an exchange rate or equity price on a simulated path.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotData {
    underlying: SpotUnderlying,
    date: Option<Date>,
    id: Option<usize>,
}

impl SpotData {
    /// FX pair or equity whose price the script observes.
    #[must_use]
    pub const fn underlying(&self) -> &SpotUnderlying {
        &self.underlying
    }

    /// Explicit observation date. An omitted date uses the current event date.
    #[must_use]
    pub const fn date(&self) -> Option<Date> {
        self.date
    }

    /// Position in the event's FX or equity observations.
    #[must_use]
    pub const fn id(&self) -> Option<usize> {
        self.id
    }

    /// Assigns the position of the requested market observation.
    pub const fn bind_observation(&mut self, id: usize) {
        self.id = Some(id);
    }
}

/// Discount factor from the event date to the requested maturity.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct DFData {
    date: Date,
    curve: Option<String>,
    id: Option<usize>,
}

impl DFData {
    /// Maturity of the discount factor.
    #[must_use]
    pub const fn date(&self) -> Date {
        self.date
    }

    /// Explicit curve name. An omitted name selects the local discount curve.
    #[must_use]
    pub fn curve(&self) -> Option<&str> {
        self.curve.as_deref()
    }

    /// Position in the event's discount factors.
    #[must_use]
    pub const fn id(&self) -> Option<usize> {
        self.id
    }

    /// Assigns the position of the requested discount factor.
    pub const fn bind_observation(&mut self, id: usize) {
        self.id = Some(id);
    }
}

/// Forward rate for a named benchmark and an explicit accrual period.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct RateIndexData {
    name: String,
    start: Date,
    end: Date,
    id: Option<usize>,
}

impl RateIndexData {
    /// Name of the interest rate benchmark.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Start of the accrual period.
    #[must_use]
    pub const fn start(&self) -> Date {
        self.start
    }

    /// End of the accrual period.
    #[must_use]
    pub const fn end(&self) -> Date {
        self.end
    }

    /// Position in the event's forward rates.
    #[must_use]
    pub const fn id(&self) -> Option<usize> {
        self.id
    }

    /// Assigns the position of the requested rate.
    pub const fn bind_observation(&mut self, id: usize) {
        self.id = Some(id);
    }
}

/// Payment amount, settlement date and currency for a `pays` instruction.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct PaysData {
    children: Vec<Node>,
    date: Option<Date>,
    currency: Option<Currency>,
    id: Option<usize>,
    df_id: Option<usize>,
    spot_id: Option<usize>,
}

impl PaysData {
    /// Creates a payment before its market observations have been assigned.
    #[must_use]
    pub const fn new(children: Vec<Node>, date: Option<Date>, currency: Option<Currency>) -> Self {
        Self {
            children,
            date,
            currency,
            id: None,
            df_id: None,
            spot_id: None,
        }
    }

    /// Returns the expressions that determine the cash amount.
    #[must_use]
    pub fn operands(&self) -> &[Node] {
        &self.children
    }

    /// Settlement date. An omitted date selects the current event date.
    #[must_use]
    pub const fn date(&self) -> Option<Date> {
        self.date
    }

    /// Payment currency. An omitted currency selects the script's local currency.
    #[must_use]
    pub const fn currency(&self) -> Option<Currency> {
        self.currency
    }

    /// Identifier used to evaluate this payment as an individual contingent claim.
    #[must_use]
    pub const fn id(&self) -> Option<usize> {
        self.id
    }

    /// Assigns this payment's position among the script's cashflows.
    pub const fn bind_payment(&mut self, id: usize) {
        self.id = Some(id);
    }

    /// Position of the discount factor for the payment date.
    #[must_use]
    pub const fn df_id(&self) -> Option<usize> {
        self.df_id
    }

    /// Selects the discount factor for the payment date.
    pub const fn bind_discount(&mut self, id: usize) {
        self.df_id = Some(id);
    }

    /// Position of the FX rate for conversion into the local currency.
    #[must_use]
    pub const fn spot_id(&self) -> Option<usize> {
        self.spot_id
    }

    /// Selects the FX rate for converting the payment to local currency.
    pub const fn bind_fx(&mut self, id: usize) {
        self.spot_id = Some(id);
    }
}

impl HasChildren for PaysData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

/// Repeated payoff instructions applied to each value of a range or list.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct ForEachData {
    var: String,
    id: Option<usize>,
    children: Vec<Node>,
    node: Box<Node>,
}

impl ForEachData {
    /// Name that holds each successive value.
    #[must_use]
    pub fn variable(&self) -> &str {
        &self.var
    }

    /// Position of the current loop value among the script variables.
    #[must_use]
    pub const fn id(&self) -> Option<usize> {
        self.id
    }

    /// Assigns the variable used for the current loop value.
    pub const fn bind_variable(&mut self, id: usize) {
        self.id = Some(id);
    }

    /// Expression that provides the range or list.
    #[must_use]
    pub fn iterable(&self) -> &Node {
        &self.node
    }

    /// Mutable range or list expression for market and variable indexing.
    pub fn iterable_mut(&mut self) -> &mut Node {
        &mut self.node
    }

    /// Statements evaluated for each value.
    #[must_use]
    pub fn statements(&self) -> &[Node] {
        &self.children
    }
}

impl HasChildren for ForEachData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

/// Selection of one value from a payoff array using a calculated index.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct IndexData {
    children: Vec<Node>,
    index: Box<Node>,
}

impl IndexData {
    /// Expressions supplying the array.
    #[must_use]
    pub fn operands(&self) -> &[Node] {
        &self.children
    }

    /// Expression giving the element position in the array.
    #[must_use]
    pub fn index(&self) -> &Node {
        &self.index
    }

    /// Mutable index expression for variable and market indexing.
    pub fn index_mut(&mut self) -> &mut Node {
        &mut self.index
    }
}

impl HasChildren for IndexData {
    fn children(&mut self) -> &mut Vec<Node> {
        &mut self.children
    }
}

#[derive(Default, Debug, Clone, PartialEq)]
/// Abstract syntax tree node for the payoff scripting language.
pub enum Node {
    /// Root or grouping node.
    Base(NodeData),

    // variables
    /// Runtime variable reference.
    Variable(VarData),
    /// Numeric literal.
    Constant(VarData),
    /// String literal.
    String(String),

    // financial
    /// FX or equity spot observation.
    Spot(SpotData),
    /// Discount-factor observation.
    DF(DFData),
    /// Forward-rate index observation.
    RateIndex(RateIndexData),
    /// Discounted payment into an accumulator.
    Pays(PaysData),

    // math
    /// Addition expression.
    Add(NodeData),
    /// Subtraction expression.
    Subtract(NodeData),
    /// Multiplication expression.
    Multiply(NodeData),
    /// Division expression.
    Divide(NodeData),
    /// Variable assignment.
    Assign(NodeData),
    /// Minimum of two values.
    Min(NodeData),
    /// Maximum of two values.
    Max(NodeData),
    /// Exponential function.
    Exp(NodeData),
    /// Power function.
    Pow(NodeData),
    /// Natural logarithm.
    Ln(NodeData),
    /// Explicit differentiable conditional function.
    Fif(NodeData),
    /// Day-count year fraction.
    Cvg(NodeData),
    /// Array append operation.
    Append(NodeData),
    /// Arithmetic mean.
    Mean(NodeData),
    /// Standard deviation.
    Std(NodeData),
    /// Array index operation.
    Index(IndexData),

    // unary
    /// Unary plus.
    UnaryPlus(NodeData),
    /// Unary minus.
    UnaryMinus(NodeData),

    // logic
    /// Boolean true literal.
    #[default]
    True,
    /// Boolean false literal.
    False,

    /// Equality comparison.
    Equal(CompData),
    /// Inequality comparison.
    NotEqual(CompData),
    /// Greater-than comparison.
    Superior(CompData),
    /// Greater-than-or-equal comparison.
    SuperiorOrEqual(CompData),

    /// Logical conjunction.
    And(BoolData),
    /// Logical disjunction.
    Or(BoolData),
    /// Logical negation.
    Not(BoolData),

    /// Less-than comparison.
    Inferior(CompData),
    /// Less-than-or-equal comparison.
    InferiorOrEqual(CompData),

    // control flow
    /// Conditional statement.
    If(IfData),
    /// Loop over an iterable value.
    ForEach(ForEachData),

    // iterable
    /// Integer range expression.
    Range(NodeData),
    /// Array literal.
    List(NodeData),
}

impl Node {
    /// Creates an empty root node.
    pub fn new_base() -> Node {
        Node::Base(NodeData::default())
    }

    /// Creates an empty addition node.
    pub fn new_add() -> Node {
        Node::Add(NodeData::default())
    }

    /// Creates an empty subtraction node.
    pub fn new_subtract() -> Node {
        Node::Subtract(NodeData::default())
    }

    /// Creates an empty multiplication node.
    pub fn new_multiply() -> Node {
        Node::Multiply(NodeData::default())
    }

    /// Creates an empty division node.
    pub fn new_divide() -> Node {
        Node::Divide(NodeData::default())
    }

    /// Creates a string-literal node.
    pub fn new_string(value: String) -> Node {
        Node::String(value)
    }

    /// Creates an assignment from `right` to `left`.
    pub fn new_asign_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Assign(NodeData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates an addition with two operands.
    pub fn new_add_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Add(NodeData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }
    /// Creates a subtraction with two operands.
    pub fn new_subtract_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Subtract(NodeData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }
    /// Creates a multiplication with two operands.
    pub fn new_multiply_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Multiply(NodeData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }
    /// Creates a division with two operands.
    pub fn new_divide_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Divide(NodeData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates an unindexed variable reference.
    pub fn new_variable(name: String) -> Node {
        Node::Variable(VarData {
            name,
            id: None,
            const_value: 0.0,
            children: Vec::new(),
        })
    }

    /// Creates a variable reference assigned to runtime slot `id`.
    pub fn new_variable_with_id(name: String, id: usize) -> Node {
        Node::Variable(VarData {
            name,
            id: Some(id),
            const_value: 0.0,
            children: Vec::new(),
        })
    }

    /// Creates an empty minimum node.
    pub fn new_min() -> Node {
        Node::Min(NodeData::default())
    }

    /// Creates an empty maximum node.
    pub fn new_max() -> Node {
        Node::Max(NodeData::default())
    }

    /// Creates an empty exponential node.
    pub fn new_exp() -> Node {
        Node::Exp(NodeData::default())
    }

    /// Creates an empty natural-logarithm node.
    pub fn new_ln() -> Node {
        Node::Ln(NodeData::default())
    }

    /// Creates an empty differentiable-conditional node.
    pub fn new_fif() -> Node {
        Node::Fif(NodeData::default())
    }

    /// Creates an empty power node.
    pub fn new_pow() -> Node {
        Node::Pow(NodeData::default())
    }

    /// Creates an empty day-count coverage node.
    pub fn new_cvg() -> Node {
        Node::Cvg(NodeData::default())
    }

    /// Creates an empty array-append node.
    pub fn new_append() -> Node {
        Node::Append(NodeData::default())
    }

    /// Creates an empty mean node.
    pub fn new_mean() -> Node {
        Node::Mean(NodeData::default())
    }

    /// Creates an empty standard-deviation node.
    pub fn new_std() -> Node {
        Node::Std(NodeData::default())
    }

    /// Creates an empty array-index node.
    pub fn new_index() -> Node {
        Node::Index(IndexData::default())
    }

    /// Creates an array-index node for a collection and index expression.
    pub fn new_index_with_values(children: Vec<Node>, index: Node) -> Node {
        Node::Index(IndexData {
            children,
            index: Box::new(index),
        })
    }

    /// Creates a numeric-literal node.
    pub fn new_constant(value: f64) -> Node {
        Node::Constant(VarData {
            name: value.to_string(),
            id: None,
            const_value: value,
            children: Vec::new(),
        })
    }

    /// Creates a logical conjunction with two operands.
    pub fn new_and_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::And(BoolData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates a logical disjunction with two operands.
    pub fn new_or_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Or(BoolData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates a logical negation around one operand.
    pub fn new_not_with_value(value: Node) -> Node {
        let mut node = Node::Not(BoolData::default());
        node.add_child(value);
        node
    }

    /// Creates an equality comparison.
    pub fn new_equal_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Equal(CompData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates an inequality comparison.
    pub fn new_not_equal_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::NotEqual(CompData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates a greater-than comparison.
    pub fn new_superior_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Superior(CompData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates a less-than comparison.
    pub fn new_inferior_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::Inferior(CompData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates a greater-than-or-equal comparison.
    pub fn new_superior_or_equal_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::SuperiorOrEqual(CompData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates a less-than-or-equal comparison.
    pub fn new_inferior_or_equal_with_values(left: Node, right: Node) -> Node {
        let mut node = Node::InferiorOrEqual(CompData::default());
        node.add_child(left);
        node.add_child(right);
        node
    }

    /// Creates an array literal from `values`.
    pub fn new_list_with_values(values: Vec<Node>) -> Node {
        Node::List(NodeData { children: values })
    }

    /// Creates an operation that appends `value` to `list`.
    pub fn new_append_with_values(list: Node, value: Node) -> Node {
        let mut node = Node::Append(NodeData::default());
        node.add_child(list);
        node.add_child(value);
        node
    }

    /// Creates a mean operation over an array expression.
    pub fn new_mean_with_values(values: Node) -> Node {
        let mut node = Node::Mean(NodeData::default());
        node.add_child(values);
        node
    }

    /// Creates a standard-deviation operation over an array expression.
    pub fn new_std_with_values(values: Node) -> Node {
        let mut node = Node::Std(NodeData::default());
        node.add_child(values);
        node
    }

    /// Creates an empty assignment node.
    pub fn new_assign() -> Node {
        Node::Assign(NodeData::default())
    }

    /// Creates an empty logical-conjunction node.
    pub fn new_and() -> Node {
        Node::And(BoolData::default())
    }

    /// Creates an empty logical-disjunction node.
    pub fn new_or() -> Node {
        Node::Or(BoolData::default())
    }

    /// Creates an empty logical-negation node.
    pub fn new_not() -> Node {
        Node::Not(BoolData::default())
    }

    /// Creates an empty greater-than node.
    pub fn new_superior() -> Node {
        Node::Superior(CompData::default())
    }

    /// Creates an empty less-than node.
    pub fn new_inferior() -> Node {
        Node::Inferior(CompData::default())
    }

    /// Creates an empty greater-than-or-equal node.
    pub fn new_superior_or_equal() -> Node {
        Node::SuperiorOrEqual(CompData::default())
    }

    /// Creates an empty equality node.
    pub fn new_equal() -> Node {
        Node::Equal(CompData::default())
    }

    /// Creates an empty conditional node.
    pub fn new_if() -> Node {
        Node::If(IfData::default())
    }

    /// Creates an empty unary-plus node.
    pub fn new_unary_plus() -> Node {
        Node::UnaryPlus(NodeData::default())
    }

    /// Creates an empty unary-minus node.
    pub fn new_unary_minus() -> Node {
        Node::UnaryMinus(NodeData::default())
    }

    /// Creates an empty less-than-or-equal node.
    pub fn new_inferior_or_equal() -> Node {
        Node::InferiorOrEqual(CompData::default())
    }

    /// Creates an empty inequality node.
    pub fn new_not_equal() -> Node {
        Node::NotEqual(CompData::default())
    }

    /// Creates a Boolean true literal.
    pub fn new_true() -> Node {
        Node::True
    }

    /// Creates a Boolean false literal.
    pub fn new_false() -> Node {
        Node::False
    }

    /// Creates an empty payment node.
    pub fn new_pays() -> Node {
        Node::Pays(PaysData::default())
    }

    /// Creates an FX spot observation.
    pub fn new_spot(first: Currency, second: Currency, date: Option<Date>) -> Node {
        Node::Spot(SpotData {
            underlying: SpotUnderlying::FX { first, second },
            date,
            id: None,
        })
    }

    /// Creates an equity spot observation.
    pub fn new_equity_spot(name: String, date: Option<Date>) -> Node {
        Node::Spot(SpotData {
            underlying: SpotUnderlying::Equity(name),
            date,
            id: None,
        })
    }

    /// Creates a discount-factor observation.
    pub fn new_df(date: Date, curve: Option<String>) -> Node {
        Node::DF(DFData {
            date,
            curve,
            id: None,
        })
    }

    /// Creates a forward-rate index observation over an accrual period.
    pub fn new_rate_index(name: String, start: Date, end: Date) -> Node {
        Node::RateIndex(RateIndexData {
            name,
            start,
            end,
            id: None,
        })
    }

    /// Creates a power operation from its base and exponent.
    pub fn new_pow_with_values(base: Node, exponent: Node) -> Node {
        let mut node = Node::Pow(NodeData::default());
        node.add_child(base);
        node.add_child(exponent);
        node
    }

    /// Creates an empty range node.
    pub fn new_range() -> Node {
        Node::Range(NodeData::default())
    }

    /// Creates an empty array-literal node.
    pub fn new_list() -> Node {
        Node::List(NodeData::default())
    }

    /// Creates a loop over `node` using `var` and the supplied body.
    pub fn new_for_each(var: String, node: Box<Node>, children: Vec<Node>) -> Node {
        Node::ForEach(ForEachData {
            var,
            children,
            node,
            id: None,
        })
    }

    /// Appends a child expression to a composite node.
    ///
    /// # Panics
    /// Panics when called on a leaf node or directly on a Boolean literal.
    pub fn add_child(&mut self, child: Node) {
        match self {
            Node::Base(inner) => inner.children.push(child),
            Node::Add(data) => data.children.push(child),
            Node::Subtract(data) => data.children.push(child),
            Node::Multiply(data) => data.children.push(child),
            Node::Divide(data) => data.children.push(child),
            Node::Variable(data) => data.children.push(child),
            Node::Assign(data) => data.children.push(child),
            Node::And(data) => data.children.push(child),
            Node::Or(data) => data.children.push(child),
            Node::Not(data) => data.children.push(child),
            Node::Superior(data) => data.children.push(child),
            Node::Inferior(data) => data.children.push(child),
            Node::SuperiorOrEqual(data) => data.children.push(child),
            Node::InferiorOrEqual(data) => data.children.push(child),
            Node::Equal(data) => data.children.push(child),
            Node::If(data) => data.children.push(child),
            Node::UnaryPlus(data) => data.children.push(child),
            Node::UnaryMinus(data) => data.children.push(child),
            Node::Min(data) => data.children.push(child),
            Node::Max(data) => data.children.push(child),
            Node::Exp(data) => data.children.push(child),
            Node::Ln(data) => data.children.push(child),
            Node::Fif(data) => data.children.push(child),
            Node::Pow(data) => data.children.push(child),
            Node::Cvg(data) => data.children.push(child),
            Node::Append(data) => data.children.push(child),
            Node::Mean(data) => data.children.push(child),
            Node::Std(data) => data.children.push(child),
            Node::Index(data) => data.children.push(child),
            Node::NotEqual(data) => data.children.push(child),
            Node::Pays(data) => data.children.push(child),
            Node::ForEach(data) => data.children.push(child),
            Node::Range(data) => data.children.push(child),
            Node::List(data) => data.children.push(child),
            Node::Spot(_) => panic!("Cannot add child to spot node"),
            Node::DF(_) => panic!("Cannot add child to df node"),
            Node::RateIndex(_) => panic!("Cannot add child to rate index node"),
            Node::True => panic!("Cannot add child to true node"),
            Node::False => panic!("Cannot add child to false node"),
            Node::Constant(_) => panic!("Cannot add child to constant node"),
            Node::String(_) => panic!("Cannot add child to string node"),
        }
    }

    /// Returns the children of a composite node.
    ///
    /// # Panics
    /// Panics for leaf nodes and conditional nodes whose branches require
    /// structured access.
    pub fn children(&self) -> &Vec<Node> {
        match self {
            Node::Base(data) => &data.children,
            Node::Add(data) => &data.children,
            Node::Subtract(data) => &data.children,
            Node::Multiply(data) => &data.children,
            Node::Divide(data) => &data.children,
            Node::Variable(data) => &data.children,
            Node::Assign(data) => &data.children,
            Node::And(data) => &data.children,
            Node::Or(data) => &data.children,
            Node::Not(data) => &data.children,
            Node::Superior(data) => &data.children,
            Node::Inferior(data) => &data.children,
            Node::SuperiorOrEqual(data) => &data.children,
            Node::InferiorOrEqual(data) => &data.children,
            Node::Equal(data) => &data.children,
            Node::If(_) => panic!("Cannot get children from if node directly"),
            Node::UnaryPlus(data) => &data.children,
            Node::UnaryMinus(data) => &data.children,
            Node::Min(data) => &data.children,
            Node::Max(data) => &data.children,
            Node::Exp(data) => &data.children,
            Node::Ln(data) => &data.children,
            Node::Fif(data) => &data.children,
            Node::Pow(data) => &data.children,
            Node::Cvg(data) => &data.children,
            Node::Append(data) => &data.children,
            Node::Mean(data) => &data.children,
            Node::Std(data) => &data.children,
            Node::Index(data) => &data.children,
            Node::NotEqual(data) => &data.children,
            Node::Pays(data) => &data.children,
            Node::Range(data) => &data.children,
            Node::List(data) => &data.children,
            Node::ForEach(data) => &data.children,
            Node::Spot(_) => panic!("Cannot get children from spot node"),
            Node::DF(_) => panic!("Cannot get children from df node"),
            Node::RateIndex(_) => {
                panic!("Cannot get children from rate index node")
            }
            Node::True => panic!("Cannot get children from true node"),
            Node::False => panic!("Cannot get children from false node"),
            Node::Constant(_) => panic!("Cannot get children from constant node"),
            Node::String(_) => panic!("Cannot get children from string node"),
        }
    }

    /// Returns mutable access to the children of a composite node.
    ///
    /// # Panics
    /// Panics for leaf nodes and conditional nodes whose branches require
    /// structured access.
    pub fn children_mut(&mut self) -> &mut Vec<Node> {
        match self {
            Node::Base(data) => &mut data.children,
            Node::Add(data) => &mut data.children,
            Node::Subtract(data) => &mut data.children,
            Node::Multiply(data) => &mut data.children,
            Node::Divide(data) => &mut data.children,
            Node::Variable(data) => &mut data.children,
            Node::Assign(data) => &mut data.children,
            Node::And(data) => &mut data.children,
            Node::Or(data) => &mut data.children,
            Node::Not(data) => &mut data.children,
            Node::Superior(data) => &mut data.children,
            Node::Inferior(data) => &mut data.children,
            Node::SuperiorOrEqual(data) => &mut data.children,
            Node::InferiorOrEqual(data) => &mut data.children,
            Node::Equal(data) => &mut data.children,
            Node::If(_) => panic!("Cannot get children from if node directly"),
            Node::UnaryPlus(data) => &mut data.children,
            Node::UnaryMinus(data) => &mut data.children,
            Node::Min(data) => &mut data.children,
            Node::Max(data) => &mut data.children,
            Node::Exp(data) => &mut data.children,
            Node::Ln(data) => &mut data.children,
            Node::Fif(data) => &mut data.children,
            Node::Pow(data) => &mut data.children,
            Node::Cvg(data) => &mut data.children,
            Node::Append(data) => &mut data.children,
            Node::Mean(data) => &mut data.children,
            Node::Std(data) => &mut data.children,
            Node::Index(data) => &mut data.children,
            Node::NotEqual(data) => &mut data.children,
            Node::Pays(data) => &mut data.children,
            Node::Range(data) => &mut data.children,
            Node::List(data) => &mut data.children,
            Node::ForEach(data) => &mut data.children,
            Node::Spot(_) => panic!("Cannot get children from spot node"),
            Node::DF(_) => panic!("Cannot get children from df node"),
            Node::RateIndex(_) => {
                panic!("Cannot get children from rate index node")
            }
            Node::True => panic!("Cannot get children from true node"),
            Node::False => panic!("Cannot get children from false node"),
            Node::Constant(_) => panic!("Cannot get children from constant node"),
            Node::String(_) => panic!("Cannot get children from string node"),
        }
    }
}

impl Visitable for Node {
    type Output = ();
    fn accept(&mut self, visitor: &impl NodeVisitor) {
        visitor.visit(self);
    }
}

impl ConstVisitable for Node {
    type Output = ();
    fn const_accept(&self, visitor: &impl NodeConstVisitor) {
        visitor.const_visit(self);
    }
}

#[cfg(test)]
mod tests {
    use super::{CompData, IfData, Node};
    use crate::utils::errors::Result;

    #[test]
    fn conditional_preserves_an_empty_true_branch_and_both_payment_amounts() -> Result<()> {
        let payments = vec![Node::new_constant(100.0), Node::new_constant(25.0)];
        let conditional = IfData::new(Node::False, Vec::new(), Some(payments));
        let (condition, when_true, when_false) = conditional.branches()?;
        assert_eq!(condition, &Node::False);
        assert!(when_true.is_empty());
        assert_eq!(
            when_false,
            &[Node::new_constant(100.0), Node::new_constant(25.0)]
        );
        assert!(IfData::default().branches().is_err());
        Ok(())
    }

    #[test]
    fn a_discrete_comparison_needs_observations_on_both_sides_of_the_strike() -> Result<()> {
        let mut comparison = CompData::default();
        assert_eq!(comparison.discrete_bounds(), None);
        comparison.set_discrete_bounds(-0.02, 0.01)?;
        for (lower, upper) in [
            (0.0, 0.01),
            (-0.01, 0.0),
            (f64::NAN, 1.0),
            (-1.0, f64::INFINITY),
        ] {
            assert!(comparison.set_discrete_bounds(lower, upper).is_err());
        }
        assert_eq!(comparison.discrete_bounds(), Some((-0.02, 0.01)));
        Ok(())
    }
}
