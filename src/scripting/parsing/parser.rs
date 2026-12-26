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

use std::cell::RefCell;

use crate::{
    currencies::currency::Currency,
    scripting::{
        nodes::node::*,
        parsing::lexer::{Token, Tokenize},
    },
    time::{date::Date, daycounter::DayCounter},
};

/// Parses a token stream into a payoff script syntax tree.
pub struct Parser {
    tokens: RefCell<Vec<Token>>,
    position: RefCell<usize>,
    line: RefCell<usize>,
    column: RefCell<usize>,
    reserved_keywords: Vec<String>,
}

impl Parser {
    /// Creates a parser over an ordered token stream.
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens: RefCell::new(tokens),
            position: RefCell::new(0),
            line: RefCell::new(1),
            column: RefCell::new(1),
            reserved_keywords: vec![
                "if".to_string(),
                "else".to_string(),
                "and".to_string(),
                "or".to_string(),
                "true".to_string(),
                "false".to_string(),
                "Spot".to_string(),
                "RateIndex".to_string(),
                "Df".to_string(),
                "pays".to_string(),
                "exp".to_string(),
                "ln".to_string(),
                "pow".to_string(),
                "min".to_string(),
                "max".to_string(),
                "cvg".to_string(),
                "fif".to_string(),
                "in".to_string(),
                "range".to_string(),
            ],
        }
    }

    /// Parses all tokens into a root AST node.
    ///
    /// # Errors
    /// Returns an error when the token stream violates the scripting grammar.
    pub fn parse(&self) -> Result<Node> {
        let mut expressions = Vec::new();
        while self.current_token() != Token::EOF {
            if self.current_token() == Token::Newline {
                self.advance();
                continue;
            }
            let expr = self.parse_expression()?;
            expressions.push(expr);
        }
        Ok(Node::Base(NodeData {
            children: expressions,
        }))
    }
}

impl Parser {
    /// Check if the word is a reserved keyword
    fn expect_not_reserved(&self, word: &str) -> Result<()> {
        if self.reserved_keywords.contains(&word.to_string()) {
            Err(self.invalid_syntax_err("Reserved keyword"))
        } else {
            Ok(())
        }
    }

    /// Get the current token
    fn current_token(&self) -> Token {
        self.tokens
            .borrow()
            .get(*self.position.borrow())
            .cloned()
            .unwrap_or(Token::EOF)
    }

    /// Returns the next token without advancing the parser, or the end marker when exhausted.
    fn peek_token(&self) -> Token {
        self.tokens
            .borrow()
            .get(*self.position.borrow() + 1)
            .cloned()
            .unwrap_or(Token::EOF)
    }

    /// Advance the position in the tokens
    fn advance(&self) {
        let mut pos = self.position.borrow_mut();
        let mut line = self.line.borrow_mut();
        let mut column = self.column.borrow_mut();
        let tokens = self.tokens.borrow();

        loop {
            let current_token = tokens.get(*pos + 1).cloned().unwrap_or(Token::EOF);
            match current_token {
                Token::Newline => {
                    *line += 1;
                    *column = 1;
                    *pos += 1;
                }
                _ => {
                    *column += {
                        let token_str = format!("{:?}", current_token);
                        token_str.len()
                    };
                    *pos += 1;
                    break;
                }
            }
        }
    }

    /// Create a new error for invalid syntax
    fn invalid_syntax_err(&self, msg: &str) -> QSError {
        let line = *self.line.borrow();
        let column = *self.column.borrow();
        QSError::ParsingErr(format!(
            "Error at line {}, column {}: {}",
            line, column, msg
        ))
    }

    /// Adds the current parser line, column and operation to an existing error.
    fn parsing_context(&self, error: QSError, operation: &str) -> QSError {
        error.context(format!(
            "{operation} at line {}, column {}",
            self.line.borrow(),
            self.column.borrow()
        ))
    }

    /// Create a new error for unexpected token
    fn unexpected_token_err(&self, expected: Token, received: Token) -> QSError {
        let line = *self.line.borrow();
        let column = *self.column.borrow();
        QSError::ParsingErr(format!(
            "Error at line {}, column {}: Expected token {:?}, found {:?}",
            line, column, expected, received
        ))
    }

    /// Expect a token, if it is not the current token, return an error
    fn expect_token(&self, expected: Token) -> Result<()> {
        if self.current_token() == expected {
            Ok(())
        } else {
            Err(self.unexpected_token_err(expected, self.current_token()))
        }
    }

    /// Parses one statement, including assignments, payments and control flow.
    fn parse_expression(&self) -> Result<Node> {
        match self.current_token() {
            Token::If => self.parse_if(),
            Token::For => self.parse_for(),
            Token::Pays => {
                let expr = self.parse_pays()?;
                if self.current_token() == Token::Semicolon {
                    self.advance();
                }
                Ok(expr)
            }
            Token::EOF => Err(self.invalid_syntax_err("Unexpected end of expression")),
            _ => {
                if let Token::Identifier(_) = self.current_token() {
                    match self.peek_token() {
                        Token::Assign => {
                            let lhs = self.parse_variable()?;
                            self.parse_assign(lhs)
                        }
                        Token::PlusAssign
                        | Token::MinusAssign
                        | Token::MultiplyAssign
                        | Token::DivideAssign => {
                            let lhs = self.parse_variable()?;
                            self.parse_compound_assign(lhs)
                        }
                        Token::Pays => {
                            let lhs = self.parse_variable()?;
                            let pays_expr = self.parse_pays()?;
                            if self.current_token() == Token::Semicolon {
                                self.advance();
                            }
                            let rhs = Node::Add(NodeData {
                                children: vec![lhs.clone(), pays_expr],
                            });
                            Ok(Node::Assign(NodeData {
                                children: vec![lhs, rhs],
                            }))
                        }
                        _ => {
                            let expr = self.parse_expr()?;
                            self.expect_token(Token::Semicolon)?;
                            self.advance();
                            Ok(expr)
                        }
                    }
                } else {
                    let expr = self.parse_expr()?;
                    self.expect_token(Token::Semicolon)?;
                    self.advance();
                    Ok(expr)
                }
            }
        }
    }

    /// Parse a pays expression
    fn parse_pays(&self) -> Result<Node> {
        self.expect_token(Token::Pays)?;
        self.advance();
        let mut pays = Vec::new();
        while self.current_token() != Token::EOF
            && self.current_token() != Token::Semicolon
            && self.current_token() != Token::CloseParen
            && self.current_token() != Token::On
            && self.current_token() != Token::In
        {
            let expr = self.parse_expr()?;
            pays.push(expr);
        }

        let mut pay_date = None;
        if self.current_token() == Token::On {
            self.advance();
            let date_str = match self.parse_string()? {
                Node::String(s) => s,
                _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
            };
            pay_date = Some(
                Date::from_str(&date_str, "%Y-%m-%d")
                    .map_err(|error| self.parsing_context(error, "parsing date"))?,
            );
        }

        let mut currency = None;
        if self.current_token() == Token::In {
            self.advance();
            let ccy_str = match self.parse_string()? {
                Node::String(s) => s,
                _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
            };
            currency = Some(
                Currency::try_from(ccy_str)
                    .map_err(|error| self.parsing_context(error, "parsing currency"))?,
            );
        }

        Ok(Node::Pays(PaysData {
            children: pays,
            date: pay_date,
            currency,
            id: None,
            df_id: None,
            spot_id: None,
        }))
    }

