//! Public entry points for parsing and evaluating expressions.
//!
//! `parse_expression` yields an AST that can be evaluated repeatedly, which
//! is what callers inside the Newton loop want. The `eval_*` helpers parse
//! and evaluate in one call for one-shot use. Each comes in a real-valued
//! form and a `_complex` form; the real form takes the real component.

use super::parser::OperatorSyntax;
use super::*;

//=============================================================================
// Public API
//=============================================================================

/// Parse a SPICE expression string into an AST
pub fn parse_expression(input: &str) -> Result<Expr, ExprError> {
    parse_with_syntax(input, OperatorSyntax::Spice)
}

impl ParamContext {
    /// Parse a source expression using the operator grammar of this scope.
    pub fn parse_expression(&self, input: &str) -> Result<Expr, ExprError> {
        parse_with_syntax(input, self.operator_syntax())
    }

    /// Parse an assertion with D() and E() reading case-sensitive event names.
    #[doc(hidden)]
    pub fn parse_assertion_expression(&self, input: &str) -> Result<Expr, ExprError> {
        ExprParser::new(input)
            .with_syntax(self.operator_syntax())
            .parse_assertion()
    }

    /// The cancellable form of [Self::parse_expression].
    /// Output expressions may refer to a device value as device:param.
    /// Preserve the deck's operator syntax and ordinary ternary parsing.
    #[doc(hidden)]
    pub fn parse_output_operand(&self, input: &str) -> Result<Expr, ExprError> {
        self.parse_output_operand_with_abort(input, &crate::abort_signal::NoAbort)
            .map_err(|error| match error {
                ParseExpressionWithAbortError::Parse(error) => error,
                ParseExpressionWithAbortError::Aborted => unreachable!("NoAbort cannot cancel"),
            })
    }

    #[doc(hidden)]
    pub fn parse_output_operand_with_abort(
        &self,
        input: &str,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Expr, ParseExpressionWithAbortError> {
        parse_output_with_syntax_and_abort(input, self.operator_syntax(), abort)
    }

    #[doc(hidden)]
    pub fn parse_expression_with_abort(
        &self,
        input: &str,
        abort: &dyn crate::abort_signal::AbortSignal,
    ) -> Result<Expr, ParseExpressionWithAbortError> {
        parse_with_syntax_and_abort(input, self.operator_syntax(), abort)
    }
}

fn parse_with_syntax(input: &str, syntax: OperatorSyntax) -> Result<Expr, ExprError> {
    if let Some(parsed) = ParseMemo::recall(input, syntax) {
        return parsed;
    }
    let mut parser = ExprParser::new(input).with_syntax(syntax);
    let parsed = parser.parse();
    ParseMemo::retain(input, syntax, &parsed);
    parsed
}

/// The parse of every distinct expression text read while a [`ParseMemo`]
/// scope is open on this thread, for each way of reading operators and suffixes.
type ParsedTexts = [rustc_hash::FxHashMap<Box<str>, Result<Expr, ExprError>>; 16];

thread_local! {
    static PARSED_TEXTS: std::cell::RefCell<Option<ParsedTexts>> =
        const { std::cell::RefCell::new(None) };
}

/// Keeps the parse of each expression text for as long as it lives.
///
/// Expanding a hierarchy evaluates one subcircuit body's value expressions
/// once per instance; parsing the same text again for each instance made the
/// parse, not the evaluation, most of a large hierarchical deck's expansion.
/// A parse depends only on the text, operators and number
/// suffixes, so a remembered parse is the parse. The memo is this thread's
/// alone and is dropped with the outermost scope.
pub(crate) struct ParseMemo {
    outermost: bool,
}

impl ParseMemo {
    /// Open a scope; an enclosing scope's memo stays in use.
    pub(crate) fn enter() -> Self {
        let outermost = PARSED_TEXTS.with(|texts| {
            let mut texts = texts.borrow_mut();
            let outermost = texts.is_none();
            if outermost {
                *texts = Some(Default::default());
            }
            outermost
        });
        Self { outermost }
    }

