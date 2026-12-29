//! Recursive-descent parser from expression text to [`Expr`].
//!
//! Handles operator precedence and associativity, parenthesized grouping,
//! quoted expressions, SPICE engineering-suffix numbers, and function-call
//! syntax. Function *names* are not validated here — an unknown name parses
//! successfully and fails at evaluation with
//! [`ExprError::UnknownFunction`], so a deck that never evaluates a branch
//! never trips over it.

use super::*;

/// A parsed subtree and its depth, the root being level 1. Each parse step
/// builds a node's depth from its children's, so the stack-safety bound is
/// checked in constant time however wide the tree grows.
type Parsed = (Expr, usize);

//=============================================================================
// Expression Parser
//=============================================================================

/// Resolve operators when reading an expression. The resulting tree has
/// a single meaning for all evaluators, including the behavioral VM.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum OperatorSyntax {
    Spice,
    Xyce,
    Ltspice,
    Qspice,
}

impl ParamContext {
    pub(super) fn operator_syntax(&self) -> OperatorSyntax {
        if self.ltspice_operators() {
            return OperatorSyntax::Ltspice;
        }
        if self.qspice_operators {
            return OperatorSyntax::Qspice;
        }
        match self.expression_dialect() {
            crate::config::ExpressionDialect::Xyce => OperatorSyntax::Xyce,
            crate::config::ExpressionDialect::Ngspice => OperatorSyntax::Spice,
        }
    }
}

/// Parser for SPICE expressions
pub(in crate::netlist::expr) struct ExprParser<'a> {
    input: &'a str,
    pos: usize,
    abort: Option<&'a dyn crate::abort_signal::AbortSignal>,
    aborted: bool,
    parse_depth: usize,
    control_vectors: bool,
    assertion_events: bool,
    colon_identifiers: bool,
    syntax: OperatorSyntax,
}