    /// Parse an if expression
    fn parse_if(&self) -> Result<Node> {
        self.expect_token(Token::If)?;
        self.advance();
        let condition = self.parse_conditions()?;

        self.expect_token(Token::OpenCurlyParen)?;
        self.advance();

        let mut if_body = Vec::new();
        while self.current_token() != Token::CloseCurlyParen {
            if self.current_token() == Token::EOF {
                return Err(self.invalid_syntax_err("Unexpected end of input in if body"));
            }
            let expr = self.parse_expression()?;
            if_body.push(expr);
        }
        self.advance();
        let mut else_index = None;
        if self.current_token() == Token::Else {
            self.advance();
            self.expect_token(Token::OpenCurlyParen)?;
            self.advance();

            // `children[0]` is the condition, so the else branch starts one
            // position after the number of statements in the true branch.
            // All evaluators treat `first_else` as an absolute child index.
            else_index = Some(if_body.len() + 1);

            while self.current_token() != Token::CloseCurlyParen {
                if self.current_token() == Token::EOF {
                    return Err(self.invalid_syntax_err("Unexpected end of input in else body"));
                }
                let expr = self.parse_expression()?;
                if_body.push(expr);
            }
            self.advance();
        }

        let mut nodes = condition;
        nodes.append(&mut if_body);

        Ok(Node::If(IfData {
            children: nodes,
            first_else: else_index,
            affected_vars: Vec::new(),
        }))
    }

    /// Parse a for-each loop: `for <var> in <expr> { <body> }`.
    fn parse_for(&self) -> Result<Node> {
        self.expect_token(Token::For)?;
        self.advance();

        let var_name = match self.current_token() {
            Token::Identifier(name) => {
                self.expect_not_reserved(&name)?;
                self.advance();
                name
            }
            _ => return Err(self.invalid_syntax_err("Expected variable name")),
        };

        match self.current_token() {
            Token::In => self.advance(),
            Token::Identifier(ref s) if s == "in" => self.advance(),
            _ => return Err(self.invalid_syntax_err("Expected 'in' after variable")),
        }

        let iter_expr = Box::new(self.parse_expr()?);

        self.expect_token(Token::OpenCurlyParen)?;
        self.advance();

        let mut body = Vec::new();
        while self.current_token() != Token::CloseCurlyParen {
            if self.current_token() == Token::EOF {
                return Err(self.invalid_syntax_err("Unexpected end of input in for body"));
            }
            let expr = self.parse_expression()?;
            body.push(expr);
        }
        self.advance();

        Ok(Node::new_for_each(var_name, iter_expr, body))
    }

    /// Parse a variable
    fn parse_variable(&self) -> Result<Node> {
        match self.current_token() {
            Token::Identifier(name) => {
                self.expect_not_reserved(&name)?;
                self.advance();
                Ok(Node::new_variable(name))
            }
            _ => Err(self
                .unexpected_token_err(Token::Identifier("Any".to_string()), self.current_token())),
        }
    }

    /// Parse a string
    fn parse_string(&self) -> Result<Node> {
        match self.current_token() {
            Token::String(string) => {
                self.advance();
                Ok(Node::new_string(string))
            }
            _ => Err(self.invalid_syntax_err("Invalid string, expected string literal")),
        }
    }

    /// Parses the right-hand side of a variable assignment.
    fn parse_assign(&self, lhs: Node) -> Result<Node> {
        self.expect_token(Token::Assign)?;
        self.advance();
        let rhs = self.parse_expr()?;
        self.expect_token(Token::Semicolon)?;
        self.advance();
        Ok(Node::new_asign_with_values(lhs, rhs))
    }

    /// Rewrites a compound assignment into its arithmetic expression and variable assignment.
    fn parse_compound_assign(&self, lhs: Node) -> Result<Node> {
        let op = self.current_token();
        self.advance();
        let rhs = self.parse_expr()?;
        self.expect_token(Token::Semicolon)?;
        self.advance();
        let rhs_expr = match op {
            Token::PlusAssign => Node::new_add_with_values(lhs.clone(), rhs),
            Token::MinusAssign => Node::new_subtract_with_values(lhs.clone(), rhs),
            Token::MultiplyAssign => Node::new_multiply_with_values(lhs.clone(), rhs),
            Token::DivideAssign => Node::new_divide_with_values(lhs.clone(), rhs),
            _ => unreachable!(),
        };
        Ok(Node::new_asign_with_values(lhs, rhs_expr))
    }

    /// Parse a constant
    fn parse_constant(&self) -> Result<Node> {
        match self.current_token() {
            Token::Value(value, boolean) => {
                self.advance();
                match boolean {
                    Some(true) => Ok(Node::True),
                    Some(false) => Ok(Node::False),
                    None => match value {
                        Some(v) => Ok(Node::new_constant(v)),
                        None => Err(self.invalid_syntax_err("Invalid constant")),
                    },
                }
            }
            _ => Err(self.invalid_syntax_err("Invalid constant")),
        }
    }

    /// Parse a condition
    fn parse_conditions(&self) -> Result<Vec<Node>> {
        let mut conditions = Vec::new();
        let mut condition = self.parse_condition_element()?;

        while matches!(self.current_token(), Token::And | Token::Or) {
            let operator = self.current_token();
            self.advance();

            let rhs = self.parse_condition_element()?;
            condition = match operator {
                Token::And => Node::new_and_with_values(condition, rhs),
                Token::Or => Node::new_or_with_values(condition, rhs),
                _ => return Err(self.invalid_syntax_err("Invalid operator")),
            };
        }
        conditions.push(condition);
        Ok(conditions)
    }

