//! Expression parser for behavioral sources
//!
//! Parses expressions like `V(2)*I(L1)+sin(TIME)` into AST.
//! Uses a simple recursive descent parser with operator precedence.

use super::ast::{BinaryOp, Expr, Function, UnaryOp};
use super::compiler::fixed_for_a_run;
use crate::abort_signal::AbortSignal;
use std::iter::Peekable;
use std::str::Chars;

/// Expression parse error
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

/// Token types for expression parsing
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Number { value: f64, lexeme: String },
    InvalidNumber(String),
    Ident(String),
    StringLiteral(String),
    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret, // ^
    // Comparison
    Lt,
    Le,
    Gt,
    Ge,
    Eq, // ==
    Ne, // !=
    // Logical
    And, // &&
    Or,  // ||
    Not, // !
    // Delimiters
    LParen,
    RParen,
    LBrace,
    RBrace,
    SingleQuote,
    Comma,
    Question,
    Colon,
    Invalid(char),
    // End of input
    Eof,
}

/// The token as it is written in an expression.
impl std::fmt::Display for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mark = match self {
            Token::Number { lexeme, .. } | Token::InvalidNumber(lexeme) => lexeme,
            Token::Ident(name) => name,
            Token::StringLiteral(text) => return write!(f, "\"{text}\""),
            Token::Invalid(character) => return write!(f, "{character}"),
            Token::Plus => "+",
            Token::Minus => "-",
            Token::Star => "*",
            Token::Slash => "/",
            Token::Percent => "%",
            Token::Caret => "^",
            Token::Lt => "<",
            Token::Le => "<=",
            Token::Gt => ">",
            Token::Ge => ">=",
            Token::Eq => "=",
            Token::Ne => "!=",
            Token::And => "&",
            Token::Or => "|",
            Token::Not => "!",
            Token::LParen => "(",
            Token::RParen => ")",
            Token::LBrace => "{",
            Token::RBrace => "}",
            Token::SingleQuote => "'",
            Token::Comma => ",",
            Token::Question => "?",
            Token::Colon => ":",
            Token::Eof => "the end",
        };
        f.write_str(mark)
    }
}

/// Tokenizer for expressions
pub struct Lexer<'a> {
    chars: Peekable<Chars<'a>>,
    /// How many characters have been read.
    read: usize,
    /// How many characters stood before the last token read.
    token_start: usize,
    abort: Option<&'a dyn AbortSignal>,
    aborted: bool,
}

impl<'a> Lexer<'a> {
    pub fn new(input: &'a str) -> Self {
        Self {
            chars: input.chars().peekable(),
            read: 0,
            token_start: 0,
            abort: None,
            aborted: false,
        }
    }

    fn with_abort(input: &'a str, abort: &'a dyn AbortSignal) -> Self {
        Self {
            chars: input.chars().peekable(),
            read: 0,
            token_start: 0,
            abort: Some(abort),
            aborted: false,
        }
    }

    fn poll_abort(&mut self) -> bool {
        if self.aborted || self.abort.is_some_and(AbortSignal::is_aborted) {
            self.aborted = true;
            true
        } else {
            false
        }
    }