impl<'a> ExprParser<'a> {
    pub(in crate::netlist::expr) fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            abort: None,
            aborted: false,
            parse_depth: 0,
            control_vectors: false,
            assertion_events: false,
            colon_identifiers: false,
            syntax: OperatorSyntax::Spice,
        }
    }

    pub(in crate::netlist::expr) fn with_abort(
        input: &'a str,
        abort: &'a dyn crate::abort_signal::AbortSignal,
    ) -> Self {
        Self {
            input,
            pos: 0,
            abort: Some(abort),
            aborted: false,
            parse_depth: 0,
            control_vectors: false,
            assertion_events: false,
            colon_identifiers: false,
            syntax: OperatorSyntax::Spice,
        }
    }

    pub(super) fn with_syntax(mut self, syntax: OperatorSyntax) -> Self {
        self.syntax = syntax;
        self
    }

    /// Read a `:` inside a name as part of it, as Xyce's expression lexer does
    /// (`ExpressionLexer.l` `ID`), so `X1:R1:R` is one device-parameter name.
    /// A ternary's `:` then needs whitespace before it.
    pub(in crate::netlist::expr) fn with_colon_identifiers(mut self) -> Self {
        self.colon_identifiers = true;
        self
    }

    pub(in crate::netlist::expr) fn was_aborted(&self) -> bool {
        self.aborted
    }

    /// Only assertion checks reserve D and E for event operands. Ordinary
    /// expressions can have functions of those names with arithmetic arguments.
    pub(super) fn parse_assertion(mut self) -> Result<Expr, ExprError> {
        self.assertion_events = true;
        self.parse()
    }

    /// Parse one expression in a control-command list. Only this entry point
    /// treats qualified probes such as `tran1.v(001)` as raw vector names.
    pub(in crate::netlist::expr) fn parse_control_prefix(
        &mut self,
    ) -> Result<(Expr, usize), ExprError> {
        self.control_vectors = true;
        self.skip_ws();
        let (expression, _) = self.parse_ternary()?;
        self.skip_ws();
        if self.aborted {
            return Err(ExprError::UnexpectedChar('\0'));
        }
        if self.pos < self.input.len() && !self.input[..self.pos].ends_with(char::is_whitespace) {
            return Err(ExprError::TrailingInput(self.input[self.pos..].to_string()));
        }
        Ok((expression, self.pos))
    }

    fn enter(&mut self) -> Result<(), ExprError> {
        if self.parse_depth >= crate::resource::MAX_EXPRESSION_PARSE_DEPTH {
            return Err(ExprError::InvalidArgument(format!(
                "Expression nesting exceeds the stack safety limit of {}",
                crate::resource::MAX_EXPRESSION_PARSE_DEPTH
            )));
        }
        self.parse_depth += 1;
        Ok(())
    }

    fn checked(parsed: Parsed) -> Result<Parsed, ExprError> {
        ensure_stack_safe_level(parsed.1)?;
        Ok(parsed)
    }

    fn poll_abort(&mut self) -> bool {
        if self.aborted
            || self
                .abort
                .is_some_and(crate::abort_signal::AbortSignal::is_aborted)
        {
            self.aborted = true;
            true
        } else {
            false
        }
    }

    /// Skip whitespace
    fn skip_ws(&mut self) {
        while self.pos < self.input.len() {
            if self.poll_abort() {
                return;
            }
            let c = self.input[self.pos..].chars().next().unwrap();
            if c.is_whitespace() {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    /// Peek at current character
    fn peek(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    /// Consume current character
    fn advance(&mut self) -> Option<char> {
        if self.poll_abort() {
            return None;
        }
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// Check if current char matches
    fn check(&self, c: char) -> bool {
        self.peek() == Some(c)
    }

    /// Consume if current char matches
    fn consume(&mut self, c: char) -> bool {
        if self.check(c) {
            self.advance().is_some()
        } else {
            false
        }
    }

    /// Parse an expression (entry point)
    pub(in crate::netlist::expr) fn parse(&mut self) -> Result<Expr, ExprError> {
        if self.poll_abort() {
            return Err(ExprError::UnexpectedChar('\0'));
        }
        self.skip_ws();
        let (expr, _) = self.parse_ternary()?;
        self.skip_ws();
        if self.aborted {
            Err(ExprError::UnexpectedChar('\0'))
        } else if self.pos < self.input.len() {
            Err(ExprError::TrailingInput(self.input[self.pos..].to_string()))
        } else {
            Ok(expr)
        }
    }

    /// Only a delimited subexpression (a group, call argument or index)
    /// recurses. A stack of pending operators keeps the number of Rust
    /// frames independent of the precedence levels in each group.
    fn parse_ternary(&mut self) -> Result<Parsed, ExprError> {
        let depth = self.parse_depth;
        let result = self.parse_operators();
        // A lead-current probe can retry a failed argument as a raw name.
        self.parse_depth = depth;
        result
    }

    fn parse_operators(&mut self) -> Result<Parsed, ExprError> {
        let mut pending = Operators::default();
        self.enter()?; // conditional expression
        loop {
            self.enter()?; // unary operand or exponent
            self.prefixes(&mut pending)?;
            let primary = self.parse_primary()?;
            let value = self.parse_index(primary)?;
            ensure_stack_safe_level(value.1)?;
            if let Some(result) = self.reduce(&mut pending, value)? {
                return Ok(result);
            }
        }
    }

    /// LTspice, QSPICE and native exponent signs bind above power.
    /// Other signs bind below power, and ngspice control `not` below addition.
    fn prefixes(&mut self, pending: &mut Operators) -> Result<(), ExprError> {
        let exponent = matches!(pending.top, Some(Pending::Binary(_, BinOpKind::Pow, _)));
        let sign = if matches!(
            self.syntax,
            OperatorSyntax::Ltspice | OperatorSyntax::Qspice
        ) || (exponent && self.syntax == OperatorSyntax::Spice)
        {
            BinaryLevel::Exponent
        } else {
            BinaryLevel::Prefix
        };
        loop {
            self.skip_ws();
            let prefix = if self.consume('-') {
                Pending::Unary(Some(UnaryOpKind::Neg), sign)
            } else if self.consume('+') {
                Pending::Unary(None, sign)
            } else if self.syntax == OperatorSyntax::Ltspice
                && (self.consume('~')
                    || (!self.input[self.pos..].starts_with("!=") && self.consume('!')))
            {
                Pending::Unary(Some(UnaryOpKind::Not), BinaryLevel::Exponent)
            } else if self.syntax == OperatorSyntax::Xyce && self.consume('~') {
                // Xyce's ~ binds below XOR and comparisons, above AND/OR.
                Pending::Unary(Some(UnaryOpKind::Not), BinaryLevel::XyceNot)
            } else if !exponent && self.word_not() {
                Pending::Unary(Some(UnaryOpKind::Not), BinaryLevel::WordNot)
            } else if !exponent && !self.input[self.pos..].starts_with("!=") && self.consume('!') {
                Pending::Unary(Some(UnaryOpKind::Not), BinaryLevel::Prefix)
            } else {
                return Ok(());
            };
            self.enter()?;
            pending.push(prefix);
        }
    }

    /// Fold through the next operator's level. Xyce and LTspice powers associate right,
    /// so its equal level stays pending. Prefixes and exponents hold an extra
    /// grammar level until its operand is complete.
    fn reduce(
        &mut self,
        pending: &mut Operators,
        mut value: Parsed,
    ) -> Result<Option<Parsed>, ExprError> {
        self.skip_ws();
        let start = self.pos;
        let next = self.binary_operator();
        let lowest = next.map_or(BinaryLevel::Or, |(_, level)| level);
        while let Some(top) = pending.top.as_ref() {
            match top {
                Pending::Binary(_, _, BinaryLevel::Power)
                    if lowest == BinaryLevel::Power && self.syntax != OperatorSyntax::Spice =>
                {
                    break;
                }
                Pending::Unary(_, level) | Pending::Binary(_, _, level) if *level >= lowest => {}
                _ => break,
            }
            value = match pending.pop().unwrap() {
                Pending::Unary(op, _) => {
                    self.parse_depth -= 1;
                    match op {
                        // The LTspice truth boundary is inclusive at 0.5.
                        // Lower either spelling to one comparison so a
                        // stateful operand still executes exactly once.
                        Some(UnaryOpKind::Not) if self.syntax == OperatorSyntax::Ltspice => {
                            Self::checked((
                                Expr::BinOp {
                                    op: BinOpKind::Lt,
                                    left: Box::new(value.0),
                                    right: Box::new(Expr::Number(0.5)),
                                },
                                value.1 + 1,
                            ))?
                        }
                        Some(op) => Self::checked((
                            Expr::UnaryOp {
                                op,
                                operand: Box::new(value.0),
                            },
                            value.1 + 1,
                        ))?,
                        None => value,
                    }
                }
                Pending::Binary(left, op, level) => {
                    // ExpressionParser.yxx and astcomp.h in Xyce 7.10:
                    // ^ is XOR of the positive real parts. Both subtrees
                    // are evaluated once. Comparisons already have zero
                    // derivative in the scalar, vector and compiled paths.
                    let (left, depth) = if level == BinaryLevel::Boolean {
                        value = boolean_operand(value, self.syntax)?;
                        boolean_operand(left, self.syntax)?
                    } else {
                        left
                    };
                    if op == BinOpKind::Pow {
                        self.parse_depth -= 1;
                    }
                    Self::checked((
                        Expr::BinOp {
                            op,
                            left: Box::new(left),
                            right: Box::new(value.0),
                        },
                        1 + depth.max(value.1),
                    ))?
                }
                _ => unreachable!("only prefixes and binary operators fold here"),
            };
        }
        if let Some((op, level)) = next {
            if op != BinOpKind::Pow {
                self.parse_depth -= 1;
            }
            pending.push(Pending::Binary(value, op, level));
            return Ok(None);
        }

        self.pos = start;
        self.parse_depth -= 1; // complete the last unary operand
        if self.consume('?') {
            self.enter()?;
            pending.push(Pending::Then(value));
            return Ok(None);
        }
        // Conditional arms associate right. The else arm reuses the then
        // arm's grammar level. Only consume a colon that belongs to this call.
        while let Some(arm) = pending.pop() {
            match arm {
                Pending::Then(condition) => {
                    if !self.consume(':') {
                        return Err(ExprError::UnexpectedChar(self.peek().unwrap_or('\0')));
                    }
                    pending.push(Pending::Else(condition, value));
                    return Ok(None);
                }
                Pending::Else((cond, cond_depth), (yes, then_depth)) => {
                    self.parse_depth -= 1;
                    value = Self::checked((
                        Expr::FnCall {
                            name: "IF".into(),
                            args: vec![cond, yes, value.0],
                        },
                        1 + cond_depth.max(then_depth).max(value.1),
                    ))?;
                }
                _ => unreachable!("operators have already folded"),
            }
        }
        Ok(Some(value))
    }

    /// Consume one binary operator. The caller restores the cursor on a non-operator.
    fn binary_operator(&mut self) -> Option<(BinOpKind, BinaryLevel)> {
        let syntax = self.syntax;
        let level = |op| match op {
            // LTspice reads | & ^ at the same level, left to right.
            BinOpKind::Or | BinOpKind::And if syntax == OperatorSyntax::Ltspice => {
                BinaryLevel::Boolean
            }
            BinOpKind::Or => BinaryLevel::Or,
            BinOpKind::And if syntax == OperatorSyntax::Xyce => BinaryLevel::Or,
            BinOpKind::And => BinaryLevel::And,
            BinOpKind::Add | BinOpKind::Sub => BinaryLevel::Additive,
            BinOpKind::Mod => BinaryLevel::Modulo,
            BinOpKind::Mul | BinOpKind::Div => BinaryLevel::Multiplicative,
            BinOpKind::Pow => BinaryLevel::Power,
            _ => BinaryLevel::Comparison,
        };
        if let Some(op) = self.word_operator() {
            return Some((op, level(op)));
        }
        let op = match self.advance()? {
            '|' => {
                self.consume('|');
                BinOpKind::Or
            }
            '&' => {
                self.consume('&');
                BinOpKind::And
            }
            '>' if self.consume('=') => BinOpKind::Ge,
            '>' => BinOpKind::Gt,
            '<' if self.consume('=') => BinOpKind::Le,
            // ngspice numparam inequality spelling: `a <> b`.
            '<' if self.consume('>') => BinOpKind::Ne,
            '<' => BinOpKind::Lt,
            // Both `==` and the ngspice numparam single `=` compare for
            // equality; assignment never occurs inside an expression.
            '=' => {
                self.consume('=');
                BinOpKind::Eq
            }
            '!' if self.consume('=') => BinOpKind::Ne,
            '+' => BinOpKind::Add,
            '-' => BinOpKind::Sub,
            '%' => BinOpKind::Mod,
            '^' if matches!(syntax, OperatorSyntax::Ltspice | OperatorSyntax::Xyce) => {
                return Some((BinOpKind::Ne, BinaryLevel::Boolean));
            }
            '^' => BinOpKind::Pow,
            '*' if self.consume('*') => BinOpKind::Pow,
            '*' => BinOpKind::Mul,
            '/' => BinOpKind::Div,
            _ => return None,
        };
        Some((op, level(op)))
    }

    /// In a control expression only, ngspice's word operators (frontend/
    /// parse.c:785 PPlex): `gt`, `lt`, `ge`, `le`, `ne`, `eq`, `and` and `or`
    /// at the cursor, ended by an operator character, a blank or the end of
    /// the text. Consumes the word it names.
    fn word_operator(&mut self) -> Option<BinOpKind> {
        if !self.control_vectors {
            return None;
        }
        let rest = &self.input[self.pos..];
        let (op, length) = [
            ("gt", BinOpKind::Gt),
            ("lt", BinOpKind::Lt),
            ("ge", BinOpKind::Ge),
            ("le", BinOpKind::Le),
            ("ne", BinOpKind::Ne),
            ("eq", BinOpKind::Eq),
            ("or", BinOpKind::Or),
            ("and", BinOpKind::And),
        ]
        .into_iter()
        .find(|(word, _)| {
            rest.get(..word.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(word))
                && rest[word.len()..]
                    .chars()
                    .next()
                    .is_none_or(is_word_operator_end)
        })
        .map(|(word, op)| (op, word.len()))?;
        self.pos += length;
        Some(op)
    }

    /// In a control expression only, `(a, b)` is the complex number ngspice's
    /// comma operator makes (frontend/parse-bison.y:131; maths/cmaths/
    /// cmath3.c:95 `cx_comma`): real part re(a) + im(b), imaginary part
    /// im(a) + re(b). The cursor is at the comma.
    #[inline(never)]
    fn parse_comma(&mut self, (first, first_depth): Parsed) -> Result<Parsed, ExprError> {
        self.consume(',');
        let (second, second_depth) = self.parse_ternary()?;
        self.skip_ws();
        let part = |name: &str, operand: &Expr| Expr::FnCall {
            name: name.into(),
            args: vec![operand.clone()],
        };
        let real = Expr::BinOp {
            op: BinOpKind::Add,
            left: Box::new(part("REAL", &first)),
            right: Box::new(part("IMAG", &second)),
        };
        let imaginary = Expr::BinOp {
            op: BinOpKind::Add,
            left: Box::new(part("IMAG", &first)),
            right: Box::new(part("REAL", &second)),
        };
        // REAL and IMAG wrap each operand one level down, a sum joins each
        // pair, and the product with j puts the imaginary sum a level below
        // the outer sum's.
        Self::checked((
            Expr::BinOp {
                op: BinOpKind::Add,
                left: Box::new(real),
                right: Box::new(Expr::BinOp {
                    op: BinOpKind::Mul,
                    left: Box::new(imaginary),
                    right: Box::new(Expr::ComplexNumber(ComplexValue::new(0.0, 1.0))),
                }),
            },
            4 + first_depth.max(second_depth),
        ))
    }

    /// In a control expression only, `x[i]` or `x[lo,hi]` written directly
    /// after an operand indexes it, binding tighter than `^` (ngspice
    /// frontend/parse-bison.y:93 `%left '[' ']'`). The call `[]` takes the
    /// operand and then the bound or bounds.
    #[inline(never)]
    fn parse_index(&mut self, (mut operand, mut depth): Parsed) -> Result<Parsed, ExprError> {
        if !self.control_vectors {
            return Ok((operand, depth));
        }
        while self.consume('[') {
            let (bound, bound_depth) = self.parse_ternary()?;
            let mut args_depth = depth.max(bound_depth);
            let mut args = vec![operand, bound];
            self.skip_ws();
            if self.consume(',') {
                let (upper, upper_depth) = self.parse_ternary()?;
                args_depth = args_depth.max(upper_depth);
                args.push(upper);
                self.skip_ws();
            }
            if !self.consume(']') {
                return Err(ExprError::UnexpectedChar(self.peek().unwrap_or('\0')));
            }
            (operand, depth) = Self::checked((
                Expr::FnCall {
                    name: "[]".into(),
                    args,
                },
                1 + args_depth,
            ))?;
        }
        Ok((operand, depth))
    }

    /// ngspice's `not` in a control expression (frontend/parse.c:817).
    fn word_not(&mut self) -> bool {
        let rest = &self.input[self.pos..];
        let matched = self.control_vectors
            && rest
                .get(..3)
                .is_some_and(|head| head.eq_ignore_ascii_case("not"))
            && rest[3..].chars().next().is_none_or(is_word_operator_end);
        if matched {
            self.pos += 3;
        }
        matched
    }

    /// Parse primary expressions (numbers, params, functions, parens)
    fn parse_primary(&mut self) -> Result<Parsed, ExprError> {
        self.skip_ws();

        // Xyce treats braces as ordinary expression-grouping delimiters at
        // every nesting depth, alongside parentheses.
        if self.check('(') || self.check('{') {
            let open = self.advance().ok_or(ExprError::UnexpectedChar('\0'))?;
            let close = if open == '(' { ')' } else { '}' };
            let mut expr = self.parse_ternary()?; // Full expression inside parens
            self.skip_ws();
            if open == '(' && self.control_vectors && self.check(',') {
                expr = self.parse_comma(expr)?;
            }
            if !self.consume(close) {
                return Err(if open == '(' {
                    ExprError::MissingCloseParen
                } else {
                    ExprError::TrailingInput("missing closing brace".to_string())
                });
            }
            return Ok(expr);
        }

        // SPICE and Xyce use single quotes as expression delimiters, with
        // the same grouping semantics as braces or parentheses. Double
        // quotes remain reserved for string values such as table filenames.
        if self.consume('\'') {
            let expr = self.parse_ternary()?;
            self.skip_ws();
            if !self.consume('\'') {
                return Err(ExprError::MissingCloseQuote);
            }
            return Ok(expr);
        }

        // Double quotes denote string literals in file-backed expression
        // functions such as TABLE("wave.dat").  Preserve the unquoted value
        // in the AST; the runtime behavioral compiler performs the actual
        // file lookup after parameter expansion.
        if self.consume('"') {
            return self.parse_string_literal().map(|literal| (literal, 1));
        }

        // Number
        if let Some(c) = self.peek()
            && (c.is_ascii_digit() || c == '.')
        {
            return self.parse_number().map(|number| (number, 1));
        }

        // Identifier (parameter or function)
        if let Some(c) = self.peek()
            && is_expr_ident_start(c)
        {
            return self.parse_ident_or_fn();
        }

        Err(ExprError::UnexpectedChar(self.peek().unwrap_or('\0')))
    }

    /// Parse a double-quoted string after its opening `"`.
    ///
    /// Apart from [`Self::parse_primary`] so that its locals stay out of the
    /// frame every parenthesis recurses through.
    #[inline(never)]
    fn parse_string_literal(&mut self) -> Result<Expr, ExprError> {
        let mut value = String::new();
        loop {
            let Some(character) = self.advance() else {
                return Err(ExprError::MissingCloseQuote);
            };
            // To the next quote, as the deck lexer reads a string: a
            // backslash in a Windows path is a separator.
            match character {
                '"' => break,
                _ => value.push(character),
            }
        }
        Ok(if self.control_vectors {
            // A quoted control vector may contain operator characters,
            // including ':' in SENS model/design-parameter names. Keep
            // ordinary expressions' string literals and ternary grammar.
            Expr::Param(value.to_uppercase())
        } else {
            Expr::StringLiteral(value)
        })
    }

    /// Parse a number with optional SPICE suffix
    ///
    /// Shapes follow ngspice numparam (xpressn.c `fetchnumber`): a scale
    /// suffix may follow even after a scientific exponent (`1e3k` = 1e6) and
    /// any remaining letters are swallowed (`10kOhm`, `1MegHz`). The scale
    /// table is [`crate::netlist::lexer::spice_suffix_scale`], the same one
    /// every netlist value position reads.
    fn parse_number(&mut self) -> Result<Expr, ExprError> {
        let start = self.pos;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            if self.advance().is_none() {
                break;
            }
        }

        if self.check('.') {
            self.advance();
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                if self.advance().is_none() {
                    break;
                }
            }
        }

        // A scientific exponent needs at least one digit; otherwise the
        // `e`/`E` is a unit letter (`2e` = 2.0, like `2x`).
        if self.peek().is_some_and(|ch| matches!(ch, 'e' | 'E')) {
            let exponent_start = self.pos;
            self.advance();
            if self.peek().is_some_and(|ch| matches!(ch, '+' | '-')) {
                self.advance();
            }
            let digits_start = self.pos;
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                if self.advance().is_none() {
                    break;
                }
            }
            if self.pos == digits_start && !self.aborted {
                self.pos = exponent_start;
            }
        }

        let numeric_end = self.pos;

        // `4k7`, where the deck's own program reads decimals after the scale.
        if crate::spice_number::number_reading().decimals_after_scale
            && let Some((value, tail)) = crate::spice_number::decimals_after_scale(
                &self.input[start..numeric_end],
                &self.input[numeric_end..],
            )
        {
            while self.pos < numeric_end + tail || self.peek().is_some_and(char::is_alphabetic) {
                if self.advance().is_none() {
                    break;
                }
            }
            return Ok(Expr::Number(value));
        }

        // Like ngspice numparam (xpressn.c `parseunit`), the unit and any
        // trailing letters are swallowed (`10kOhm`). The scale itself comes
        // from the deck lexer's one suffix table, so a number means the same
        // thing here as in a value position: `1a` is a unit ampere rather
        // than numparam's atto, and `1mil` is 25.4e-6 rather than milli.
        // Xyce's engineering-expression imaginary suffix (`2.0J`) is the one
        // suffix a value position has no use for.
        // The micro sign and other non-ASCII unit letters (`5µ`, `1kΩ`) belong
        // to the suffix as they do in a value position.
        let mut multiplier = 1.0;
        let mut imaginary_literal = false;
        if self.peek().is_some_and(char::is_alphabetic) {
            let suffix_start = self.pos;
            while self.peek().is_some_and(char::is_alphabetic) {
                if self.advance().is_none() {
                    return Err(ExprError::UnexpectedChar('\0'));
                }
            }
            let suffix = &self.input[suffix_start..self.pos];
            let first = suffix
                .chars()
                .next()
                .expect("alphabetic suffix was just observed");
            imaginary_literal = first.eq_ignore_ascii_case(&'j');
            if !imaginary_literal {
                multiplier = crate::netlist::lexer::spice_suffix_scale(suffix).0;
            }
        }

        let num_str = &self.input[start..numeric_end];
        match num_str.parse::<f64>() {
            Ok(v) => {
                let value = crate::spice_number::scaled_spice_value(num_str, v, multiplier);
                if imaginary_literal {
                    Ok(Expr::ComplexNumber(ComplexValue::new(0.0, value)))
                } else {
                    Ok(Expr::Number(value))
                }
            }
            Err(_) => Err(ExprError::InvalidNumber(num_str.to_string())),
        }
    }

    /// Parse identifier or function call
    fn parse_ident_or_fn(&mut self) -> Result<Parsed, ExprError> {
        let name = match self.parse_identifier()? {
            Identifier::Operand(operand) => {
                let depth = operand_depth(&operand);
                return Ok((operand, depth));
            }
            Identifier::Call(name) => name,
        };
        // The ordinary expression grammar folds parameter names. Read one
        // event node directly to retain its HDL spelling and hierarchy.
        if self.assertion_events
            && matches!(name.as_str(), "D" | "E")
            && let Some((raw, _)) = self.input[self.pos..].split_once(')')
            && crate::netlist::digital_output::is_event_name(raw.trim())
        {
            self.pos += raw.len() + 1;
            let args = vec![Expr::Param(raw.trim().to_owned())];
            return Ok((Expr::FnCall { name, args }, 2));
        }
        // Lead current and power probes can also name .FUNCs. Preserve
        // ordinary argument expressions, but accept a device reference
        // such as X1:Q1 when the expression grammar cannot parse it.
        let device_probe = is_lead_current_call_name(&name) || matches!(name.as_str(), "P" | "W");
        let raw = is_classic_probe_accessor(&name)
            || (self.control_vectors
                && name
                    .rsplit_once('.')
                    .is_some_and(|(_, probe)| matches!(probe, "V" | "I" | "N")));
        if !raw {
            let arguments_start = self.pos;
            match self.parse_call_arguments() {
                Ok((args, depth))
                    if !device_probe
                        || !is_bare_probe_reference(
                            &self.input[arguments_start..self.pos - ')'.len_utf8()],
                        ) =>
                {
                    return Ok((Expr::FnCall { name, args }, depth + 1));
                }
                Err(error) if !device_probe || self.aborted => return Err(error),
                _ => self.pos = arguments_start,
            }
        }
        // Each raw argument is a name, a leaf one level down.
        let reads_device_values = name.rsplit('.').next() == Some("N");
        let args = self.parse_raw_probe_arguments(reads_device_values)?;
        let depth = if args.is_empty() { 1 } else { 2 };
        Ok((Expr::FnCall { name, args }, depth))
    }

    /// Scan the identifier at the cursor: a complete operand, or the name of
    /// a call with the cursor past its `(`.
    ///
    /// Apart from [`Self::parse_ident_or_fn`] so that the scan's locals stay
    /// out of the frame every nested call's argument recurses through.
    #[inline(never)]
    fn parse_identifier(&mut self) -> Result<Identifier, ExprError> {
        let start = self.pos;

        // Device parameters are atomic probe names. Keep their brackets and
        // hierarchy separators inside the leaf instead of treating them as
        // arithmetic syntax. An ordinary @-prefixed identifier remains valid.
        if self.check('@') {
            let mut end = self.pos;
            let remaining = &self.input[self.pos..];
            for ch in remaining.chars() {
                if self.poll_abort() {
                    return Err(ExprError::UnexpectedChar('\0'));
                }
                if !(is_expr_ident_continue(ch) || ch == ':') {
                    break;
                }
                end += ch.len_utf8();
            }
            if self.input[end..].starts_with('[') {
                while self.pos < end {
                    if self.advance().is_none() {
                        return Err(ExprError::UnexpectedChar('\0'));
                    }
                }
                self.advance();
                let parameter_start = self.pos;
                while let Some(ch) = self.peek() {
                    if !is_expr_ident_continue(ch) {
                        break;
                    }
                    if self.advance().is_none() {
                        return Err(ExprError::UnexpectedChar('\0'));
                    }
                }
                if end == start + 1 || self.pos == parameter_start || !self.consume(']') {
                    return Err(ExprError::UnexpectedChar(self.peek().unwrap_or('\0')));
                }
                // A Verilog-A module tells the variable `gm` from `GM`.
                let device = self.input[start..parameter_start].to_uppercase();
                let parameter = &self.input[parameter_start..self.pos];
                return Ok(Identifier::Operand(Expr::Param(device + parameter)));
            }
        }

        self.advance();
        while let Some(c) = self.peek() {
            let colon_name = self.colon_identifiers
                && c == ':'
                && self.input[self.pos + 1..]
                    .chars()
                    .next()
                    .is_some_and(is_expr_ident_continue);
            if is_expr_ident_continue(c) || colon_name {
                if self.advance().is_none() {
                    break;
                }
            } else {
                break;
            }
        }

        // ASCII case folding, as the parameter tables key their names.
        let authored = &self.input[start..self.pos];
        let name = authored.to_ascii_uppercase();

        self.skip_ws();

        // Check for function call
        if self.consume('(') {
            return Ok(Identifier::Call(name));
        }
        Ok(Identifier::Operand(match name.as_str() {
            "PI" => Expr::Number(std::f64::consts::PI),
            "EXP" => Expr::Number(std::f64::consts::E),
            "TRUE" => Expr::Number(1.0),
            "FALSE" => Expr::Number(0.0),
            // `X1:gm`, the same device value.
            _ => Expr::Param(match authored.rfind(':') {
                Some(colon) => name[..colon].to_owned() + &authored[colon..],
                None => name,
            }),
        }))
    }

    /// Parse a raw probe's argument list after `(`, through the closing `)`:
    /// each argument is a name taken verbatim, never an expression. That of
    /// `N(X1:gm)` keeps the case of its parameter.
    #[inline(never)]
    fn parse_raw_probe_arguments(
        &mut self,
        reads_device_values: bool,
    ) -> Result<Vec<Expr>, ExprError> {
        let mut args = Vec::new();
        loop {
            self.skip_ws();
            let argument_start = self.pos;
            while let Some(ch) = self.peek() {
                if matches!(ch, ',' | ')') {
                    break;
                }
                if self.advance().is_none() {
                    break;
                }
            }
            let argument = self.input[argument_start..self.pos].trim();
            if argument.is_empty() {
                if args.is_empty() && self.check(')') {
                    break;
                }
                return Err(ExprError::UnexpectedChar(self.peek().unwrap_or('\0')));
            }
            let parameter = argument.rfind(':').filter(|_| reads_device_values);
            let (name, parameter) = argument.split_at(parameter.unwrap_or(argument.len()));
            args.push(Expr::Param(name.to_uppercase() + parameter));
            self.skip_ws();
            if self.consume(',') {
                continue;
            }
            break;
        }
        if !self.consume(')') {
            return Err(ExprError::MissingCloseParen);
        }
        Ok(args)
    }

    /// Parse ordinary call arguments after `(`, through the closing `)`,
    /// with the deepest argument's depth (zero without arguments).
    fn parse_call_arguments(&mut self) -> Result<(Vec<Expr>, usize), ExprError> {
        let mut args = Vec::new();
        let mut depth = 0;

        self.skip_ws();
        if !self.check(')') {
            loop {
                let (arg, arg_depth) = self.parse_ternary()?;
                args.push(arg);
                depth = depth.max(arg_depth);
                self.skip_ws();
                if !self.consume(',') {
                    break;
                }
            }
        }

        self.skip_ws();
        if !self.consume(')') {
            return Err(ExprError::MissingCloseParen);
        }
        Ok((args, depth))
    }
}

/// The depth of an operand the identifier scan built whole, such as a
/// device-parameter probe: a few nodes, so walking them is cheap.
fn operand_depth(operand: &Expr) -> usize {
    let mut deepest = 0;
    let mut pending = vec![(operand, 1)];
    while let Some((node, depth)) = pending.pop() {
        deepest = deepest.max(depth);
        match node {
            Expr::BinOp { left, right, .. } => {
                pending.push((right, depth + 1));
                pending.push((left, depth + 1));
            }
            Expr::UnaryOp { operand, .. } => pending.push((operand, depth + 1)),
            Expr::FnCall { args, .. } => {
                pending.extend(args.iter().map(|arg| (arg, depth + 1)));
            }
            _ => {}
        }
    }
    deepest
}

/// What [`ExprParser::parse_identifier`] found at the cursor.
enum Identifier {
    /// A complete operand: a parameter, a named constant, or a device
    /// parameter probe `@dev[param]`.
    Operand(Expr),
    /// A call's name, with the cursor past its `(`.
    Call(String),
}

/// A single sign or a flat binary chain needs only the inline entry.
#[derive(Default)]
struct Operators {
    top: Option<Pending>,
    rest: Vec<Pending>,
}

impl Operators {
    fn push(&mut self, op: Pending) {
        if let Some(top) = self.top.replace(op) {
            self.rest.push(top);
        }
    }

    fn pop(&mut self) -> Option<Pending> {
        std::mem::replace(&mut self.top, self.rest.pop())
    }
}

enum Pending {
    Unary(Option<UnaryOpKind>, BinaryLevel),
    Binary(Parsed, BinOpKind, BinaryLevel),
    Then(Parsed),
    Else(Parsed, Parsed),
}

fn boolean_operand((value, depth): Parsed, syntax: OperatorSyntax) -> Result<Parsed, ExprError> {
    // A comparison or a previous XOR already returns exactly zero or one.
    if matches!(
        &value,
        Expr::BinOp {
            op: BinOpKind::Eq
                | BinOpKind::Ne
                | BinOpKind::Gt
                | BinOpKind::Ge
                | BinOpKind::Lt
                | BinOpKind::Le
                | BinOpKind::And
                | BinOpKind::Or,
            ..
        }
    ) {
        return Ok((value, depth));
    }
    // LTspice 26.1.1 returns 1 for both 0.5^0 and V(in)^0 at 0.5 V.
    let (op, threshold) = match syntax {
        OperatorSyntax::Ltspice => (BinOpKind::Ge, 0.5),
        OperatorSyntax::Xyce => (BinOpKind::Gt, 0.0),
        OperatorSyntax::Spice | OperatorSyntax::Qspice => unreachable!("caret is exponentiation"),
    };
    ExprParser::checked((
        Expr::BinOp {
            op,
            left: Box::new(value),
            right: Box::new(Expr::Number(threshold)),
        },
        depth + 1,
    ))
}

/// Loosest first, including the two binding strengths of a sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BinaryLevel {
    Or,
    And,
    XyceNot,
    Boolean,
    Comparison,
    WordNot,
    Additive,
    Modulo,
    Multiplicative,
    Prefix,
    Power,
    Exponent,
}