    /// Parses an arithmetic expression with an optional comparison.
    fn parse_condition_element(&self) -> Result<Node> {
        let lhs = self.parse_arith_expr()?;

        let comparator = self.current_token();
        match comparator {
            Token::Equal
            | Token::NotEqual
            | Token::Superior
            | Token::Inferior
            | Token::SuperiorOrEqual
            | Token::InferiorOrEqual => {
                self.advance();
                let rhs = self.parse_arith_expr()?;
                let comparison_node = match comparator {
                    Token::Equal => Node::new_equal_with_values(lhs, rhs),
                    Token::NotEqual => Node::new_not_equal_with_values(lhs, rhs),
                    Token::Superior => Node::new_superior_with_values(lhs, rhs),
                    Token::Inferior => Node::new_inferior_with_values(lhs, rhs),
                    Token::SuperiorOrEqual => Node::new_superior_or_equal_with_values(lhs, rhs),
                    Token::InferiorOrEqual => Node::new_inferior_or_equal_with_values(lhs, rhs),
                    _ => return Err(self.invalid_syntax_err("Invalid comparison operator")),
                };

                Ok(comparison_node)
            }
            _ => {
                // The condition is a boolean expression by itself
                Ok(lhs)
            }
        }
    }

    /// Parses arguments up to the closing parenthesis.
    fn parse_function_args(&self) -> Result<Vec<Node>> {
        self.expect_token(Token::OpenParen)?;
        self.advance();
        let mut args = Vec::new();
        while self.current_token() != Token::CloseParen {
            let arg = self.parse_expr()?;
            args.push(arg);
            match self.current_token() {
                Token::Comma => self.advance(),
                Token::CloseParen => (),
                _ => return Err(self.invalid_syntax_err("Expected comma or closing parenthesis")),
            };
        }
        Ok(args)
    }

    /// Parse a list literal
    fn parse_list(&self) -> Result<Node> {
        self.expect_token(Token::OpenBracket)?;
        self.advance();
        let mut elements = Vec::new();
        while self.current_token() != Token::CloseBracket {
            let elem = self.parse_expr()?;
            elements.push(elem);
            match self.current_token() {
                Token::Comma => self.advance(),
                Token::CloseBracket => (),
                _ => return Err(self.invalid_syntax_err("Expected comma or closing bracket")),
            };
        }
        self.expect_token(Token::CloseBracket)?;
        self.advance();
        Ok(Node::new_list_with_values(elements))
    }

    /// Parse a variable, constant, parentheses or function
    fn parse_var_const_func(&self) -> Result<Node> {
        // Parenthesised expression
        if self.current_token() == Token::OpenParen {
            self.advance();
            let expr = self.parse_expr()?;
            self.expect_token(Token::CloseParen)?;
            self.advance();
            return Ok(expr);
        }

        // Unary operators
        if self.current_token() == Token::Plus {
            self.advance();
            return self.parse_var_const_func();
        }

        if self.current_token() == Token::Minus {
            self.advance();
            match self.current_token() {
                Token::Value(Some(v), None) => {
                    self.advance();
                    return Ok(Node::new_constant(-v));
                }
                _ => {
                    let expr = self.parse_var_const_func()?;
                    let mut node = Node::new_unary_minus();
                    node.add_child(expr);
                    return Ok(node);
                }
            }
        }

        // List literal
        if self.current_token() == Token::OpenBracket {
            let list = self.parse_list()?;
            return self.parse_postfix(list);
        }

        // Check if the current token is a constant
        let try_const = self.parse_constant();
        if try_const.is_ok() {
            return try_const;
        }

        // Check if the current token is a string
        let try_string = self.parse_string();
        if try_string.is_ok() {
            return try_string;
        }

        // Check if the current token is a function or a `pays` expression
        let mut min_args = 0;
        let mut max_args = 0;
        let mut expr = None;
        match self.current_token() {
            Token::Pays => {
                return self.parse_pays();
            }
            Token::Identifier(name) => match name.as_str() {
                "ln" => {
                    min_args = 1;
                    max_args = 1;
                    expr = Some(Node::new_ln());
                }
                "exp" => {
                    min_args = 1;
                    max_args = 1;
                    expr = Some(Node::new_exp());
                }
                "pow" => {
                    min_args = 2;
                    max_args = 2;
                    expr = Some(Node::new_pow());
                }
                "min" => {
                    min_args = 2;
                    max_args = 100;
                    expr = Some(Node::new_min());
                }
                "max" => {
                    min_args = 2;
                    max_args = 100;
                    expr = Some(Node::new_max());
                }
                "cvg" => {
                    min_args = 3;
                    max_args = 3;
                    expr = Some(Node::new_cvg());
                }
                "fif" => {
                    min_args = 4;
                    max_args = 4;
                    expr = Some(Node::new_fif());
                }
                "range" => {
                    min_args = 2;
                    max_args = 2;
                    expr = Some(Node::new_range());
                }
                "Spot" => {
                    return self.parse_spot();
                }
                "Df" => {
                    return self.parse_df();
                }
                "RateIndex" => {
                    return self.parse_rate_index();
                }
                _ => (),
            },
            _ => {
                return Err(self.invalid_syntax_err(&format!(
                    "Expected expression, found {:?}",
                    self.current_token()
                )))
            }
        }
        if let Some(mut expr) = expr {
            self.advance();
            let args = self.parse_function_args()?;
            self.expect_token(Token::CloseParen)?;
            self.advance();
            if args.len() < min_args || args.len() > max_args {
                return Err(self.invalid_syntax_err("Invalid number of arguments"));
            }

            if matches!(expr, Node::Cvg(_)) {
                if let [a, b, c] = &args[..] {
                    let get_str = |n: Node| match n {
                        Node::String(s) => Ok(s.clone()),
                        _ => Err(self.invalid_syntax_err("Invalid argument, expected string")),
                    };
                    let s1 = get_str((*a).clone())?;
                    let s2 = get_str((*b).clone())?;
                    let s3 = get_str((*c).clone())?;
                    Date::from_str(&s1, "%Y-%m-%d")
                        .map_err(|error| self.parsing_context(error, "parsing date"))?;
                    Date::from_str(&s2, "%Y-%m-%d")
                        .map_err(|error| self.parsing_context(error, "parsing date"))?;
                    DayCounter::try_from(s3)
                        .map_err(|error| self.parsing_context(error, "parsing day counter"))?;
                } else {
                    return Err(self.invalid_syntax_err("Invalid number of arguments"));
                }
            }

            args.into_iter().for_each(|arg| expr.add_child(arg));
            return Ok(expr);
        }

        // Check if the current token is a variable
        let var = self.parse_variable()?;
        self.parse_postfix(var)
    }