    fn recall(input: &str, syntax: OperatorSyntax) -> Option<Result<Expr, ExprError>> {
        let numbers = number_slot();
        PARSED_TEXTS.with(|texts| {
            texts
                .borrow()
                .as_ref()
                .and_then(|texts| texts[4 * syntax as usize + numbers].get(input).cloned())
        })
    }

    fn retain(input: &str, syntax: OperatorSyntax, parsed: &Result<Expr, ExprError>) {
        let numbers = number_slot();
        PARSED_TEXTS.with(|texts| {
            if let Some(texts) = texts.borrow_mut().as_mut() {
                texts[4 * syntax as usize + numbers].insert(input.into(), parsed.clone());
            }
        });
    }
}

/// Which of the four readings of numbers is in force.
fn number_slot() -> usize {
    let reading = crate::spice_number::number_reading();
    usize::from(reading.ngspice) + 2 * usize::from(reading.decimals_after_scale)
}

impl Drop for ParseMemo {
    fn drop(&mut self) {
        if self.outermost {
            PARSED_TEXTS.with(|texts| texts.borrow_mut().take());
        }
    }
}

#[derive(Debug)]
#[doc(hidden)]
pub enum ParseExpressionWithAbortError {
    Aborted,
    Parse(ExprError),
}

#[doc(hidden)]
pub fn parse_expression_with_abort(
    input: &str,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<Expr, ParseExpressionWithAbortError> {
    parse_with_syntax_and_abort(input, OperatorSyntax::Spice, abort)
}

pub(super) fn parse_with_syntax_and_abort(
    input: &str,
    syntax: OperatorSyntax,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<Expr, ParseExpressionWithAbortError> {
    if let Some(parsed) = ParseMemo::recall(input, syntax) {
        return parsed.map_err(ParseExpressionWithAbortError::Parse);
    }
    let mut parser = ExprParser::with_abort(input, abort).with_syntax(syntax);
    let result = parser.parse();
    if parser.was_aborted() {
        Err(ParseExpressionWithAbortError::Aborted)
    } else {
        ParseMemo::retain(input, syntax, &result);
        result.map_err(ParseExpressionWithAbortError::Parse)
    }
}

/// Parse an expression under Xyce's lexer, which reads `:` inside a name as
/// part of it: `{X1:R1:R*2}` names the device parameter `X1:R1:R`.
#[doc(hidden)]
pub fn parse_xyce_expression_with_abort(
    input: &str,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<Expr, ParseExpressionWithAbortError> {
    parse_output_with_syntax_and_abort(input, OperatorSyntax::Xyce, abort)
}

pub(super) fn parse_output_with_syntax_and_abort(
    input: &str,
    syntax: OperatorSyntax,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<Expr, ParseExpressionWithAbortError> {
    // Outside Xyce, retry only a rejected expression. In particular a?b:c
    // must keep its normal meaning even when there are no spaces.
    let normalized = crate::netlist::output_symbols::output_branch_vectors(input);
    let input = normalized.as_ref();
    if syntax != OperatorSyntax::Xyce {
        let parsed = parse_with_syntax_and_abort(input, syntax, abort);
        if !matches!(parsed, Err(ParseExpressionWithAbortError::Parse(_))) || !input.contains(':') {
            return parsed;
        }
    }
    let mut parser = ExprParser::with_abort(input, abort)
        .with_syntax(syntax)
        .with_colon_identifiers();
    let result = parser.parse();
    if parser.was_aborted() {
        Err(ParseExpressionWithAbortError::Aborted)
    } else {
        result.map_err(ParseExpressionWithAbortError::Parse)
    }
}

#[doc(hidden)]
pub fn parse_control_expression_prefix_with_abort(
    input: &str,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<(Expr, usize), ParseExpressionWithAbortError> {
    let mut parser = ExprParser::with_abort(input, abort);
    let result = parser.parse_control_prefix();
    if parser.was_aborted() {
        Err(ParseExpressionWithAbortError::Aborted)
    } else {
        result.map_err(ParseExpressionWithAbortError::Parse)
    }
}

#[doc(hidden)]
pub fn parse_control_expression_with_abort(
    input: &str,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<Expr, ParseExpressionWithAbortError> {
    let (expression, consumed) = parse_control_expression_prefix_with_abort(input, abort)?;
    if consumed == input.len() {
        Ok(expression)
    } else {
        Err(ParseExpressionWithAbortError::Parse(
            ExprError::TrailingInput(input[consumed..].to_owned()),
        ))
    }
}

/// Parse and evaluate a SPICE expression with the given context
pub fn eval_expression(input: &str, ctx: &ParamContext) -> Result<Value, ExprError> {
    let expr = ctx.parse_expression(input)?;
    evaluate(&expr, ctx)
}

/// Parse and evaluate a SPICE expression, preserving complex values.
pub fn eval_expression_complex(input: &str, ctx: &ParamContext) -> Result<ComplexValue, ExprError> {
    let expr = ctx.parse_expression(input)?;
    evaluate_complex(&expr, ctx)
}

impl From<ParseExpressionWithAbortError> for ExpressionEvaluationError {
    fn from(error: ParseExpressionWithAbortError) -> Self {
        match error {
            ParseExpressionWithAbortError::Aborted => Self::Aborted,
            ParseExpressionWithAbortError::Parse(error) => Self::Expression(error),
        }
    }
}

#[doc(hidden)]
pub fn eval_expression_complex_with_abort(
    input: &str,
    ctx: &ParamContext,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<ComplexValue, ExpressionEvaluationError> {
    let expr = ctx.parse_expression_with_abort(input, abort)?;
    evaluate_complex_with_functions_and_abort(
        &expr,
        ctx,
        &mut |_| Ok(None),
        &mut |_, _| Ok(None),
        abort,
    )
}

/// Probe forward bindings without consuming the live statistical stream. Reuse
/// the parsed expression and perform the selected evaluation only once.
pub(crate) fn eval_expression_complex_with_probe_and_abort(
    input: &str,
    ctx: &ParamContext,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<ComplexValue, ExpressionEvaluationError> {
    eval_expression_complex_with_probe_and_resolver(input, ctx, &mut |_| Ok(None), abort)
}

/// The resolver is a side-effect-free parameter lookup/filter: both the
/// isolated probe and the selected live evaluation consult the same bindings.
pub(crate) fn eval_expression_complex_with_probe_and_resolver(
    input: &str,
    ctx: &ParamContext,
    resolver: &mut impl FnMut(&str) -> Result<Option<ComplexValue>, ExprError>,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<ComplexValue, ExpressionEvaluationError> {
    let expr = ctx.parse_expression_with_abort(input, abort)?;
    // A function not yet defined is also a forward reference. Conservatively
    // probe calls (and grouping) before a prefix can draw from the live stream.
    if input.contains('(') || expression_needs_forward_reference_probe(&expr, ctx) {
        evaluate_complex_with_functions_and_abort(
            &expr,
            &ctx.isolated_random_clone(),
            resolver,
            &mut |_, _| Ok(None),
            abort,
        )?;
    }
    evaluate_complex_with_functions_and_abort(&expr, ctx, resolver, &mut |_, _| Ok(None), abort)
}

/// Known scalar bindings and builtin functions cannot introduce a missing name.
/// Keep their common path free of full parameter-environment snapshots. User
/// functions and retained bindings are conservatively probed because their
/// bodies can hide both forward references and statistical calls.
pub(crate) fn needs_forward_reference_probe(expression: &str, params: &ParamContext) -> bool {
    let Ok(parsed) = params.parse_expression(expression) else {
        return false;
    };
    expression_needs_forward_reference_probe(&parsed, params)
}

fn expression_needs_forward_reference_probe(expression: &Expr, params: &ParamContext) -> bool {
    let mut pending = vec![expression];
    while let Some(node) = pending.pop() {
        match node {
            Expr::Param(name)
                if params.get_complex(name).is_none()
                    || params.get_parameter_expression(name).is_some()
                    || params.get_global_expression(name).is_some() =>
            {
                return true;
            }
            Expr::FnCall { name, .. } if params.get_function(name).is_some() => return true,
            Expr::FnCall { args, .. } => pending.extend(args.iter()),
            Expr::BinOp { left, right, .. } => {
                pending.push(right);
                pending.push(left);
            }
            Expr::UnaryOp { operand, .. } => pending.push(operand),
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod parse_memo_tests {
    use super::*;

    fn value(expression: &Result<Expr, ExprError>) -> String {
        format!("{expression:?}")
    }

    #[test]
    fn a_remembered_parse_is_the_parse_for_each_suffix_reading() {
        let reading = crate::spice_number::NumberReading {
            ngspice: true,
            decimals_after_scale: true,
        };
        let texts = ["2x*r/2", "1x", "{oops", "a+(b", "2*4k7"];
        let plain = texts.map(|text| value(&parse_expression(text)));
        let ngspice = {
            let _reading = crate::spice_number::read_numbers_as(reading);
            texts.map(|text| value(&parse_expression(text)))
        };
        assert_ne!(plain[1], ngspice[1], "the readings differ on `x`");
        assert_ne!(plain[4], ngspice[4], "the readings differ on `4k7`");
        let _memo = ParseMemo::enter();
        for _ in 0..2 {
            assert_eq!(texts.map(|text| value(&parse_expression(text))), plain);
            let _reading = crate::spice_number::read_numbers_as(reading);
            assert_eq!(
                texts.map(|text| value(
                    &parse_expression_with_abort(text, &crate::abort_signal::NoAbort).map_err(
                        |error| match error {
                            ParseExpressionWithAbortError::Parse(error) => error,
                            ParseExpressionWithAbortError::Aborted => unreachable!(),
                        }
                    )
                )),
                ngspice
            );
        }
    }

    #[test]
    fn the_memo_lives_as_long_as_its_outermost_scope() {
        let outer = ParseMemo::enter();
        {
            let _inner = ParseMemo::enter();
            parse_expression("r*2").expect("parses");
        }
        assert!(ParseMemo::recall("r*2", OperatorSyntax::Spice).is_some());
        drop(outer);
        assert!(ParseMemo::recall("r*2", OperatorSyntax::Spice).is_none());
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;

    #[test]
    fn failed_forward_probes_leave_the_live_statistical_stream_untouched() {
        for source in ["aunif(0,1)+missing", "aunif(0,1)+late()"] {
            let mut params = ParamContext::new();
            params.set_random_seed(73);
            let reference = params.isolated_random_clone();
            assert!(
                eval_expression_complex_with_probe_and_abort(
                    source,
                    &params,
                    &crate::abort_signal::NoAbort
                )
                .is_err()
            );
            assert_eq!(
                eval_expression("aunif(0,1)", &params).unwrap(),
                eval_expression("aunif(0,1)", &reference).unwrap()
            );
        }
    }

    #[test]
    fn grouping_and_numeric_suffixes_cancel_at_every_parser_boundary() {
        for source in ["(1+2)", "{1+2}", "10kOhm", "2j", "'1/(27-28)'"] {
            let mut completed = false;
            for limit in 0..256 {
                let abort = crate::abort_signal::CountingAbort::new(limit);
                match parse_expression_with_abort(source, &abort) {
                    Err(ParseExpressionWithAbortError::Aborted) => {}
                    Ok(_) => completed = true,
                    result => panic!("{source}, poll limit {limit}: {result:?}"),
                }
                assert_eq!(abort.polls_after_abort(), 0, "{source}, poll limit {limit}");
                if completed {
                    break;
                }
            }
            assert!(completed, "{source} never completed");
        }
    }
}