/// Letters outside ASCII count, as in deck names (`.param α=1`, `{α*2}`).
/// The characters that end an ngspice word operator (frontend/parse.c:772
/// `specials`).
fn is_word_operator_end(c: char) -> bool {
    " \t%()-^+*,/|&<>~=".contains(c)
}

fn is_expr_ident_start(c: char) -> bool {
    c.is_alphabetic() || matches!(c, '_' | '`' | '@' | '#' | '$')
}

fn is_expr_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '`' | '@' | '#' | '.' | '$')
}

/// Device lead-current names (`IC`, `ID`, ...) outside the classic probe set.
/// They are raw probes only when an ordinary call cannot parse them.
fn is_lead_current_call_name(name: &str) -> bool {
    name != "IF"
        && crate::netlist::is_device_lead_current_accessor(name)
        && !is_classic_probe_accessor(name)
}

fn is_bare_probe_reference(text: &str) -> bool {
    let mut chars = text.trim().chars();
    chars.next().is_some_and(is_expr_ident_start) && chars.all(is_expr_ident_continue)
}

fn is_classic_probe_accessor(name: &str) -> bool {
    matches!(
        name,
        "N" | "V"
            | "VM"
            | "VR"
            | "VI"
            | "VP"
            | "VDB"
            | "I"
            | "IM"
            | "IR"
            | "II"
            | "IP"
            | "IDB"
            | "DNO"
            | "DNI"
    )
}