    /// Parses supported method-style postfix operations following an expression.
    fn parse_postfix(&self, mut expr: Node) -> Result<Node> {
        loop {
            if self.current_token() == Token::Dot {
                self.advance();
                let method = match self.current_token() {
                    Token::Identifier(name) => {
                        self.advance();
                        name
                    }
                    _ => return Err(self.invalid_syntax_err("Expected method name")),
                };
                let args = self.parse_function_args()?;
                self.expect_token(Token::CloseParen)?;
                self.advance();
                expr = match method.as_str() {
                    "append" => {
                        if args.len() != 1 {
                            return Err(self.invalid_syntax_err("append expects one argument"));
                        }
                        Node::new_append_with_values(expr, args[0].clone())
                    }
                    "mean" => {
                        if !args.is_empty() {
                            return Err(self.invalid_syntax_err("mean expects no arguments"));
                        }
                        Node::new_mean_with_values(expr)
                    }
                    "std" => {
                        if !args.is_empty() {
                            return Err(self.invalid_syntax_err("std expects no arguments"));
                        }
                        Node::new_std_with_values(expr)
                    }
                    _ => return Err(self.invalid_syntax_err("Unknown method")),
                };
            } else if self.current_token() == Token::OpenBracket {
                self.advance();
                let idx = self.parse_expr()?;
                self.expect_token(Token::CloseBracket)?;
                self.advance();
                expr = Node::new_index_with_values(vec![expr], idx);
            } else {
                break;
            }
        }
        Ok(expr)
    }

    /// Parse a spot expression
    fn parse_spot(&self) -> Result<Node> {
        self.expect_token(Token::Identifier("Spot".to_string()))?;
        self.advance();
        self.expect_token(Token::OpenParen)?;
        self.advance();
        let first_str = match self.parse_string()? {
            Node::String(s) => s,
            _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
        };

        // Non-currency first argument => equity spot: Spot("AAPL"[, "date"]).
        let Ok(first) = Currency::try_from(first_str.clone()) else {
            let mut date: Option<Date> = None;
            if self.current_token() == Token::Comma {
                self.advance();
                let date_str = match self.parse_string()? {
                    Node::String(s) => s,
                    _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
                };
                date = Some(
                    Date::from_str(&date_str, "%Y-%m-%d")
                        .map_err(|error| self.parsing_context(error, "parsing date"))?,
                );
            }
            self.expect_token(Token::CloseParen)?;
            self.advance();
            return Ok(Node::new_equity_spot(first_str, date));
        };

        let mut second: Currency = Currency::USD;
        let mut date: Option<Date> = None;
        if self.current_token() == Token::Comma {
            self.advance();
            match self.parse_string()? {
                Node::String(s) => {
                    second = Currency::try_from(s)
                        .map_err(|error| self.parsing_context(error, "parsing currency"))?;
                }
                _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
            }
            if self.current_token() == Token::Comma {
                self.advance();
                let date_str = match self.parse_string()? {
                    Node::String(s) => s,
                    _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
                };
                date = Some(
                    Date::from_str(&date_str, "%Y-%m-%d")
                        .map_err(|error| self.parsing_context(error, "parsing date"))?,
                );
            }
        }
        self.expect_token(Token::CloseParen)?;
        self.advance();
        Ok(Node::new_spot(first, second, date))
    }

    /// Parses a dated discount-factor request from the script expression.
    fn parse_df(&self) -> Result<Node> {
        self.expect_token(Token::Identifier("Df".to_string()))?;
        self.advance();
        self.expect_token(Token::OpenParen)?;
        self.advance();
        let date_str = match self.parse_string()? {
            Node::String(s) => s,
            _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
        };
        let date = Date::from_str(&date_str, "%Y-%m-%d")
            .map_err(|error| self.parsing_context(error, "parsing date"))?;
        let mut curve: Option<String> = None;
        if self.current_token() == Token::Comma {
            self.advance();
            match self.parse_string()? {
                Node::String(s) => curve = Some(s),
                _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
            }
        }
        self.expect_token(Token::CloseParen)?;
        self.advance();
        Ok(Node::new_df(date, curve))
    }

    /// Parses a named rate-index expression and its required arguments.
    fn parse_rate_index(&self) -> Result<Node> {
        self.expect_token(Token::Identifier("RateIndex".to_string()))?;
        self.advance();
        self.expect_token(Token::OpenParen)?;
        self.advance();

        let name = match self.parse_string()? {
            Node::String(s) => s,
            _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
        };
        self.expect_token(Token::Comma)?;
        self.advance();
        let start_str = match self.parse_string()? {
            Node::String(s) => s,
            _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
        };
        self.expect_token(Token::Comma)?;
        self.advance();
        let end_str = match self.parse_string()? {
            Node::String(s) => s,
            _ => return Err(self.invalid_syntax_err("Invalid argument, expected string")),
        };
        self.expect_token(Token::CloseParen)?;
        self.advance();

        let start = Date::from_str(&start_str, "%Y-%m-%d")
            .map_err(|error| self.parsing_context(error, "parsing date"))?;
        let end = Date::from_str(&end_str, "%Y-%m-%d")
            .map_err(|error| self.parsing_context(error, "parsing date"))?;

        Ok(Node::new_rate_index(name, start, end))
    }

    /// Combines comparisons with logical or arithmetic operators.
    fn parse_expr(&self) -> Result<Node> {
        let mut lhs = self.parse_condition_element()?;

        while self.current_token() == Token::Plus
            || self.current_token() == Token::Minus
            || self.current_token() == Token::And
            || self.current_token() == Token::Or && self.current_token() != Token::EOF
        {
            let token = self.current_token();
            self.advance();
            match self.current_token() {
                Token::EOF => return Err(self.invalid_syntax_err("Unexpected end of expression")),
                _ => {
                    let rhs = self.parse_condition_element()?;
                    lhs = match token {
                        Token::Plus => Node::new_add_with_values(lhs, rhs),
                        Token::Minus => Node::new_subtract_with_values(lhs, rhs),
                        Token::And => Node::new_and_with_values(lhs, rhs),
                        Token::Or => Node::new_or_with_values(lhs, rhs),
                        _ => {
                            return Err(self.invalid_syntax_err("Invalid operator"));
                        }
                    };
                }
            }
        }
        Ok(lhs)
    }

    /// Parse arithmetic expressions with `+` and `-` operators.
    fn parse_arith_expr(&self) -> Result<Node> {
        let mut lhs = self.parse_expr_l2()?;

        while matches!(self.current_token(), Token::Plus | Token::Minus) {
            let op = self.current_token();
            self.advance();
            match self.current_token() {
                Token::EOF => return Err(self.invalid_syntax_err("Unexpected end of expression")),
                _ => {
                    let rhs = self.parse_expr_l2()?;
                    lhs = match op {
                        Token::Plus => Node::new_add_with_values(lhs, rhs),
                        Token::Minus => Node::new_subtract_with_values(lhs, rhs),
                        _ => unreachable!(),
                    };
                }
            }
        }
        Ok(lhs)
    }

    /// Parses products and quotients.
    fn parse_expr_l2(&self) -> Result<Node> {
        let mut lhs = self.parse_expr_l3()?;

        while self.current_token() == Token::Multiply
            || self.current_token() == Token::Divide && self.current_token() != Token::EOF
        {
            let token = self.current_token();
            self.advance();
            match self.current_token() {
                Token::EOF => return Err(self.invalid_syntax_err("Unexpected end of expression")),
                _ => {
                    let rhs = self.parse_expr_l3()?;
                    lhs = match token {
                        Token::Multiply => Node::new_multiply_with_values(lhs, rhs),
                        Token::Divide => Node::new_divide_with_values(lhs, rhs),
                        _ => {
                            return Err(self.invalid_syntax_err("Invalid operator"));
                        }
                    };
                }
            }
        }
        Ok(lhs)
    }