    fn next_char(&mut self) -> Option<char> {
        if self.poll_abort() {
            None
        } else {
            self.read += 1;
            self.chars.next()
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(&c) = self.chars.peek() {
            if c.is_whitespace() {
                if self.next_char().is_none() {
                    break;
                }
            } else {
                break;
            }
        }
    }

    fn read_number(&mut self) -> Token {
        let mut s = String::new();
        while let Some(&c) = self.chars.peek() {
            if c.is_ascii_digit() || c == '.' {
                if let Some(character) = self.next_char() {
                    s.push(character);
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        // A scientific exponent counts only when at least one digit
        // follows; otherwise the `e` is a unit letter (`2e` = 2.0).
        if matches!(self.chars.peek(), Some(&c) if c == 'e' || c == 'E') {
            let mut probe = self.chars.clone();
            probe.next();
            let mut span = 1usize;
            if matches!(probe.peek(), Some(&c) if c == '+' || c == '-') {
                probe.next();
                span += 1;
            }
            let mut digits = 0usize;
            while matches!(probe.peek(), Some(c) if c.is_ascii_digit()) {
                if self.poll_abort() {
                    return Token::Eof;
                }
                probe.next();
                digits += 1;
            }
            if digits > 0 {
                for _ in 0..span + digits {
                    if let Some(character) = self.next_char() {
                        s.push(character);
                    } else {
                        break;
                    }
                }
            }
        }

        let base: f64 = match s.parse() {
            Ok(value) => value,
            Err(_) => return Token::InvalidNumber(s),
        };

        // Like ngspice's INPevaluate, an engineering suffix may follow the
        // digits (even after an exponent, `1e3k` = 1e6) and any remaining
        // letters are swallowed (`10kOhm`). The scale itself comes from the
        // deck lexer's one suffix table, so a number means the same thing
        // here as in a value position: `1a` is a unit ampere rather than
        // INPevaluate's atto, and `1MHz` is 1e6 rather than milli.
        let mut multiplier = 1.0;
        let mut tail = String::new();
        let mut joined = None;
        if matches!(self.chars.peek(), Some(c) if c.is_alphabetic()) {
            while matches!(self.chars.peek(), Some(c) if c.is_alphabetic()) {
                if let Some(character) = self.next_char() {
                    tail.push(character);
                } else {
                    break;
                }
            }
            if self.aborted {
                return Token::Eof;
            }
            if crate::spice_number::number_reading().decimals_after_scale
                && matches!(self.chars.peek(), Some(c) if c.is_ascii_digit())
            {
                let mut read = tail.clone();
                let mut digits = self.chars.clone();
                while let Some(digit) = digits.next_if(char::is_ascii_digit) {
                    read.push(digit);
                }
                joined = crate::spice_number::decimals_after_scale(&s, &read)
                    .filter(|(_, consumed)| *consumed == read.len());
                if joined.is_some() {
                    for _ in tail.len()..read.len() {
                        self.next_char();
                    }
                    tail = read;
                    // A unit after them is swallowed, as after a plain scale.
                    while matches!(self.chars.peek(), Some(c) if c.is_alphabetic()) {
                        if let Some(character) = self.next_char() {
                            tail.push(character);
                        } else {
                            break;
                        }
                    }
                }
                if self.aborted {
                    return Token::Eof;
                }
            }
            multiplier = crate::spice_number::spice_suffix_scale(&tail).0;
        }

        let value = joined.map_or_else(
            || crate::spice_number::scaled_spice_value(&s, base, multiplier),
            |(value, _)| value,
        );
        let lexeme = if tail.is_empty() {
            s
        } else {
            format!("{s}{tail}")
        };

        Token::Number { value, lexeme }
    }

    /// The name of a node or a device up to the first character that belongs
    /// to neither, read as a device's line reads it and not as an expression:
    /// `3V3` is no number and the sign of `IN+` no operator.
    fn read_probed_name(&mut self) -> String {
        self.skip_whitespace();
        let mut name = String::new();
        while self
            .chars
            .peek()
            .is_some_and(|&next| crate::naming::is_node_name_character(next))
        {
            let Some(character) = self.next_char() else {
                break;
            };
            name.push(character);
        }
        name
    }

    fn read_ident(&mut self) -> String {
        let mut s = String::new();
        while let Some(&c) = self.chars.peek() {
            let is_bang_name_char = c == '!' && {
                let mut probe = self.chars.clone();
                probe.next();
                probe.peek() != Some(&'=')
            };
            if c.is_alphanumeric()
                || c == '_'
                || c == '.'
                || c == '#'
                || c == ':'
                || c == '$'
                // LTspice's netlister joins a card's letter to a schematic
                // name with it: `X§U1`.
                || c == '§'
                || is_bang_name_char
            {
                if let Some(character) = self.next_char() {
                    s.push(character);
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        s
    }

    fn read_string(&mut self, quote: char) -> Token {
        self.next_char();
        let mut value = String::new();
        // To the next quote of its kind, as the deck lexer reads a string: a
        // backslash in a Windows path is a separator.
        while let Some(c) = self.next_char() {
            if c == quote {
                return Token::StringLiteral(value);
            }
            value.push(c);
        }
        Token::Invalid(quote)
    }

    fn consume_spaced_equals(&mut self) -> bool {
        let mut probe = self.chars.clone();
        while matches!(probe.peek(), Some(c) if c.is_whitespace()) {
            if self.poll_abort() {
                return false;
            }
            probe.next();
        }
        if probe.peek() != Some(&'=') {
            return false;
        }
        while matches!(self.chars.peek(), Some(c) if c.is_whitespace()) {
            if self.next_char().is_none() {
                return false;
            }
        }
        self.next_char();
        true
    }

    pub fn next_token(&mut self) -> Token {
        if self.poll_abort() {
            return Token::Eof;
        }
        self.skip_whitespace();
        self.token_start = self.read;

        match self.chars.peek() {
            None => Token::Eof,
            Some(&c) => match c {
                '0'..='9' | '.' => self.read_number(),
                'a'..='z' | 'A'..='Z' | '_' | '$' => Token::Ident(self.read_ident()),
                '"' => self.read_string(c),
                '\'' => {
                    self.next_char();
                    Token::SingleQuote
                }
                '+' => {
                    self.next_char();
                    Token::Plus
                }
                '-' => {
                    self.next_char();
                    Token::Minus
                }
                '*' => {
                    self.next_char();
                    if self.chars.peek() == Some(&'*') {
                        self.next_char();
                        Token::Caret // ngspice accepts ** as power
                    } else {
                        Token::Star
                    }
                }
                '/' => {
                    self.next_char();
                    Token::Slash
                }
                '%' => {
                    self.next_char();
                    Token::Percent
                }
                '^' => {
                    self.next_char();
                    Token::Caret
                }
                '(' => {
                    self.next_char();
                    Token::LParen
                }
                ')' => {
                    self.next_char();
                    Token::RParen
                }
                '{' => {
                    self.next_char();
                    Token::LBrace
                }
                '}' => {
                    self.next_char();
                    Token::RBrace
                }
                ',' => {
                    self.next_char();
                    Token::Comma
                }
                '?' => {
                    self.next_char();
                    Token::Question
                }
                ':' => {
                    self.next_char();
                    Token::Colon
                }
                '<' => {
                    self.next_char();
                    if self.consume_spaced_equals() {
                        Token::Le
                    } else {
                        Token::Lt
                    }
                }
                '>' => {
                    self.next_char();
                    if self.consume_spaced_equals() {
                        Token::Ge
                    } else {
                        Token::Gt
                    }
                }
                '=' => {
                    self.next_char();
                    if self.chars.peek() == Some(&'=') {
                        self.next_char();
                        Token::Eq
                    } else {
                        Token::Eq // Single = also means equality in SPICE
                    }
                }
                '!' => {
                    self.next_char();
                    if self.consume_spaced_equals() {
                        Token::Ne
                    } else {
                        Token::Not
                    }
                }
                '&' => {
                    self.next_char();
                    if self.chars.peek() == Some(&'&') {
                        self.next_char();
                    }
                    Token::And
                }
                '|' => {
                    self.next_char();
                    if self.chars.peek() == Some(&'|') {
                        self.next_char();
                    }
                    Token::Or
                }
                _ => {
                    self.next_char();
                    Token::Invalid(c)
                }
            },
        }
    }
}

/// Expression parser using recursive descent with precedence climbing
pub struct Parser<'a> {
    lexer: Lexer<'a>,
    current: Token,
    /// The first fault found. Those after it mostly follow from it.
    error: Option<String>,
    parse_depth: usize,
    depth_exceeded: bool,
}

impl<'a> Parser<'a> {
    pub fn new(input: &'a str) -> Self {
        let mut lexer = Lexer::new(input);
        let current = lexer.next_token();
        Self {
            lexer,
            current,
            error: None,
            parse_depth: 0,
            depth_exceeded: false,
        }
    }

    fn with_abort(input: &'a str, abort: &'a dyn AbortSignal) -> Self {
        let mut lexer = Lexer::with_abort(input, abort);
        let current = lexer.next_token();
        Self {
            lexer,
            current,
            error: None,
            parse_depth: 0,
            depth_exceeded: false,
        }
    }

    fn was_aborted(&self) -> bool {
        self.lexer.aborted
    }

    fn fail(&mut self, fault: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(fault.into());
        }
    }

    /// Say that the current token cannot stand where it does, and where that
    /// is, counted in characters from the start of the expression.
    fn fail_at_token(&mut self, wanted: &str) {
        let place = self.lexer.token_start + 1;
        let fault = match (&self.current, wanted) {
            (Token::InvalidNumber(text), _) => {
                format!("'{text}' at character {place} is no number")
            }
            (Token::Eof, "") => "The expression ends too early".to_string(),
            (Token::Eof, wanted) => format!("The expression ends where '{wanted}' is needed"),
            (token, "") => format!("'{token}' at character {place} is not expected there"),
            (token, wanted) => {
                format!("'{token}' at character {place} stands where '{wanted}' is needed")
            }
        };
        self.fail(fault);
    }

    fn advance(&mut self) {
        self.current = if self.depth_exceeded {
            Token::Eof
        } else {
            self.lexer.next_token()
        };
    }

    fn nested(&mut self, parse: fn(&mut Self) -> Expr) -> Expr {
        if self.parse_depth >= crate::resource::MAX_EXPRESSION_PARSE_DEPTH {
            self.fail(format!(
                "Expression nesting exceeds the stack safety limit of {}",
                crate::resource::MAX_EXPRESSION_PARSE_DEPTH
            ));
            self.depth_exceeded = true;
            self.current = Token::Eof;
            return Expr::Const(0.0);
        }
        self.parse_depth += 1;
        let expression = parse(self);
        let result = self.checked_expr(expression);
        self.parse_depth -= 1;
        result
    }

    fn checked_expr(&mut self, expression: Expr) -> Expr {
        if !matches!(
            expression,
            Expr::Binary { .. }
                | Expr::Unary { .. }
                | Expr::Function { .. }
                | Expr::LookupTable { .. }
        ) {
            return expression;
        }
        let mut pending = vec![(&expression, 1)];
        while let Some((node, depth)) = pending.pop() {
            if depth > crate::resource::MAX_EXPRESSION_TREE_DEPTH {
                self.fail(format!(
                    "Expression tree exceeds the stack safety limit of {}",
                    crate::resource::MAX_EXPRESSION_TREE_DEPTH
                ));
                self.depth_exceeded = true;
                self.current = Token::Eof;
                return Expr::Const(0.0);
            }
            match node {
                Expr::Binary { left, right, .. } => {
                    pending.push((right, depth + 1));
                    pending.push((left, depth + 1));
                }
                Expr::Unary { operand, .. } => pending.push((operand, depth + 1)),
                Expr::Function { args, .. } => {
                    pending.extend(args.iter().map(|arg| (arg, depth + 1)));
                }
                Expr::LookupTable { input, .. } => pending.push((input, depth + 1)),
                _ => {}
            }
        }
        expression
    }

    fn expect(&mut self, expected: Token) -> bool {
        if std::mem::discriminant(&self.current) == std::mem::discriminant(&expected) {
            self.advance();
            true
        } else {
            self.fail_at_token(&expected.to_string());
            false
        }
    }

    /// Parse a complete expression
    pub fn parse(&mut self) -> Expr {
        let expr = self.parse_conditional();
        if self.current != Token::Eof {
            self.fail_at_token("");
            while self.current != Token::Eof {
                self.advance();
            }
        }
        expr
    }

    // Precedence levels (lowest to highest):
    // 1. ?: (conditional)
    // 2. || (or)
    // 3. && (and)
    // 4. ==, != (equality)
    // 5. <, <=, >, >= (comparison)
    // 6. +, - (additive)
    // 7. % (modulo)
    // 8. *, / (multiplicative)
    // 9. ^ (power)
    // 10. unary -, !
    // 11. function calls, atoms

    fn parse_conditional(&mut self) -> Expr {
        self.nested(Self::parse_conditional_inner)
    }

    fn parse_conditional_inner(&mut self) -> Expr {
        let condition = self.parse_or();
        if self.current != Token::Question {
            return condition;
        }

        self.advance();
        let then_expr = self.parse_conditional();
        self.expect(Token::Colon);
        let else_expr = self.parse_conditional();
        Expr::Function {
            func: Function::If,
            args: vec![condition, then_expr, else_expr],
        }
    }

    /// Delay a left operand only while reading a tighter operator. Each
    /// group can reach all seven levels, so keep at most one on the native
    /// stack. A flat chain uses no extra allocation.
    fn parse_or(&mut self) -> Expr {
        let mut pending = Vec::new();
        let mut top = None;
        let mut value = self.parse_unary();
        loop {
            let next = binary_operator(&self.current);
            while let Some((left, op, level)) = top.take() {
                if next.is_some_and(|(_, incoming)| incoming > level) {
                    pending.push((left, op, level));
                    break;
                }
                value = self.checked_expr(Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(value),
                });
                top = pending.pop();
            }
            let Some((op, level)) = next else {
                return value;
            };
            if self.depth_exceeded {
                return value;
            }
            top = Some((value, op, level));
            self.advance();
            value = self.parse_unary();
        }
    }

    fn parse_power(&mut self) -> Expr {
        let mut left = self.parse_primary();
        while self.current == Token::Caret {
            self.advance();
            // ngspice's B-source parser folds power chains left
            // (2^3^2 = (2^3)^2) but lets a signed exponent capture the
            // whole following unary/power chain (2^-3^2 = 2^(-(3^2))).
            let right = match self.current {
                Token::Minus | Token::Plus | Token::Not => self.parse_unary(),
                _ => self.parse_primary(),
            };
            left = Expr::Binary {
                op: BinaryOp::Pow,
                left: Box::new(left),
                right: Box::new(right),
            };
            left = self.checked_expr(left);
        }
        left
    }

    fn parse_unary(&mut self) -> Expr {
        self.nested(Self::parse_unary_inner)
    }

    fn parse_unary_inner(&mut self) -> Expr {
        match &self.current {
            Token::Minus => {
                self.advance();
                Expr::Unary {
                    op: UnaryOp::Neg,
                    operand: Box::new(self.parse_unary()),
                }
            }
            Token::Plus => {
                self.advance();
                self.parse_unary()
            }
            Token::Not => {
                self.advance();
                Expr::Unary {
                    op: UnaryOp::Not,
                    operand: Box::new(self.parse_unary()),
                }
            }
            _ => self.parse_power(),
        }
    }

    fn parse_primary(&mut self) -> Expr {
        match self.current.clone() {
            Token::Number { value, .. } => {
                self.advance();
                Expr::Const(value)
            }
            Token::Ident(name) => {
                self.advance();
                self.parse_ident_or_call(&name)
            }
            Token::LParen => {
                self.advance();
                let expr = self.parse_conditional();
                self.expect(Token::RParen);
                expr
            }
            Token::LBrace => {
                self.advance();
                let expr = self.parse_conditional();
                self.expect(Token::RBrace);
                expr
            }
            Token::SingleQuote => {
                self.advance();
                let expr = self.parse_conditional();
                if self.current == Token::SingleQuote {
                    self.advance();
                } else {
                    self.fail("Missing closing single quote");
                }
                expr
            }
            Token::StringLiteral(value) => {
                self.advance();
                Expr::StringLiteral(value)
            }
            _ => {
                self.fail_at_token("");
                self.advance();
                Expr::Const(0.0)
            }
        }
    }

    /// The node or device a probe names, read from behind the bracket or the
    /// comma that is the current token; what follows the name becomes the
    /// current token. The name is every character a device's line takes into
    /// one: `V(3V3)` reads node `3V3`, `V(5V!)` node `5V!`, `V(x,+V)` node
    /// `+V` and `V(IN+)` node `IN+`.
    fn probe_reference(&mut self) -> Option<String> {
        let name = self.lexer.read_probed_name();
        self.advance();
        (!name.is_empty()).then_some(name)
    }

    fn parse_ident_or_call(&mut self, name: &str) -> Expr {
        let upper = name.to_uppercase();

        // Check for V(node) or I(element)
        if (upper == "V" || upper == "I") && self.current == Token::LParen {
            let Some(first_arg) = self.probe_reference() else {
                let named = if upper == "V" { "net" } else { "device" };
                self.fail(format!("{name}() names no {named}"));
                return Expr::Const(0.0);
            };

            // Differential voltage probe form: V(node_pos, node_neg)
            if upper == "V" && self.current == Token::Comma {
                let Some(second_arg) = self.probe_reference() else {
                    self.fail(format!("{name}({first_arg},) names no second net"));
                    return Expr::Const(0.0);
                };
                self.expect(Token::RParen);
                return Expr::sub(Expr::NodeVoltage(first_arg), Expr::NodeVoltage(second_arg));
            }

            self.expect(Token::RParen);
            return if upper == "V" {
                Expr::NodeVoltage(first_arg)
            } else {
                Expr::BranchCurrent(first_arg)
            };
        }

        // Check for constants and analysis variables.
        if upper == "PI" {
            return Expr::Const(std::f64::consts::PI);
        }
        if upper == "TRUE" {
            return Expr::Const(1.0);
        }
        if upper == "FALSE" {
            return Expr::Const(0.0);
        }

        if upper == "TIME" || upper == "T" {
            return Expr::Time;
        }
        // `hertz` is ngspice's AC-frequency variable. The behavioral AC
        // linearization is evaluated at the operating point, so in AC
        // sweeps it reads as the context frequency where one is supplied
        // and 0 elsewhere (DC/transient), matching ngspice's DC behavior.
        if upper == "FREQ" || upper == "FREQUENCY" || upper == "F" || upper == "HERTZ" {
            return Expr::Frequency;
        }
        if upper == "TEMP" || upper == "TEMPER" {
            return Expr::Temperature;
        }
        if upper == "VT" {
            return Expr::ThermalVoltage;
        }
        if upper == "GMIN" {
            return Expr::Gmin;
        }

        // Check for function call
        if self.current == Token::LParen {
            self.advance();
            let mut args = Vec::new();

            if self.current != Token::RParen {
                args.push(self.parse_first_function_argument(&upper));
                while self.current == Token::Comma {
                    self.advance();
                    args.push(self.parse_conditional());
                }
            }
            self.expect(Token::RParen);

            let func = Function::from_name(&upper);

            if let Some(f) = func {
                self.validate_function_arity(name, f, &args);
                if f == Function::IdtMod {
                    return self.circular_integral(args);
                }
                return Expr::Function { func: f, args };
            }
            // The netlist reader binds the law where a behavioral expression
            // is defined, even when its caller uses another input profile.
            match upper.as_str() {
                "UPLIM" | "RSPICE_LTUPLIM" => return self.soft_limit(name, true, false, args),
                "DNLIM" | "RSPICE_LTDNLIM" => return self.soft_limit(name, false, false, args),
                "RSPICE_QUPLIM" => return self.soft_limit(name, true, true, args),
                "RSPICE_QDNLIM" => return self.soft_limit(name, false, true, args),
                _ => {}
            }
            if upper == "INV" {
                return self.logical_inverse(name, args);
            }

            self.fail(format!("Unknown function '{}' in expression", name));
            return Expr::Const(0.0);
        }

        // Unknown identifier is an error in strict behavioral expressions.
        self.fail(format!("Unknown identifier '{}' in expression", name));
        Expr::Const(0.0)
    }

    /// `uplim(x, p, z)` is `x` up to the knee `p − z` and then approaches the
    /// limit `p` as `p − z·exp(−(x − p + z)/z)`, its value and slope
    /// continuous at the knee; `dnlim(x, n, z)` mirrors it toward `n` from
    /// above. A knee of no width leaves the hard limit. This is LTspice's
    /// law, the one chip makers' models are written against; QSPICE bends as
    /// `p − z²/(x − p + 2z)`. Written out with `if`, every evaluator and
    /// derivative reads it exactly.
    fn soft_limit(&mut self, name: &str, upper: bool, rational: bool, args: Vec<Expr>) -> Expr {
        let Ok([x, limit, zone]) = <[Expr; 3]>::try_from(args) else {
            self.fail(format!("{name} expects 3 arguments (value, limit, zone)"));
            return Expr::Const(0.0);
        };
        // The distance past the knee, toward the limit.
        let past = if upper {
            Expr::sub(x.clone(), Expr::sub(limit.clone(), zone.clone()))
        } else {
            Expr::sub(Expr::add(limit.clone(), zone.clone()), x.clone())
        };
        let choose = |op, left, then, otherwise| Expr::Function {
            func: Function::If,
            args: vec![
                Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(Expr::Const(0.0)),
                },
                then,
                otherwise,
            ],
        };
        let distance = Expr::div(past.clone(), zone.clone());
        let bend = if rational {
            // Normalize first to avoid squaring a very large or small width.
            Expr::div(zone.clone(), Expr::add(Expr::Const(1.0), distance))
        } else {
            let decay = Expr::Function {
                func: Function::Exp,
                args: vec![Expr::Unary {
                    op: UnaryOp::Neg,
                    operand: Box::new(distance),
                }],
            };
            Expr::mul(zone.clone(), decay)
        };
        let soft = if upper {
            Expr::sub(limit.clone(), bend)
        } else {
            Expr::add(limit.clone(), bend)
        };
        let limited = match zone {
            Expr::Const(width) if width != 0.0 => soft,
            zone => choose(BinaryOp::Eq, zone, limit, soft),
        };
        choose(BinaryOp::Le, past, x, limited)
    }

    /// `inv(x)` is 0 where `x` is at least 0.5 and 1 elsewhere, as LTspice
    /// and QSPICE read it, whatever LTspice's help says of `x = 0.5`.
    fn logical_inverse(&mut self, name: &str, args: Vec<Expr>) -> Expr {
        let Ok([x]) = <[Expr; 1]>::try_from(args) else {
            self.fail(format!("{name} expects 1 argument"));
            return Expr::Const(0.0);
        };
        Expr::Function {
            func: Function::If,
            args: vec![
                Expr::Binary {
                    op: BinaryOp::Ge,
                    left: Box::new(x),
                    right: Box::new(Expr::Const(0.5)),
                },
                Expr::Const(0.0),
                Expr::Const(1.0),
            ],
        }
    }

    /// `idtmod(x, ic, m[, o])`; see [`Function::IdtMod`]. The initial value
    /// is read once and the modulus counts whole turns, so both are fixed
    /// for the run.
    fn circular_integral(&mut self, mut args: Vec<Expr>) -> Expr {
        for (value, role) in args.iter().skip(1).zip(["initial value", "modulus"]) {
            if !fixed_for_a_run(value) {
                self.fail(format!(
                    "the {role} of idtmod() must be a number or an expression of parameters: \
                     it cannot read the circuit, the time or the frequency"
                ));
                return Expr::Const(0.0);
            }
        }
        let offset = (args.len() > 3).then(|| args.pop()).flatten();
        let phase = Expr::Function {
            func: Function::IdtMod,
            args,
        };
        match offset {
            Some(offset) => Expr::add(phase, offset),
            None => phase,
        }
    }

    fn validate_function_arity(&mut self, function_name: &str, func: Function, args: &[Expr]) {
        let arg_count = args.len();
        if matches!(func, Function::Table | Function::Akima) {
            if args.is_empty() || matches!(args.first(), Some(Expr::StringLiteral(_))) {
                self.validate_arity_range(function_name, arg_count, 1, 3);
            } else {
                self.validate_inline_lookup_arity(function_name, arg_count);
            }
            return;
        }

        let range = match func {
            Function::Min | Function::Max => Some((1, usize::MAX)),
            Function::Trunc | Function::Sign => Some((1, 1)),
            Function::Pow | Function::Pwr | Function::Pwrs | Function::HspiceSign => Some((2, 2)),
            Function::Limit => Some((2, 3)),
            Function::SpicePulse => Some((1, 7)),
            Function::SpiceSin => Some((3, 6)),
            Function::SpiceExp => Some((2, 6)),
            Function::SpiceSffm => Some((2, 5)),
            Function::TableFile
            | Function::FastTable
            | Function::FastTableFile
            | Function::Cubic
            | Function::CubicFile
            | Function::AkimaFile
            | Function::Wodicka
            | Function::WodickaFile
            | Function::Barycentric
            | Function::BarycentricFile => Some((1, 3)),
            Function::Sdt => Some((1, 1)),
            Function::IdtMod => Some((3, 4)),
            Function::Rand | Function::Random | Function::White => Some((1, 2)),
            Function::SmallSig => Some((0, 0)),
            _ => None,
        };

        let Some((min, max)) = range else {
            return;
        };

        self.validate_arity_range(function_name, arg_count, min, max);
    }

    fn validate_inline_lookup_arity(&mut self, function_name: &str, arg_count: usize) {
        if arg_count < 3 {
            self.fail(format!(
                "{} inline lookup expects an input followed by at least one x/y pair, got {} arguments",
                function_name, arg_count
            ));
        } else if arg_count.is_multiple_of(2) {
            self.fail(format!(
                "{} inline lookup expects complete x/y pairs after its input, got {} arguments",
                function_name, arg_count
            ));
        }
    }

    fn validate_arity_range(
        &mut self,
        function_name: &str,
        arg_count: usize,
        min: usize,
        max: usize,
    ) {
        if arg_count < min {
            self.fail(format!(
                "{} expects at least {} argument{}, got {}",
                function_name,
                min,
                if min == 1 { "" } else { "s" },
                arg_count
            ));
        } else if arg_count > max {
            self.fail(format!(
                "{} expects at most {} arguments, got {}",
                function_name, max, arg_count
            ));
        }
    }

    fn parse_first_function_argument(&mut self, function_name: &str) -> Expr {
        let file_capable_table = matches!(
            function_name,
            "TABLE"
                | "TABLEFILE"
                | "FASTTABLE"
                | "FASTTABLEFILE"
                | "CUBIC"
                | "CUBICFILE"
                | "AKIMA"
                | "AKIMAFILE"
                | "SPLINE"
                | "SPLINEFILE"
                | "WODICKA"
                | "WODICKAFILE"
                | "BLI"
                | "BLIFILE"
        );
        if file_capable_table {
            match &self.current {
                Token::StringLiteral(value) => {
                    let value = value.clone();
                    self.advance();
                    return Expr::StringLiteral(value);
                }
                Token::Ident(value) if looks_like_file_table_path(value) => {
                    let value = value.clone();
                    self.advance();
                    return Expr::StringLiteral(value);
                }
                _ => {}
            }
        }

        self.parse_conditional()
    }
}

fn looks_like_file_table_path(value: &str) -> bool {
    value.contains('.') || value.contains('/') || value.contains('\\')
}

/// The binary operator levels, loosest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BinaryLevel {
    Or,
    And,
    Equality,
    Comparison,
    Additive,
    Modulo,
    Multiplicative,
}

/// The binary operator a token spells, with its level, or `None` where the
/// token is not one. `^` is the power operator, which `parse_power` owns.
fn binary_operator(token: &Token) -> Option<(BinaryOp, BinaryLevel)> {
    Some(match token {
        Token::Or => (BinaryOp::Or, BinaryLevel::Or),
        Token::And => (BinaryOp::And, BinaryLevel::And),
        Token::Eq => (BinaryOp::Eq, BinaryLevel::Equality),
        Token::Ne => (BinaryOp::Ne, BinaryLevel::Equality),
        Token::Lt => (BinaryOp::Lt, BinaryLevel::Comparison),
        Token::Le => (BinaryOp::Le, BinaryLevel::Comparison),
        Token::Gt => (BinaryOp::Gt, BinaryLevel::Comparison),
        Token::Ge => (BinaryOp::Ge, BinaryLevel::Comparison),
        Token::Plus => (BinaryOp::Add, BinaryLevel::Additive),
        Token::Minus => (BinaryOp::Sub, BinaryLevel::Additive),
        Token::Percent => (BinaryOp::Mod, BinaryLevel::Modulo),
        Token::Star => (BinaryOp::Mul, BinaryLevel::Multiplicative),
        Token::Slash => (BinaryOp::Div, BinaryLevel::Multiplicative),
        _ => return None,
    })
}

/// Parse an expression string into AST with strict error reporting.
pub fn parse_expression_strict(input: &str) -> Result<Expr, ParseError> {
    let mut parser = Parser::new(input);
    let expr = parser.parse();
    match parser.error {
        None => Ok(expr),
        Some(fault) => Err(ParseError::new(fault)),
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub enum ParseExpressionWithAbortError {
    Aborted,
    Parse(ParseError),
}

#[doc(hidden)]
pub fn parse_expression_strict_with_abort(
    input: &str,
    abort: &dyn AbortSignal,
) -> Result<Expr, ParseExpressionWithAbortError> {
    let mut parser = Parser::with_abort(input, abort);
    let expression = parser.parse();
    if parser.was_aborted() {
        return Err(ParseExpressionWithAbortError::Aborted);
    }
    match parser.error {
        None => Ok(expression),
        Some(fault) => Err(ParseExpressionWithAbortError::Parse(ParseError::new(fault))),
    }
}

/// Parse an expression string into AST
pub fn parse_expression(input: &str) -> Expr {
    match parse_expression_strict(input) {
        Ok(expr) => expr,
        Err(err) => {
            log::warn!(
                "Behavioral expression parse fallback for '{}': {}",
                input,
                err
            );
            Expr::Const(0.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::CountingAbort;
    use crate::expr::{Context, Vm, compile};

    fn eval_const(input: &str) -> f64 {
        let ast = parse_expression_strict(input)
            .unwrap_or_else(|e| panic!("parse `{input}` failed: {e}"));
        let program = compile(&ast);
        let mut vm = Vm::new();
        vm.execute(&program, &Context::dc(&[], &[]))
    }

    #[test]
    fn strict_expression_parser_polls_abort_during_token_traversal() {
        for expression in ["1".repeat(4096), format!("{}1", " ".repeat(4096))] {
            let abort = CountingAbort::new(128);
            assert!(matches!(
                parse_expression_strict_with_abort(&expression, &abort),
                Err(ParseExpressionWithAbortError::Aborted)
            ));
            assert!(
                abort.count() > 128,
                "the abort must be observed from inside strict lexer traversal"
            );
        }
    }

    /// A table file named with Windows separators keeps them, and is read
    /// beside the deck split at them, as an `.include` is.
    #[test]
    fn a_quoted_table_file_name_keeps_its_backslashes() {
        for (written, name) in [
            (r#"tablefile("data\wave.tbl")"#, r"data\wave.tbl"),
            (r#"tablefile("data\")"#, r"data\"),
            (
                r#"tablefile("C:\data\wave.tbl", time)"#,
                r"C:\data\wave.tbl",
            ),
        ] {
            let ast = parse_expression_strict(written)
                .unwrap_or_else(|error| panic!("parse `{written}` failed: {error}"));
            let Expr::Function { args, .. } = &ast else {
                panic!("{written} parsed as {ast:?}");
            };
            assert_eq!(
                args.first(),
                Some(&Expr::StringLiteral(name.to_owned())),
                "{written}"
            );
        }
        let ast = parse_expression_strict(r#"tablefile("data\wave.tbl")"#).unwrap();
        let deck = std::path::Path::new("decks").join("top.cir");
        assert_eq!(
            crate::expr::file_lookup_dependency(&ast, Some(&deck)),
            Some(["decks", "data", "wave.tbl"].iter().collect())
        );
    }

    #[test]
    fn strict_parser_accepts_nested_curly_grouping_and_names_missing_brace() {
        assert_eq!(eval_const("1+{{2*3}}"), 7.0);
        let error = parse_expression_strict("{1+2").expect_err("missing brace must fail");
        assert!(
            error.to_string().contains("'}'"),
            "missing-brace diagnostic lost its delimiter: {error}"
        );
    }

    /// A fault is said once, in the reader's words, with its place. Those
    /// that follow from it say nothing new.
    #[test]
    fn a_fault_is_said_once_with_its_place() {
        for (input, fault) in [
            (
                "2*(V(a) 3)",
                "'3' at character 9 stands where ')' is needed",
            ),
            ("2*(V(a)", "The expression ends where ')' is needed"),
            ("V(a)*", "The expression ends too early"),
            ("V(a) ; 2", "';' at character 6 is not expected there"),
            ("V()+I(V1)", "V() names no net"),
            ("V(a,)", "V(a,) names no second net"),
            ("I()", "I() names no device"),
        ] {
            let error = parse_expression_strict(input).expect_err("the fault is refused");
            assert_eq!(error.to_string(), fault, "{input}");
        }
    }

    fn eval_const_xyce(input: &str) -> f64 {
        let ast = parse_expression_strict(input)
            .unwrap_or_else(|e| panic!("parse `{input}` failed: {e}"));
        let program = compile(&ast);
        let mut vm = Vm::new();
        let ctx =
            Context::dc(&[], &[]).with_expression_dialect(crate::config::ExpressionDialect::Xyce);
        vm.execute(&program, &ctx)
    }

    fn eval_tran(input: &str, time: f64) -> f64 {
        let ast = parse_expression_strict(input)
            .unwrap_or_else(|e| panic!("parse `{input}` failed: {e}"));
        let program = compile(&ast);
        let mut vm = Vm::new();
        vm.execute(&program, &Context::transient(&[], &[], time))
    }

    #[test]
    fn power_operator_matches_ngspice_b_sources() {
        // Pinned against ngspice-46 B-source oracle runs: chains fold
        // left, but a signed exponent captures the rest of the chain
        // (inpptree gives 2^-3^2 = 2^(-(3^2)), unlike numparam).
        assert_eq!(eval_const("2^3^2"), 64.0);
        assert_eq!(eval_const("-2^2"), -4.0);
        assert_eq!(eval_const("3-2^2"), -1.0);
        assert_eq!(eval_const("2^-3^2"), 0.001953125);
        assert_eq!(eval_const("2^-3^2*4"), 0.0078125);
        assert_eq!(eval_const("3*-2^2"), -12.0);
        assert_eq!(eval_const("2**-2"), 0.25);
        assert_eq!(eval_const("-2**2"), -4.0);
        assert_eq!(eval_const("2**3**2"), 64.0);
    }

    #[test]
    fn pi_constant_matches_xyce_expression_semantics() {
        assert!((eval_const("sin(pi/2)") - 1.0).abs() < 1.0e-15);
    }

    #[test]
    fn log_function_follows_expression_dialect() {
        assert!((eval_const("log(100)") - 100.0_f64.ln()).abs() < 1.0e-15);
        assert!((eval_const("ln(100)") - 100.0_f64.ln()).abs() < 1.0e-15);
        assert!((eval_const("log10(100)") - 2.0).abs() < 1.0e-15);

        assert!((eval_const_xyce("log(100)") - 2.0).abs() < 1.0e-15);
        assert!((eval_const_xyce("ln(100)") - 100.0_f64.ln()).abs() < 1.0e-15);
        assert!((eval_const_xyce("log10(100)") - 2.0).abs() < 1.0e-15);
    }

    #[test]
    fn int_truncates_toward_zero_independently_of_floor() {
        for (input, truncated, floored) in [
            (-1.9, -1.0, -2.0),
            (-0.9, 0.0, -1.0),
            (0.0, 0.0, 0.0),
            (0.9, 0.0, 0.0),
            (1.9, 1.0, 1.0),
        ] {
            assert_eq!(eval_const(&format!("int({input})")), truncated);
            assert_eq!(eval_const(&format!("trunc({input})")), truncated);
            assert_eq!(eval_const(&format!("floor({input})")), floored);
        }
    }

    #[test]
    fn hyperbolic_functions_follow_expression_dialect() {
        assert!(eval_const("atanh(1)").is_infinite());
        assert_eq!(eval_const("tanh(21)"), 21.0_f64.tanh());

        let upper_saturated_atanh = (1.0 - 1.0e-12_f64).atanh();
        let lower_saturated_atanh = (1.0e-12_f64 - 1.0).atanh();
        assert!((eval_const_xyce("atanh(1)") - upper_saturated_atanh).abs() < 1.0e-14);
        assert!((eval_const_xyce("atanh(2)") - upper_saturated_atanh).abs() < 1.0e-14);
        assert!((eval_const_xyce("atanh(-2)") - lower_saturated_atanh).abs() < 1.0e-14);
        assert_eq!(eval_const_xyce("tanh(21)"), 1.0);
        assert_eq!(eval_const_xyce("tanh(-21)"), -1.0);
    }

    #[test]
    fn spice_pulse_expression_follows_time_axis_edges() {
        let expr = "spice_pulse(1.1, 2.0, 0.5p, 0.3p, 0.4p, 10p)";
        assert_eq!(eval_tran(expr, 0.0), 1.1);
        assert_eq!(eval_tran(expr, 0.5e-12), 1.1);
        assert!((eval_tran(expr, 0.65e-12) - 1.55).abs() < 1.0e-12);
        assert_eq!(eval_tran(expr, 0.8e-12), 2.0);
        assert_eq!(eval_tran(expr, 10.8e-12), 2.0);
        assert!((eval_tran(expr, 11.0e-12) - 1.55).abs() < 1.0e-12);
        assert_eq!(eval_tran(expr, 11.2e-12), 1.1);
    }

    #[test]
    fn spice_source_expression_functions_follow_source_waveforms() {
        assert_eq!(eval_tran("spice_sin(-0.5, 2, 34meg, 0.5n, 0.1)", 0.0), -0.5);
        let sin_time = 0.75e-9;
        let sin_expected = -0.5
            + 2.0
                * (-0.1_f64 * (sin_time - 0.5e-9)).exp()
                * (std::f64::consts::TAU * 34.0e6 * (sin_time - 0.5e-9)).sin();
        assert!(
            (eval_tran("spice_sin(-0.5, 2, 34meg, 0.5n, 0.1)", sin_time) - sin_expected).abs()
                < 1.0e-15
        );

        assert_eq!(
            eval_tran("spice_exp(1.1, 2, 2n, 15n, 5n, 30n)", 1.0e-9),
            1.1
        );
        let exp_time = 7.0e-9;
        let exp_expected = 1.1
            + (2.0 - 1.1) * (1.0 - (-((exp_time - 2.0e-9_f64) / 15.0e-9_f64)).exp())
            - (2.0 - 1.1) * (1.0 - (-((exp_time - 5.0e-9_f64) / 30.0e-9_f64)).exp());
        assert!(
            (eval_tran("spice_exp(1.1, 2, 2n, 15n, 5n, 30n)", exp_time) - exp_expected).abs()
                < 1.0e-15
        );

        assert_eq!(
            eval_tran("spice_sffm(-0.5, 2, 100meg, 0.3, 2.1meg)", 0.0),
            -0.5
        );
        let sffm_time = 1.0e-9;
        let sffm_expected = -0.5
            + 2.0
                * (std::f64::consts::TAU * 100.0e6 * sffm_time
                    + 0.3 * (std::f64::consts::TAU * 2.1e6 * sffm_time).sin())
                .sin();
        assert!(
            (eval_tran("spice_sffm(-0.5, 2, 100meg, 0.3, 2.1meg)", sffm_time) - sffm_expected)
                .abs()
                < 1.0e-15
        );

        let err = parse_expression_strict("spice_sffm(-0.5)").expect_err("arity rejected");
        assert!(err.message.contains("expects at least 2 arguments"));
    }

    #[test]
    fn named_boolean_constants_and_file_lookup_arities_are_strict() {
        assert_eq!(parse_expression_strict("TRUE").unwrap(), Expr::Const(1.0));
        assert_eq!(parse_expression_strict("false").unwrap(), Expr::Const(0.0));

        for expression in [
            r#"table("data.dat")"#,
            r#"table("data.dat",100)"#,
            r#"table("data.dat",100,TRUE)"#,
            r#"spline("data.dat",100,FALSE)"#,
            r#"fasttablefile("data.dat",100,TRUE)"#,
        ] {
            parse_expression_strict(expression)
                .unwrap_or_else(|error| panic!("`{expression}` should parse: {error}"));
        }

        for expression in [
            "tablefile()",
            r#"table("data.dat",1,TRUE,0)"#,
            r#"spline("data.dat",1,TRUE,0)"#,
            r#"fasttable("data.dat",1,TRUE,0)"#,
        ] {
            assert!(
                parse_expression_strict(expression).is_err(),
                "`{expression}` should reject invalid file-function arity"
            );
        }

        // Numeric lookup functions retain their separate inline point-list grammar.
        parse_expression_strict("table(time,0,0,1,1)").expect("inline table remains variadic");
        parse_expression_strict("akima(v(a),1,4,0.5,2.25,0,1)")
            .expect("inline Akima remains variadic");
        for expression in ["akima(v(a),0,1,1)", "table(time,0)"] {
            assert!(
                parse_expression_strict(expression).is_err(),
                "`{expression}` should reject an incomplete inline point list"
            );
        }
    }

    #[test]
    fn table_expression_interpolates_subpicosecond_segments() {
        let expr = "table(time, 0, 1.1, 0.05p, 1.1, 0.08p, 2.0)";
        assert_eq!(eval_tran(expr, 0.0), 1.1);
        assert!((eval_tran(expr, 0.065e-12) - 1.55).abs() < 1.0e-12);
        assert_eq!(eval_tran(expr, 0.08e-12), 2.0);
    }

    #[test]
    fn modulo_operator_matches_xyce_precedence() {
        assert_eq!(eval_const("2 + 6*5/2%4 - 1"), 4.0);
        assert_eq!(eval_const("8%3*2"), 2.0);
    }

    #[test]
    fn table_expression_clamps_outside_defined_range() {
        let expr = "table(time%120n, 0, 0, 60n, 3.3, 100n, 0)";
        assert!((eval_tran(expr, 200.0e-9) - 1.65).abs() < 1.0e-12);
        assert_eq!(eval_tran(expr, 110.0e-9), 0.0);
    }

    #[test]
    fn ternary_fcn_alias_matches_if_conditional() {
        assert_eq!(eval_const("ternary_fcn(1 < 2, 3, 4)"), 3.0);
        assert_eq!(eval_const("ternary_fcn(2 < 1, 3, 4)"), 4.0);
    }

    #[test]
    fn m_function_alias_matches_xyce_magnitude_semantics() {
        assert_eq!(eval_const("m(-5)"), 5.0);
        assert_eq!(eval_const("M(3)"), 3.0);
    }

    #[test]
    fn named_power_functions_follow_the_selected_spice_dialect() {
        // POW is the power operator in every dialect, as QSPICE has it. The
        // ngspice PWR and PWRS preserve the base sign, and Xyce aliases PWR
        // to POW.
        assert_eq!(eval_const("pow(-2,2)"), 4.0);
        assert_eq!(eval_const("pow(-2,3)"), -8.0);
        assert_eq!(eval_const("pwr(-2,3)"), -8.0);
        assert_eq!(eval_const("pwrs(-2,3)"), -8.0);
        assert_eq!(eval_const("pow(-4,0.5)"), 0.0);
        assert_eq!(eval_const("pwr(-4,0.5)"), -2.0);
        assert_eq!(eval_const("pwr(0,0)"), 1.0);
        assert!(eval_const("pwr(0,-1)").is_infinite());
        assert_eq!(eval_const("pwrs(-0,0)"), 1.0);
        assert_eq!(eval_const_xyce("pow(-2,3)"), -8.0);
        assert_eq!(eval_const_xyce("pwr(-2,3)"), -8.0);
        assert_eq!(eval_const_xyce("pwrs(-0,0)"), 1.0);
    }

    #[test]
    fn unary_step_and_sign_zero_semantics() {
        assert_eq!(eval_const("stp(-1)"), 0.0);
        assert_eq!(eval_const("stp(-1e-15)"), 0.0);
        assert_eq!(eval_const("stp(0)"), 0.0);
        assert_eq!(eval_const("stp(1e-15)"), 0.0);
        assert_eq!(eval_const("stp(1e-9)"), 1.0);
        assert_eq!(eval_const("stp(1)"), 1.0);
        assert_eq!(eval_const("step(0)"), 0.0);
        assert_eq!(eval_const("u(-1)"), 0.0);
        assert_eq!(eval_const("u(0)"), 0.5);
        assert_eq!(eval_const("u(1e-15)"), 1.0);
        assert_eq!(eval_const("ustep(0)"), 0.5);
        assert_eq!(eval_const("sgn(-1)"), -1.0);
        assert_eq!(eval_const("sgn(-1e-15)"), -1.0);
        assert_eq!(eval_const("sgn(0)"), 0.0);
        assert_eq!(eval_const("sgn(1e-15)"), 1.0);
        assert_eq!(eval_const("sgn(1e-9)"), 1.0);
        assert_eq!(eval_const("sgn(1)"), 1.0);

        assert_eq!(eval_const_xyce("sgn(-1e-15)"), -1.0);
        assert_eq!(eval_const_xyce("sgn(1e-15)"), 1.0);
        assert_eq!(eval_const_xyce("sign(-3,2)"), 3.0);
        assert_eq!(eval_const_xyce("sign(3,-2)"), -3.0);
        assert_eq!(eval_const_xyce("sign(1000,0)"), 0.0);
    }

    #[test]
    fn limit_arity_selects_nominal_or_clamp_semantics() {
        assert_eq!(eval_const_xyce("limit(5,0.5)"), 5.0);
        assert_eq!(eval_const_xyce("limit(5,0,2)"), 2.0);
        assert_eq!(eval_const_xyce("10+limit(1,1)"), 11.0);
        assert_eq!(eval_const_xyce("limit(1,2,0)"), 2.0);
        assert_eq!(eval_const_xyce("limit(exp(1000),0,2)"), 2.0);
        assert_eq!(eval_const_xyce("limit(1,exp(1000),2)"), 1.0e50);

        for expression in [
            "int(1,2)",
            "pow(2)",
            "sgn(1,2)",
            "sign(1)",
            "limit(1)",
            "limit(1,2,3,4)",
        ] {
            assert!(
                parse_expression_strict(expression).is_err(),
                "`{expression}` should reject invalid arity"
            );
        }
    }

    #[test]
    fn probe_references_preserve_numeric_looking_node_lexemes() {
        assert_eq!(
            parse_expression_strict("V(2a)").expect("probe parses"),
            Expr::NodeVoltage("2a".to_string())
        );
        assert_eq!(
            parse_expression_strict("V(2e3,0)").expect("differential probe parses"),
            Expr::sub(
                Expr::NodeVoltage("2e3".to_string()),
                Expr::NodeVoltage("0".to_string())
            )
        );
        assert_eq!(
            parse_expression_strict("V(2D,gnd!)").expect("global-ground probe parses"),
            Expr::sub(
                Expr::NodeVoltage("2D".to_string()),
                Expr::NodeVoltage("gnd!".to_string())
            )
        );
        assert_eq!(
            parse_expression_strict("V($G_CLK)").expect("global-node probe parses"),
            Expr::NodeVoltage("$G_CLK".to_string())
        );
        assert!(
            parse_expression_strict("1!=0").is_ok(),
            "allowing bang in node names must not consume the != operator"
        );
    }

    /// Inside the brackets of a probe stands a name and no number, so a
    /// supply net keeps every character after its first letters.
    #[test]
    fn a_probed_net_may_start_with_a_digit() {
        let node = |name: &str| Expr::NodeVoltage(name.to_string());
        for (written, expected) in [
            ("V(3V3)", node("3V3")),
            ("V(5V!)", node("5V!")),
            ("V(1V8,0)", Expr::sub(node("1V8"), node("0"))),
            ("V( 1V8 , 3V3_IO )", Expr::sub(node("1V8"), node("3V3_IO"))),
            ("V(+V)", node("+V")),
            ("V(IN+,IN-)", Expr::sub(node("IN+"), node("IN-"))),
            ("V(X1.3V3)", node("X1.3V3")),
            ("V(D[3])", node("D[3]")),
            ("I(V_3V3!)", Expr::BranchCurrent("V_3V3!".to_string())),
        ] {
            assert_eq!(
                parse_expression_strict(written).expect(written),
                expected,
                "{written}"
            );
        }
    }

    #[test]
    fn a_sign_written_against_a_probed_name_belongs_to_it() {
        assert_eq!(
            parse_expression_strict("V(IN+,-V)*2").expect("probe parses"),
            Expr::mul(
                Expr::sub(
                    Expr::NodeVoltage("IN+".to_string()),
                    Expr::NodeVoltage("-V".to_string())
                ),
                Expr::Const(2.0)
            )
        );
        assert_eq!(
            parse_expression_strict("V(IN-A)+I(V_sense+)").expect("probe parses"),
            Expr::add(
                Expr::NodeVoltage("IN-A".to_string()),
                Expr::BranchCurrent("V_sense+".to_string())
            )
        );
        assert_eq!(
            parse_expression_strict("V(TC-WITH-SINK, N001+)").expect("probe parses"),
            Expr::sub(
                Expr::NodeVoltage("TC-WITH-SINK".to_string()),
                Expr::NodeVoltage("N001+".to_string())
            )
        );
    }

    #[test]
    fn numbers_read_the_deck_suffix_table() {
        // B-source numbers keep INPevaluate's shapes — engineering suffixes
        // work (`2k`), the scale applies after an exponent, and unit letters
        // are swallowed — but the scale table is the deck lexer's, so `1a`
        // is a unit ampere (ngspice reads atto) and `1MHz` is 1e6 (ngspice
        // reads milli).
        assert_eq!(eval_const("2k"), 2000.0);
        assert_eq!(eval_const("1mil*1e6"), 25.4e-6 * 1e6);
        assert_eq!(eval_const("10kohm"), 10_000.0);
        assert_eq!(eval_const("1e3k/1e6"), 1.0);
        assert_eq!(eval_const("3meg"), 3e6);
        assert_eq!(eval_const("100n"), 100e-9);
        assert_eq!(eval_const("1a"), 1.0);
        assert_eq!(eval_const("1MHz"), 1e6);
        assert_eq!(eval_const("3x"), 3e6);
        assert_eq!(eval_const("5xyz"), 5.0);
    }

    /// A suffixed number is the double nearest the decimal it writes. The
    /// double nearest 10 times the double nearest 1e-6 is a unit in the last
    /// place below 10e-6, which this B-source expression magnified to -1.694.
    #[test]
    fn a_suffixed_number_is_the_double_nearest_its_decimal() {
        assert_eq!(eval_const("(10u-10e-6)*1e21"), 0.0);
        assert_eq!(eval_const("(1.3p-1.3e-12)*1e40"), 0.0);
        assert_eq!(eval_const("(8.2t-8.2e12)*1e3"), 0.0);
        assert_eq!(eval_const("(3mil-762e-7)*1e21"), 0.0);
    }

    #[test]
    fn invalid_numeric_lexemes_are_rejected_in_strict_parse() {
        for input in [".", "1..2"] {
            let err = parse_expression_strict(input)
                .expect_err("invalid numeric expression must not be coerced to zero");
            assert!(
                err.to_string().contains("is no number"),
                "unexpected error for {input}: {err}"
            );
        }
    }
}