    /// Parses successive powers from left to right.
    fn parse_expr_l3(&self) -> Result<Node> {
        let mut lhs = self.parse_var_const_func()?;

        while self.current_token() == Token::Power && self.current_token() != Token::EOF {
            self.advance();
            match self.current_token() {
                Token::EOF => return Err(self.invalid_syntax_err("Unexpected end of expression")),
                _ => {
                    let rhs = self.parse_var_const_func()?;
                    lhs = Node::new_pow_with_values(lhs, rhs);
                }
            }
        }
        Ok(lhs)
    }
}

impl TryFrom<String> for Node {
    type Error = QSError;

    fn try_from(script: String) -> Result<Node> {
        let tokens = script.tokenize()?;
        let parser = Parser::new(tokens);
        parser.parse()
    }
}

impl std::str::FromStr for Node {
    type Err = QSError;

    fn from_str(script: &str) -> Result<Self> {
        Self::try_from(script.to_owned())
    }
}

impl TryFrom<&str> for Node {
    type Error = QSError;

    fn try_from(script: &str) -> Result<Node> {
        script.parse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scripting::parsing::lexer::Lexer;

    #[test]
    fn malformed_expression_uses_shared_parsing_error() {
        let error = Node::try_from("value = (1 + );").unwrap_err();
        assert!(matches!(error.root_cause(), QSError::ParsingErr(_)));
        assert!(error.to_string().contains("line 1"));
    }

    #[test]
    fn invalid_payment_date_preserves_date_parser_error() {
        let error = Node::try_from("value = 0; value pays 1 on \"invalid\";").unwrap_err();
        assert!(matches!(error.root_cause(), QSError::DateParsingErr(_)));
        assert!(error.to_string().contains("parsing date at line 1"));
    }

    #[test]
    fn test_negative_expression() {
        let script = "-5 + 3;".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![Node::new_add_with_values(
                Node::new_constant(-5.0),
                Node::new_constant(3.0),
            )],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn advance_skips_trailing_newlines() {
        for script in ["a = 1;", "a = 1;\n\n"] {
            let parser = Parser::new(Lexer::new(script.to_owned()).tokenize().unwrap());
            for token in [
                Token::Identifier("a".into()),
                Token::Assign,
                Token::Value(Some(1.0), None),
                Token::Semicolon,
            ] {
                assert_eq!(parser.current_token(), token, "{script:?}");
                parser.advance();
            }
            assert_eq!(parser.current_token(), Token::EOF, "{script:?}");
        }
    }

    #[test]
    fn test_paren_expr() {
        let script = "avg = (s1 + s2) / 2.0;".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![Node::new_asign_with_values(
                Node::new_variable("avg".to_string()),
                Node::new_divide_with_values(
                    Node::new_add_with_values(
                        Node::new_variable("s1".to_string()),
                        Node::new_variable("s2".to_string()),
                    ),
                    Node::new_constant(2.0),
                ),
            )],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn test_list_expression() {
        let script = "a = [1,2,3];".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![Node::new_asign_with_values(
                Node::new_variable("a".to_string()),
                Node::new_list_with_values(vec![
                    Node::new_constant(1.0),
                    Node::new_constant(2.0),
                    Node::new_constant(3.0),
                ]),
            )],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn test_list_with_variables() {
        let script = "x = 1; y = 2; a = [x, y];".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(
                    Node::new_variable("x".to_string()),
                    Node::new_constant(1.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("y".to_string()),
                    Node::new_constant(2.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("a".to_string()),
                    Node::new_list_with_values(vec![
                        Node::new_variable("x".to_string()),
                        Node::new_variable("y".to_string()),
                    ]),
                ),
            ],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn test_list_with_spot() {
        let script = "a = [Spot(\"USD\", \"EUR\")];".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![Node::new_asign_with_values(
                Node::new_variable("a".to_string()),
                Node::new_list_with_values(vec![Node::new_spot(
                    Currency::try_from("USD".to_string()).unwrap(),
                    Currency::try_from("EUR".to_string()).unwrap(),
                    None,
                )]),
            )],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn test_list_method_call() {
        let script = "spots = [Spot(\"USD\",\"CLP\"), Spot(\"USD\",\"EUR\")].mean();";
        let tokens = Lexer::new(script.to_string()).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let list = Node::new_list_with_values(vec![
            Node::new_spot(
                Currency::try_from("USD".to_string()).unwrap(),
                Currency::try_from("CLP".to_string()).unwrap(),
                None,
            ),
            Node::new_spot(
                Currency::try_from("USD".to_string()).unwrap(),
                Currency::try_from("EUR".to_string()).unwrap(),
                None,
            ),
        ]);
        let expected = Node::Base(NodeData {
            children: vec![Node::new_asign_with_values(
                Node::new_variable("spots".to_string()),
                Node::new_mean_with_values(list),
            )],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn test_variable_method_call() {
        let script = "vals = [1,2]; avg = vals.mean();".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let list =
            Node::new_list_with_values(vec![Node::new_constant(1.0), Node::new_constant(2.0)]);
        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(Node::new_variable("vals".to_string()), list.clone()),
                Node::new_asign_with_values(
                    Node::new_variable("avg".to_string()),
                    Node::new_mean_with_values(Node::new_variable("vals".to_string())),
                ),
            ],
        });

        assert_eq!(ast, expected);
    }
    #[test]
    fn test_parse_valid_script() {
        let script = "a = 1; b = 2; c = a + b;".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(
                    Node::new_variable("a".to_string()),
                    Node::new_constant(1.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("b".to_string()),
                    Node::new_constant(2.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("c".to_string()),
                    Node::new_add_with_values(
                        Node::new_variable("a".to_string()),
                        Node::new_variable("b".to_string()),
                    ),
                ),
            ],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn reserved_words_cannot_be_assignment_targets() {
        for word in [
            "if",
            "else",
            "and",
            "or",
            "true",
            "false",
            "Spot",
            "RateIndex",
            "Df",
            "pays",
            "exp",
            "ln",
            "pow",
            "min",
            "max",
            "cvg",
            "fif",
            "in",
            "range",
        ] {
            let tokens = Lexer::new(format!("{word} = 1;")).tokenize().unwrap();
            assert!(Parser::new(tokens).parse().is_err(), "accepted {word}");
        }
    }

    #[test]
    fn test_parse_invalid_script() {
        let script = "a = ; b = 2;".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        assert!(parser.parse().is_err());
    }

    #[test]
    fn empty_scripts_have_no_statements() {
        for script in ["", "\n\n\n"] {
            assert_eq!(
                Node::try_from(script).unwrap(),
                Node::new_base(),
                "{script:?}"
            );
        }
    }

    #[test]
    fn blank_lines_preserve_a_single_assignment() {
        let expected = Node::Base(NodeData {
            children: vec![Node::new_asign_with_values(
                Node::new_variable("a".into()),
                Node::new_constant(1.0),
            )],
        });
        for script in ["a = 1;", "\n\na = 1;\n\n"] {
            assert_eq!(script.parse::<Node>().unwrap(), expected, "{script:?}");
            assert_eq!(Node::try_from(script).unwrap(), expected, "{script:?}");
        }
    }

    #[test]
    fn test_boolean_expression_assignment() {
        let tokens = Lexer::new("a = 1 < 2;".to_string()).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let result = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![Node::new_asign_with_values(
                Node::new_variable("a".to_string()),
                Node::new_inferior_with_values(Node::new_constant(1.0), Node::new_constant(2.0)),
            )],
        });

        assert_eq!(result, expected);
    }
}

#[cfg(test)]
mod tests_for {
    use super::*;
    use crate::scripting::parsing::lexer::Lexer;

    #[test]
    fn test_range_expression() {
        let script = "vals = range(1,3);".to_string();
        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let mut range_node = Node::new_range();
        range_node.add_child(Node::new_constant(1.0));
        range_node.add_child(Node::new_constant(3.0));

        let expected = Node::Base(NodeData {
            children: vec![Node::new_asign_with_values(
                Node::new_variable("vals".to_string()),
                range_node,
            )],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn test_for_each_range_loop() {
        let script = "total = 0; for i in range(1,3) { total = total + i; }";
        let tokens = Lexer::new(script.to_string()).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let mut range_node = Node::new_range();
        range_node.add_child(Node::new_constant(1.0));
        range_node.add_child(Node::new_constant(3.0));

        let body = vec![Node::new_asign_with_values(
            Node::new_variable("total".to_string()),
            Node::new_add_with_values(
                Node::new_variable("total".to_string()),
                Node::new_variable("i".to_string()),
            ),
        )];

        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(
                    Node::new_variable("total".to_string()),
                    Node::new_constant(0.0),
                ),
                Node::new_for_each("i".to_string(), Box::new(range_node), body),
            ],
        });

        assert_eq!(ast, expected);
    }

    #[test]
    fn test_for_each_list_loop() {
        let script = "sum = 0; for x in [1,2,3] { sum = sum + x; }";
        let tokens = Lexer::new(script.to_string()).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let ast = parser.parse().unwrap();

        let list_node = Node::new_list_with_values(vec![
            Node::new_constant(1.0),
            Node::new_constant(2.0),
            Node::new_constant(3.0),
        ]);

        let body = vec![Node::new_asign_with_values(
            Node::new_variable("sum".to_string()),
            Node::new_add_with_values(
                Node::new_variable("sum".to_string()),
                Node::new_variable("x".to_string()),
            ),
        )];

        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(
                    Node::new_variable("sum".to_string()),
                    Node::new_constant(0.0),
                ),
                Node::new_for_each("x".to_string(), Box::new(list_node), body),
            ],
        });

        assert_eq!(ast, expected);
    }
}

#[cfg(test)]
mod tests_if {
    use super::*;
    use crate::scripting::parsing::lexer::Lexer;

    #[test]
    fn if_comparisons_preserve_the_operator_and_operands() {
        let variable = || Node::new_variable("a".into());
        let threshold = || Node::new_constant(1.0);
        for (operator, condition) in [
            ("==", Node::new_equal_with_values(variable(), threshold())),
            (
                "!=",
                Node::new_not_equal_with_values(variable(), threshold()),
            ),
            (">", Node::new_superior_with_values(variable(), threshold())),
            ("<", Node::new_inferior_with_values(variable(), threshold())),
            (
                ">=",
                Node::new_superior_or_equal_with_values(variable(), threshold()),
            ),
            (
                "<=",
                Node::new_inferior_or_equal_with_values(variable(), threshold()),
            ),
        ] {
            let script = format!("if a {operator} 1 {{ b = 2; }}");
            let expected = Node::Base(NodeData {
                children: vec![Node::If(IfData {
                    children: vec![
                        condition,
                        Node::new_asign_with_values(
                            Node::new_variable("b".into()),
                            Node::new_constant(2.0),
                        ),
                    ],
                    first_else: None,
                    affected_vars: Vec::new(),
                })],
            });
            assert_eq!(
                Node::try_from(script.as_str()).unwrap(),
                expected,
                "{script}"
            );
        }
    }

    #[test]
    fn test_if_else_statement() {
        let tokens = Lexer::new(
            "
            if a == 1 {
                b = 2;
            } else {
                b = 3;
            }
            "
            .to_string(),
        )
        .tokenize()
        .unwrap();
        let parser = Parser::new(tokens);
        let result = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![Node::If(IfData {
                children: vec![
                    Node::new_equal_with_values(
                        Node::new_variable("a".to_string()),
                        Node::new_constant(1.0),
                    ),
                    Node::new_asign_with_values(
                        Node::new_variable("b".to_string()),
                        Node::new_constant(2.0),
                    ),
                    Node::new_asign_with_values(
                        Node::new_variable("b".to_string()),
                        Node::new_constant(3.0),
                    ),
                ],
                first_else: Some(2),
                affected_vars: Vec::new(),
            })],
        });

        assert_eq!(result, expected);
    }

    #[test]
    fn test_nested_if_else_statement() {
        let tokens = Lexer::new(
            "
                if a == 1 {
                    if b == 2 {
                        c = 3;
                    }else {
                        c = 4;
                    }
                } else {
                    c = 5;
                }"
            .to_string(),
        )
        .tokenize()
        .unwrap();

        let result = Parser::new(tokens).parse().unwrap();

        let inner_if = Node::If(IfData {
            children: vec![
                Node::new_equal_with_values(
                    Node::new_variable("b".to_string()),
                    Node::new_constant(2.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("c".to_string()),
                    Node::new_constant(3.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("c".to_string()),
                    Node::new_constant(4.0),
                ),
            ],
            first_else: Some(2),
            affected_vars: Vec::new(),
        });

        let expected = Node::Base(NodeData {
            children: vec![Node::If(IfData {
                children: vec![
                    Node::new_equal_with_values(
                        Node::new_variable("a".to_string()),
                        Node::new_constant(1.0),
                    ),
                    inner_if,
                    Node::new_asign_with_values(
                        Node::new_variable("c".to_string()),
                        Node::new_constant(5.0),
                    ),
                ],
                first_else: Some(2),
                affected_vars: Vec::new(),
            })],
        });

        assert_eq!(result, expected);
    }

    #[test]
    fn test_nested_if_else_statement_with_multiple_statements() {
        let tokens = Lexer::new(
            "
                if a == 1 {
                    if b == 2 {
                        c = 3;
                        d = 4;
                    } else {
                        c = 5;
                        d = 6;
                    }
                } else {
                    c = 7;
                    d = 8;
                }"
            .to_string(),
        )
        .tokenize()
        .unwrap();
        let parser = Parser::new(tokens);
        let result = parser.parse().unwrap();

        let inner_if = Node::If(IfData {
            children: vec![
                Node::new_equal_with_values(
                    Node::new_variable("b".to_string()),
                    Node::new_constant(2.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("c".to_string()),
                    Node::new_constant(3.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("d".to_string()),
                    Node::new_constant(4.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("c".to_string()),
                    Node::new_constant(5.0),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("d".to_string()),
                    Node::new_constant(6.0),
                ),
            ],
            first_else: Some(3),
            affected_vars: Vec::new(),
        });

        let expected = Node::Base(NodeData {
            children: vec![Node::If(IfData {
                children: vec![
                    Node::new_equal_with_values(
                        Node::new_variable("a".to_string()),
                        Node::new_constant(1.0),
                    ),
                    inner_if,
                    Node::new_asign_with_values(
                        Node::new_variable("c".to_string()),
                        Node::new_constant(7.0),
                    ),
                    Node::new_asign_with_values(
                        Node::new_variable("d".to_string()),
                        Node::new_constant(8.0),
                    ),
                ],
                first_else: Some(2),
                affected_vars: Vec::new(),
            })],
        });

        assert_eq!(result, expected);
    }

    #[test]
    fn test_if_multiple_conditions() {
        let tokens = Lexer::new(
            "
                if a == 1 and b == 2 {
                    c = 3;
                }"
            .to_string(),
        )
        .tokenize()
        .unwrap();

        let parser = Parser::new(tokens);
        let result = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![Node::If(IfData {
                children: vec![
                    Node::new_and_with_values(
                        Node::new_equal_with_values(
                            Node::new_variable("a".to_string()),
                            Node::new_constant(1.0),
                        ),
                        Node::new_equal_with_values(
                            Node::new_variable("b".to_string()),
                            Node::new_constant(2.0),
                        ),
                    ),
                    Node::new_asign_with_values(
                        Node::new_variable("c".to_string()),
                        Node::new_constant(3.0),
                    ),
                ],
                first_else: None,
                affected_vars: Vec::new(),
            })],
        });

        assert_eq!(result, expected);

        let tokens = Lexer::new(
            "
                if a == 1 or b == 2 {
                    c = 3;
                }"
            .to_string(),
        )
        .tokenize();

        let parser = Parser::new(tokens.unwrap());
        let result = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![Node::If(IfData {
                children: vec![
                    Node::new_or_with_values(
                        Node::new_equal_with_values(
                            Node::new_variable("a".to_string()),
                            Node::new_constant(1.0),
                        ),
                        Node::new_equal_with_values(
                            Node::new_variable("b".to_string()),
                            Node::new_constant(2.0),
                        ),
                    ),
                    Node::new_asign_with_values(
                        Node::new_variable("c".to_string()),
                        Node::new_constant(3.0),
                    ),
                ],
                first_else: None,
                affected_vars: Vec::new(),
            })],
        });

        assert_eq!(result, expected);
    }

    #[test]
    fn test_func_in_if_statement() {
        let tokens = Lexer::new(
            "
                if a-1 == 1 {
                    b = 2;
                }"
            .to_string(),
        )
        .tokenize()
        .unwrap();
        let parser = Parser::new(tokens);
        let result = parser.parse().unwrap();
        let expected = Node::Base(NodeData {
            children: vec![Node::If(IfData {
                children: vec![
                    Node::new_equal_with_values(
                        Node::new_subtract_with_values(
                            Node::new_variable("a".to_string()),
                            Node::new_constant(1.0),
                        ),
                        Node::new_constant(1.0),
                    ),
                    Node::new_asign_with_values(
                        Node::new_variable("b".to_string()),
                        Node::new_constant(2.0),
                    ),
                ],
                first_else: None,
                affected_vars: Vec::new(),
            })],
        });
        assert_eq!(result, expected);
    }

    #[test]
    fn test_if_new_variable() {
        let tokens = Lexer::new(
            "
                    x = 2;
                    if x == 1 {
                        z = 3;
                        w = 4;
                    }
                "
            .to_string(),
        )
        .tokenize()
        .unwrap();
        let parser = Parser::new(tokens);
        let result = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(
                    Node::new_variable("x".to_string()),
                    Node::new_constant(2.0),
                ),
                Node::If(IfData {
                    children: vec![
                        Node::new_equal_with_values(
                            Node::new_variable("x".to_string()),
                            Node::new_constant(1.0),
                        ),
                        Node::new_asign_with_values(
                            Node::new_variable("z".to_string()),
                            Node::new_constant(3.0),
                        ),
                        Node::new_asign_with_values(
                            Node::new_variable("w".to_string()),
                            Node::new_constant(4.0),
                        ),
                    ],
                    first_else: None,
                    affected_vars: Vec::new(),
                }),
            ],
        });

        assert_eq!(result, expected);
    }

    #[test]
    fn test_bool_variables_with_if() {
        let tokens = Lexer::new(
            "
                    x = true;
                    y = false;
                    if x == true {
                        z = 3;
                    }
                "
            .to_string(),
        )
        .tokenize()
        .unwrap();
        let parser = Parser::new(tokens);
        let result = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(Node::new_variable("x".to_string()), Node::True),
                Node::new_asign_with_values(Node::new_variable("y".to_string()), Node::False),
                Node::If(IfData {
                    children: vec![
                        Node::new_equal_with_values(
                            Node::new_variable("x".to_string()),
                            Node::True,
                        ),
                        Node::new_asign_with_values(
                            Node::new_variable("z".to_string()),
                            Node::new_constant(3.0),
                        ),
                    ],
                    first_else: None,
                    affected_vars: Vec::new(),
                }),
            ],
        });

        assert_eq!(result, expected);
    }

    #[test]
    fn test_single_if() {
        let script = "
                x = true;
                if x {
                    b = 2;
                }
            "
        .to_string();

        let tokens = Lexer::new(script).tokenize().unwrap();
        let parser = Parser::new(tokens);
        let result = parser.parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(Node::new_variable("x".to_string()), Node::True),
                Node::If(IfData {
                    children: vec![
                        Node::new_variable("x".to_string()),
                        Node::new_asign_with_values(
                            Node::new_variable("b".to_string()),
                            Node::new_constant(2.0),
                        ),
                    ],
                    first_else: None,
                    affected_vars: Vec::new(),
                }),
            ],
        });

        assert_eq!(result, expected);
    }

    #[test]
    fn test_multiple_bool_vars() {
        let script = "
                x = true;
                y = false;
                z = x and y;
                w = x or y;
            "
        .to_string();

        let tokens = Lexer::new(script).tokenize().unwrap();
        let nodes = Parser::new(tokens).parse().unwrap();

        let expected = Node::Base(NodeData {
            children: vec![
                Node::new_asign_with_values(Node::new_variable("x".to_string()), Node::True),
                Node::new_asign_with_values(Node::new_variable("y".to_string()), Node::False),
                Node::new_asign_with_values(
                    Node::new_variable("z".to_string()),
                    Node::new_and_with_values(
                        Node::new_variable("x".to_string()),
                        Node::new_variable("y".to_string()),
                    ),
                ),
                Node::new_asign_with_values(
                    Node::new_variable("w".to_string()),
                    Node::new_or_with_values(
                        Node::new_variable("x".to_string()),
                        Node::new_variable("y".to_string()),
                    ),
                ),
            ],
        });

        assert_eq!(nodes, expected);
    }
}

#[cfg(test)]
mod expression_tests {
    use super::*;

    fn assert_assignment(script: &str, target: &str, expression: Node) {
        let expected = Node::Base(NodeData {
            children: vec![Node::new_asign_with_values(
                Node::new_variable(target.to_owned()),
                expression,
            )],
        });
        let parsed = script
            .parse::<Node>()
            .unwrap_or_else(|error| panic!("{script}: {error}"));
        assert_eq!(parsed, expected, "{script}");
    }

    #[test]
    fn cvg_preserves_accrual_dates_and_day_count_convention() {
        let script = r#"x = cvg("2020-01-01", "2020-06-01", "Actual360");"#;
        let mut year_fraction = Node::new_cvg();
        for argument in ["2020-01-01", "2020-06-01", "Actual360"] {
            year_fraction.add_child(Node::new_string(argument.to_owned()));
        }
        assert_assignment(script, "x", year_fraction);
    }

    #[test]
    fn fuzzy_if_preserves_argument_order() {
        let mut conditional = Node::new_fif();
        for argument in [0.0, 1.0, 0.0, 1.0] {
            conditional.add_child(Node::new_constant(argument));
        }
        assert_assignment("z = fif(0.0, 1, 0, 1);", "z", conditional);
    }

    #[test]
    fn string_assignment_preserves_the_literal() {
        assert_assignment(r#"x = "hello";"#, "x", Node::new_string("hello".into()));
    }

    #[test]
    fn fx_spot_preserves_currency_order_and_optional_date() {
        for (script, date) in [
            (r#"x = Spot("USD", "EUR");"#, None),
            (
                r#"x = Spot("USD", "EUR", "2025-06-01");"#,
                Some(Date::new(2025, 6, 1)),
            ),
        ] {
            assert_assignment(
                script,
                "x",
                Node::new_spot(Currency::USD, Currency::EUR, date),
            );
        }
    }

    #[test]
    fn discount_factor_accepts_an_optional_curve_name() {
        for (script, curve) in [
            (r#"x = Df("2025-06-01");"#, None),
            (r#"x = Df("2025-06-01", "curve");"#, Some("curve".into())),
        ] {
            assert_assignment(script, "x", Node::new_df(Date::new(2025, 6, 1), curve));
        }
    }

    #[test]
    fn rate_index_preserves_the_accrual_period() {
        let script = r#"x = RateIndex("0", "2024-01-01", "2024-02-01");"#;
        let rate = Node::new_rate_index("0".into(), Date::new(2024, 1, 1), Date::new(2024, 2, 1));
        assert_assignment(script, "x", rate);
    }

    #[test]
    fn function_calls_preserve_one_or_more_numeric_arguments() {
        for (script, target, mut function, arguments) in [
            ("x = ln(1);", "x", Node::new_ln(), &[1.0][..]),
            ("x = max(1, 2);", "x", Node::new_max(), &[1.0, 2.0]),
            ("z = max(1, 2);", "z", Node::new_max(), &[1.0, 2.0]),
            (
                "x = max(1, 2, 3, 4);",
                "x",
                Node::new_max(),
                &[1.0, 2.0, 3.0, 4.0],
            ),
        ] {
            for &argument in arguments {
                function.add_child(Node::new_constant(argument));
            }
            assert_assignment(script, target, function);
        }
    }

    fn maximum(left: Node, right: Node) -> Node {
        Node::Max(NodeData {
            children: vec![left, right],
        })
    }

    #[test]
    fn nested_max_calls_retain_their_own_arguments() {
        let number = Node::new_constant;
        let variable = |name: &str| Node::new_variable(name.to_owned());
        for (script, left, right) in [
            (
                "x = max(max(1, 2), 3);",
                maximum(number(1.0), number(2.0)),
                number(3.0),
            ),
            (
                "x = max(max(1, 2), max(3, 4));",
                maximum(number(1.0), number(2.0)),
                maximum(number(3.0), number(4.0)),
            ),
            (
                "x = max(max(a, b), max(c, d));",
                maximum(variable("a"), variable("b")),
                maximum(variable("c"), variable("d")),
            ),
        ] {
            assert_assignment(script, "x", maximum(left, right));
        }
    }

    #[test]
    fn function_call_without_assignment_is_a_statement() {
        let expected = Node::Base(NodeData {
            children: vec![maximum(Node::new_constant(1.0), Node::new_constant(2.0))],
        });
        assert_eq!("max(1, 2);".parse::<Node>().unwrap(), expected);
    }

    #[test]
    fn pays_as_an_expression_wraps_the_option_payoff() {
        let script = r#"call = pays max(Spot("CLP", "USD") - 900.0, 0);"#;
        let intrinsic = Node::new_subtract_with_values(
            Node::new_spot(Currency::CLP, Currency::USD, None),
            Node::new_constant(900.0),
        );
        let payment = Node::Pays(PaysData {
            children: vec![maximum(intrinsic, Node::new_constant(0.0))],
            ..PaysData::default()
        });
        assert_assignment(script, "call", payment);
    }

    #[test]
    fn variable_pays_accumulates_the_amount_with_optional_date_and_currency() {
        let payment_date = Date::new(2025, 6, 30);
        for (script, date, currency) in [
            ("prd pays 100;", None, None),
            (r#"prd pays 100 on "2025-06-30";"#, Some(payment_date), None),
            (
                r#"prd pays 100 on "2025-06-30" in "EUR";"#,
                Some(payment_date),
                Some(Currency::EUR),
            ),
        ] {
            let payment = Node::Pays(PaysData {
                children: vec![Node::new_constant(100.0)],
                date,
                currency,
                id: None,
                df_id: None,
                spot_id: None,
            });
            let total = Node::new_add_with_values(Node::new_variable("prd".into()), payment);
            assert_assignment(script, "prd", total);
        }
    }
}
