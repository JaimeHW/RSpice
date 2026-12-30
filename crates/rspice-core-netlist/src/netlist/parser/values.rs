//! Token, value, expression, and model-parameter helpers.

use super::*;
use crate::netlist::lexer::{Token, collect_contiguous_expression};

pub(super) fn card_values_may_sample(stream: &TokenStream) -> bool {
    // Any call may sample directly or through a user function. This avoids a
    // second builtin registry (including overloaded LIMIT) and leaves literal
    // cards and scalar parameter reads free of environment snapshots.
    stream
        .remaining_line_tokens()
        .iter()
        .any(|token| match &token.kind {
            TokenKind::Expression(expression) => {
                let Ok(parsed) = crate::netlist::expr::parse_expression(expression) else {
                    return false;
                };
                let mut pending = vec![&parsed];
                while let Some(node) = pending.pop() {
                    match node {
                        crate::netlist::expr::Expr::FnCall { .. } => return true,
                        crate::netlist::expr::Expr::BinOp { left, right, .. } => {
                            pending.push(left);
                            pending.push(right);
                        }
                        crate::netlist::expr::Expr::UnaryOp { operand, .. } => {
                            pending.push(operand)
                        }
                        _ => {}
                    }
                }
                false
            }
            _ => false,
        })
}

pub(super) fn split_spice_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut single_quote = false;
    let mut double_quote = false;
    let mut brace_depth = 0usize;

    for ch in line.chars() {
        match ch {
            '\'' if !double_quote => {
                single_quote = !single_quote;
                current.push(ch);
            }
            '"' if !single_quote => {
                double_quote = !double_quote;
                current.push(ch);
            }
            '{' if !single_quote && !double_quote => {
                brace_depth += 1;
                current.push(ch);
            }
            '}' if !single_quote && !double_quote => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(ch);
            }
            ',' | ' ' | '\t' if !single_quote && !double_quote && brace_depth == 0 => {
                if !current.is_empty() {
                    fields.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }

    if !current.is_empty() {
        fields.push(current);
    }

    fields
}

/// Rejoin `name = value` assignments that whitespace split across fields.
///
/// Every SPICE dialect accepts spaces around `=` in an instance parameter
/// list, and foundry PDKs use the spaced form freely — GF180MCU's device
/// netlists are written `xmn1 d g 0 0 nmos_3p3 W = 10u L = 0.28u`. A parser
/// that scans fields for one containing `=` sees `W`, `=`, `10u` as three
/// fields, finds its first `=` one field too late, and concludes the
/// subcircuit is named `W`.
///
/// Operates on already-split fields rather than raw text so quoting and
/// brace nesting have already been honoured: `{a = b}` arrives as one field
/// and is left alone, where a character-level rewrite would reach inside it.
///
/// Applied by callers that want it rather than folded into
/// [`split_spice_fields`], because a bare `=` is meaningful to some callers
/// and silently absorbing it everywhere would trade this bug for a subtler
/// one.
pub(super) fn coalesce_assignment_fields(fields: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(fields.len());
    let mut pending_value = false;

    for field in fields {
        // `name =` waiting for its value, or a lone `=` already joined onto
        // the name: the next field completes the assignment.
        if pending_value {
            if let Some(last) = out.last_mut() {
                last.push_str(&field);
            }
            pending_value = false;
            continue;
        }

        if field == "=" {
            // A lone `=` with no name before it is not an assignment; leave
            // it for the caller to reject with its own diagnostic.
            if out.is_empty() {
                out.push(field);
                continue;
            }
            if let Some(last) = out.last_mut() {
                last.push('=');
            }
            pending_value = true;
            continue;
        }

        if let Some(rest) = field.strip_prefix('=')
            && !out.is_empty()
        {
            if let Some(last) = out.last_mut() {
                last.push('=');
                last.push_str(rest);
            }
            // `=value` completes the assignment unless it was a bare `=`,
            // which the branch above already handled.
            continue;
        }

        if field.ends_with('=') && field.len() > 1 {
            out.push(field);
            pending_value = true;
            continue;
        }

        out.push(field);
    }

    out
}

pub(super) fn strip_wrapping_expression_delimiters(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let first = trimmed.as_bytes()[0] as char;
        let last = trimmed.as_bytes()[trimmed.len() - 1] as char;
        if (first == '\'' && last == '\'')
            || (first == '"' && last == '"')
            || (first == '{' && last == '}')
        {
            return &trimmed[1..trimmed.len() - 1];
        }
    }
    trimmed
}

pub(super) fn parse_numeric_field_value(
    raw_value: &str,
    params: &ParamContext,
    line_num: usize,
) -> Result<Value, ParseError> {
    finish_non_aborting_parse(parse_numeric_field_value_with_abort(
        raw_value, params, line_num, &NoAbort,
    ))
}

pub(super) fn parse_numeric_field_value_with_abort(
    raw_value: &str,
    params: &ParamContext,
    line_num: usize,
    abort: &dyn AbortSignal,
) -> Result<Value, ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    let expr = strip_wrapping_expression_delimiters(raw_value);
    if let Ok(value) = crate::netlist::lexer::parse_spice_value_complete(expr) {
        return Ok(value);
    }
    if let Some(value) = params.get(expr) {
        return Ok(value);
    }
    crate::netlist::expr::eval_expression_complex_with_abort(expr, params, abort)
        .map(|value| value.re)
        .map_err(|error| match error {
            crate::netlist::expr::ExpressionEvaluationError::Aborted => {
                ParseWithAbortError::Aborted
            }
            crate::netlist::expr::ExpressionEvaluationError::Expression(error) => {
                ParseError::InvalidValue(format!("line {line_num}: {error}")).into()
            }
        })
}

pub(super) fn parse_parametric_field_value(
    raw_value: &str,
    params: &ParamContext,
) -> ParametricValue {
    if let Some(value) = strip_wrapping_double_quoted_string_literal(raw_value) {
        return ParametricValue::String(value.to_string());
    }
    let expr = strip_wrapping_expression_delimiters(raw_value);
    if let Ok(value) = crate::netlist::lexer::parse_spice_value_complete(expr) {
        return ParametricValue::Resolved(value);
    }
    if params.get_string(expr).is_some() {
        return ParametricValue::StringExpression(expr.to_string());
    }
    // Only complete real literals are scope independent. Preserve every other
    // numeric expression for its owning context, including comparisons,
    // powers, complex literals and definitions not bound at this parse point.
    ParametricValue::Expression(expr.to_string())
}

/// `[4 5 6]`, `[4,5,6]` or `'{4,5,6}'`: an array value, in Spectre's and
/// Verilog-AMS's spellings. `None` when `raw` is neither.
pub(super) fn parse_parametric_array_value(
    raw_value: &str,
    params: &ParamContext,
) -> Option<ParametricValue> {
    let raw = raw_value.trim();
    let inner = raw
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .or_else(|| {
            raw.strip_prefix("'{")
                .map(|rest| rest.strip_suffix('\'').unwrap_or(rest))
                .and_then(|rest| rest.strip_suffix('}'))
        })?;
    Some(ParametricValue::Array(
        split_spice_fields(inner)
            .iter()
            .map(|element| parse_parametric_field_value(element, params))
            .collect(),
    ))
}

/// Rejoin `name=[4 5 6]`, which field splitting cut at each space or comma.
pub(super) fn rejoin_bracketed_array_fields(fields: Vec<String>) -> Vec<String> {
    let mut joined = Vec::with_capacity(fields.len());
    let mut open: Option<String> = None;
    for field in fields {
        match open.take() {
            Some(mut array) => {
                array.push(' ');
                array.push_str(&field);
                if field.ends_with(']') {
                    joined.push(array);
                } else {
                    open = Some(array);
                }
            }
            None if field
                .split_once('=')
                .is_some_and(|(_, value)| value.starts_with('[') && !value.ends_with(']')) =>
            {
                open = Some(field);
            }
            None => joined.push(field),
        }
    }
    joined.extend(open);
    joined
}

pub(super) fn strip_wrapping_double_quoted_string_literal(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && trimmed.as_bytes()[0] as char == '"'
        && trimmed.as_bytes()[trimmed.len() - 1] as char == '"'
    {
        Some(&trimmed[1..trimmed.len() - 1])
    } else {
        None
    }
}

pub(super) struct ParsedModelParams {
    /// Canonical parameter names in the order they appeared on the model
    /// card.  The typed value stores below deliberately optimize later
    /// resolution by representation, so they cannot reproduce Xyce's
    /// user-facing diagnostic order on their own.
    pub(super) authored_parameter_order: Vec<String>,
    pub(super) numeric: Vec<(String, Value)>,
    pub(super) expr: Vec<(String, String)>,
    /// Parameters whose value was a bare identifier this pass could not
    /// resolve, with the line that wrote them.
    ///
    /// Tracked separately from [`expr`](Self::expr) because the two carry
    /// different guarantees. A braced `{missing}` is an explicit expression
    /// whose resolution is somebody else's job — the XSPICE resolver rejects
    /// its own. A bare `noia = nmos_3p3_noia` used to be a parse error, and
    /// still has to become one if nothing in the finished deck defines the
    /// name; otherwise the model quietly takes its default. Keeping the list
    /// means end-of-parse validation can restore that error, with its line,
    /// without guessing from expression text which deferrals were which.
    pub(super) bare_ident_deferrals: Vec<(String, String, usize)>,
    pub(super) string: Vec<(String, String)>,
    pub(super) string_vector: Vec<(String, Vec<String>)>,
    pub(super) real_vector: Vec<(String, Vec<Value>)>,
    pub(super) real_vector_expr: Vec<(String, Vec<String>)>,
    pub(super) integer_vector: Vec<(String, Vec<i64>)>,
    pub(super) tolerances: Vec<crate::netlist::ModelTolerance>,
}

pub(super) fn strip_wrapping_string_literal(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let first = trimmed.as_bytes()[0] as char;
        let last = trimmed.as_bytes()[trimmed.len() - 1] as char;
        if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
            return Some(&trimmed[1..trimmed.len() - 1]);
        }
    }
    None
}

pub(super) fn parse_model_params(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_expression_params: bool,
    model_type: Option<&str>,
    model_name: &str,
    origin: &NetlistSourceLocation,
) -> Result<ParsedModelParams, ParseError> {
    let mut numeric_params = Vec::new();
    let mut expr_params = Vec::new();
    let mut string_params = Vec::new();
    let mut string_vector_params = Vec::new();
    let mut real_vector_params = Vec::new();
    let mut real_vector_expr_params = Vec::new();
    let integer_vector_params = Vec::new();
    let mut bare_ident_deferrals: Vec<(String, String, usize)> = Vec::new();
    let mut authored_names: Vec<(String, String)> = Vec::new();
    let mut tolerances = Vec::new();

    // The card ends a parenthesized list its line leaves open: QSPICE,
    // LTspice and the XSPICE code models all read `.model Q NPN(BF=50` so.
    let mut opened_paren = stream.consume(&TokenKind::LParen);

    loop {
        skip_commas(stream);

        match &stream.peek().kind {
            TokenKind::RParen if opened_paren => {
                // More parameters may follow the list, in another list or in
                // none: ngspice reads a parenthesis as white space
                // (spicelib/parser/inpgtok.c:28, xspice/mif/mifutil.c:69).
                stream.advance();
                skip_commas(stream);
                opened_paren = stream.consume(&TokenKind::LParen);
                continue;
            }
            TokenKind::RParen => {
                let has_params = !numeric_params.is_empty()
                    || !expr_params.is_empty()
                    || !string_params.is_empty()
                    || !string_vector_params.is_empty()
                    || !real_vector_params.is_empty()
                    || !real_vector_expr_params.is_empty()
                    || !integer_vector_params.is_empty();
                if has_params {
                    stream.advance();
                    skip_commas(stream);
                    if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
                        break;
                    }
                }
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "Unexpected ')' in .MODEL parameter list".to_string(),
                });
            }
            TokenKind::Newline | TokenKind::Eof => break,
            _ => {}
        }

        // PSpice writes a parameter's spread after its value.
        if let Some((_, parameter)) = authored_names.last()
            && let Some(scope) = super::model_tolerances::tolerance_keyword(stream, model_type)
        {
            let tolerance = super::model_tolerances::parse_model_tolerance(
                stream,
                line_num,
                params,
                defer_expression_params,
                scope,
                super::model_tolerances::SpreadParameter {
                    model_type,
                    card: model_name,
                    parameter,
                },
            )?;
            let takes_a_number = numeric_params.iter().any(|(name, _)| name == parameter)
                || expr_params.iter().any(|(name, _)| name == parameter);
            let refuse = |reason: &str| ParseError::Syntax {
                line: line_num,
                message: format!(
                    "The {} spread of {parameter} in model {model_name} {reason}",
                    scope.keyword()
                ),
            };
            if !takes_a_number {
                return Err(refuse("belongs to a parameter whose value is not a number"));
            }
            if tolerances
                .iter()
                .any(|other: &crate::netlist::ModelTolerance| {
                    other.scope == scope && other.parameter == tolerance.parameter
                })
            {
                return Err(refuse("is written twice"));
            }
            tolerances.push(tolerance);
            continue;
        }

        // Look for NAME=VALUE
        if let TokenKind::Ident(name) = &stream.peek().kind {
            let authored_name = stream.peek().lexeme.clone();
            let name = name.clone();
            rspice_core_base::statistical_draws::relabel(&authored_name);
            authored_names.push((authored_name, name.clone()));
            stream.advance();

            if stream.consume(&TokenKind::Equals) {
                if name.eq_ignore_ascii_case("VERSION")
                    && let Some(version) = try_dotted_model_version(stream)
                {
                    string_params.push((name, version));
                    continue;
                }
                match &stream.peek().kind {
                    TokenKind::StringLit(value) => {
                        let value = value.clone();
                        stream.advance();
                        string_params.push((name, value));
                    }
                    TokenKind::Other('<') => {
                        match parse_model_complex_literal(
                            stream,
                            line_num,
                            &name,
                            params,
                            defer_expression_params,
                        )? {
                            ParsedModelComplexLiteral::Resolved(value) => {
                                string_params.push((name, value));
                            }
                            ParsedModelComplexLiteral::Deferred { real, imag } => {
                                expr_params.push((
                                    name,
                                    crate::netlist::encode_deferred_xspice_complex(&real, &imag),
                                ));
                            }
                        }
                    }
                    // Numeric tokens are values even when the parameter name
                    // also admits a bare string form (for example XSPICE
                    // `*_PATH` parameters).  A numeric filename is preserved
                    // only for the explicitly string-valued table payload;
                    // ordinary model geometry such as CORE `PATH=8.49` must
                    // remain numeric instead of silently moving to
                    // `string_params`.
                    TokenKind::Number(_)
                        if crate::netlist::xspice_param_preserves_numeric_string(&name) =>
                    {
                        let value = parse_model_bare_string_value(stream, line_num, &name)?;
                        push_model_string_value(
                            &mut string_params,
                            &mut string_vector_params,
                            &mut real_vector_params,
                            line_num,
                            &name,
                            &value,
                        )?;
                    }
                    TokenKind::Ident(value) => {
                        let value = value.clone();
                        if let Some(value) = bare_model_ident_string_value(
                            &name,
                            &value,
                            params,
                            defer_expression_params,
                            model_type,
                        ) {
                            stream.advance();
                            match value {
                                BareModelIdentString::Literal(value) => push_model_string_value(
                                    &mut string_params,
                                    &mut string_vector_params,
                                    &mut real_vector_params,
                                    line_num,
                                    &name,
                                    &value,
                                )?,
                                BareModelIdentString::Deferred(expr) => {
                                    expr_params.push((name, expr));
                                }
                            }
                        } else if model_param_accepts_bare_string(&name, model_type) {
                            let value = parse_model_bare_string_value(stream, line_num, &name)?;
                            push_model_string_value(
                                &mut string_params,
                                &mut string_vector_params,
                                &mut real_vector_params,
                                line_num,
                                &name,
                                &value,
                            )?;
                        } else if xspice_model_type_accepts_contiguous_expressions(model_type)
                            && let Some(value) = try_xspice_model_scalar_expression(
                                stream,
                                params,
                                defer_expression_params,
                            )
                        {
                            push_model_scalar_expression_param(
                                &mut numeric_params,
                                &mut expr_params,
                                name,
                                value,
                                line_num,
                            )?;
                        } else if stream.model_expression_references_temperature(&value, params)
                            || params.expression_references_spectre_statistics(&value)
                        {
                            stream.advance();
                            expr_params.push((name, value));
                        } else if let Some(value) =
                            try_signed_model_value(stream, params, line_num, &name)?
                        {
                            numeric_params.push((name, value));
                        } else if param_is_part_annotation(&name)
                            && !model_type.is_some_and(|part| {
                                is_functional_part_type(part) && !is_card_annotation(&name)
                            })
                        {
                            let value = parse_model_bare_string_value(stream, line_num, &name)?;
                            push_model_string_value(
                                &mut string_params,
                                &mut string_vector_params,
                                &mut real_vector_params,
                                line_num,
                                &name,
                                &value,
                            )?;
                        } else {
                            // A bare identifier that does not resolve *here*
                            // is a forward parameter reference. It gets the
                            // same deferral a compound expression already
                            // receives one branch below — `noia = 'k*1'`
                            // deferring while `noia = k` hard-errored was an
                            // inconsistency, not a safety property.
                            //
                            // Forward references are ordinary in foundry
                            // corner libraries: GF180MCU's `.LIB typical`
                            // pulls in the MOS model cards before the
                            // `.LIB noise_corner` section defining the
                            // flicker-noise parameters they cite, so a
                            // single forward pass cannot have seen them yet.
                            //
                            // `resolve_static_model_expression_params` folds
                            // these back into numeric parameters once the
                            // whole deck has been read; anything still
                            // unresolved then is either genuinely
                            // temperature-dependent (correctly deferred to
                            // the builder) or a real typo, which the builder
                            // reports naming the model and parameter.
                            let TokenKind::Ident(reference) = &stream.peek().kind else {
                                unreachable!("ident branch matched before fallback")
                            };
                            let reference = reference.clone();
                            stream.advance();
                            bare_ident_deferrals.push((name.clone(), reference.clone(), line_num));
                            expr_params.push((name, reference));
                        }
                    }
                    TokenKind::Expression(_) => {
                        if xspice_model_type_accepts_contiguous_expressions(model_type)
                            && let Some(value) = try_xspice_model_scalar_expression(
                                stream,
                                params,
                                defer_expression_params,
                            )
                        {
                            push_model_scalar_expression_param(
                                &mut numeric_params,
                                &mut expr_params,
                                name,
                                value,
                                line_num,
                            )?;
                        } else {
                            let TokenKind::Expression(expr) = &stream.peek().kind else {
                                unreachable!("expression branch matched before fallback")
                            };
                            let expr = expr.clone();
                            stream.advance();
                            if defer_expression_params
                                || stream.model_expression_references_temperature(&expr, params)
                                || params.expression_references_spectre_statistics(&expr)
                            {
                                expr_params.push((name, expr));
                            } else if let Ok(value) =
                                stream.evaluate_model_expression(&expr, params)
                            {
                                numeric_params.push((
                                    name.clone(),
                                    real_model_value(value, line_num, &name)?,
                                ));
                            } else if let Some(value) = params.get_string(&expr) {
                                push_model_string_value(
                                    &mut string_params,
                                    &mut string_vector_params,
                                    &mut real_vector_params,
                                    line_num,
                                    &name,
                                    value,
                                )?;
                            } else {
                                expr_params.push((name, expr));
                            }
                        }
                    }
                    TokenKind::LBracket => {
                        if crate::netlist::xspice_param_prefers_string_vector(&name)
                            || model_vector_starts_with_complex(stream)
                            || model_vector_starts_with_string(
                                stream,
                                params,
                                defer_expression_params,
                            )
                        {
                            match parse_model_string_vector(
                                stream,
                                line_num,
                                &name,
                                params,
                                defer_expression_params,
                            )? {
                                ParsedModelStringVector::Resolved(values) => {
                                    string_vector_params.push((name, values));
                                }
                                ParsedModelStringVector::Deferred(expr) => {
                                    expr_params.push((name, expr));
                                }
                            }
                        } else {
                            match parse_model_real_vector(
                                stream,
                                line_num,
                                &name,
                                params,
                                defer_expression_params,
                            )? {
                                ParsedModelRealVector::Resolved(values) => {
                                    real_vector_params.push((name, values));
                                }
                                ParsedModelRealVector::Deferred(exprs) => {
                                    real_vector_expr_params.push((name, exprs));
                                }
                            }
                        }
                    }
                    kind if model_param_accepts_bare_string(&name, model_type)
                        && model_bare_string_token_can_start(kind)
                        && !matches!(kind, TokenKind::Number(_)) =>
                    {
                        let value = parse_model_bare_string_value(stream, line_num, &name)?;
                        push_model_string_value(
                            &mut string_params,
                            &mut string_vector_params,
                            &mut real_vector_params,
                            line_num,
                            &name,
                            &value,
                        )?;
                    }
                    _ => {
                        if xspice_model_type_accepts_contiguous_expressions(model_type)
                            && let Some(value) = try_xspice_model_scalar_expression(
                                stream,
                                params,
                                defer_expression_params,
                            )
                        {
                            push_model_scalar_expression_param(
                                &mut numeric_params,
                                &mut expr_params,
                                name,
                                value,
                                line_num,
                            )?;
                        } else if let Some(expr) =
                            try_deferred_model_temperature_value(stream, params)
                        {
                            expr_params.push((name, expr));
                        } else if stream.consume(&TokenKind::LParen) {
                            if let Some(value) =
                                try_signed_model_value(stream, params, line_num, &name)?
                            {
                                numeric_params.push((name, value));
                            }
                            if !stream.consume(&TokenKind::RParen) {
                                return Err(ParseError::Syntax {
                                    line: stream.line(),
                                    message:
                                        "Expected ')' after parenthesized model parameter value"
                                            .to_string(),
                                });
                            }
                        } else if let Some(value) =
                            try_signed_model_value(stream, params, line_num, &name)?
                        {
                            numeric_params.push((name, value));
                        } else {
                            return Err(ParseError::Syntax {
                                line: line_num,
                                message: format!(
                                    "Expected value for model parameter '{}', found {}",
                                    name,
                                    stream.peek().kind
                                ),
                            });
                        }
                    }
                }
            } else if model_param_accepts_bare_string(&name, model_type) {
                match &stream.peek().kind {
                    TokenKind::StringLit(value) => {
                        let value = value.clone();
                        stream.advance();
                        push_model_string_value(
                            &mut string_params,
                            &mut string_vector_params,
                            &mut real_vector_params,
                            line_num,
                            &name,
                            &value,
                        )?;
                    }
                    kind if model_bare_string_token_can_start(kind) => {
                        let value = parse_model_bare_string_value(stream, line_num, &name)?;
                        push_model_string_value(
                            &mut string_params,
                            &mut string_vector_params,
                            &mut real_vector_params,
                            line_num,
                            &name,
                            &value,
                        )?;
                    }
                    _ => numeric_params.push((name, 1.0)),
                }
            } else if let Some(expr) = try_deferred_model_temperature_value(stream, params) {
                expr_params.push((name, expr));
            } else if let Some(value) = try_signed_model_value(stream, params, line_num, &name)? {
                // Xyce and SPICE-compatible model cards also permit the
                // positional `NAME VALUE` form (for example, `BF 20`).
                // Consume only a value-like token here so bare model flags
                // retain their established numeric-one representation.
                numeric_params.push((name, value));
            } else {
                numeric_params.push((name, 1.0));
            }
        } else {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "Unexpected token in .MODEL parameter list: {}",
                    stream.peek().kind
                ),
            });
        }
    }

    let mut unique_names = HashSet::with_capacity(authored_names.len());
    for (authored_name, parsed_name) in &authored_names {
        let canonical_name = parsed_name.to_ascii_uppercase();
        if canonical_name == "LEVEL" {
            continue;
        }
        if !unique_names.insert(canonical_name.clone())
            && params.expression_dialect() == ExpressionDialect::Xyce
        {
            return Err(ParseError::DuplicateModelParameter(Box::new(
                DuplicateModelParameterError {
                    model_name: model_name.to_string(),
                    canonical_model_name: model_name.to_ascii_uppercase(),
                    parameter_name: authored_name.clone(),
                    canonical_parameter_name: canonical_name,
                    model_origin: origin.clone(),
                },
            )));
        }
    }

    Ok(ParsedModelParams {
        authored_parameter_order: authored_names
            .into_iter()
            .map(|(_, parsed_name)| parsed_name.to_ascii_uppercase())
            .collect(),
        numeric: numeric_params,
        expr: expr_params,
        string: string_params,
        string_vector: string_vector_params,
        real_vector: real_vector_params,
        real_vector_expr: real_vector_expr_params,
        integer_vector: integer_vector_params,
        tolerances,
        bare_ident_deferrals,
    })
}

enum BareModelIdentString {
    Literal(String),
    Deferred(String),
}

enum ParsedModelScalarExpression {
    Resolved(crate::ComplexValue),
    Deferred(String),
}

enum ParsedModelComplexComponent {
    Resolved(Value),
    Deferred(String),
}

enum ParsedModelComplexLiteral {
    Resolved(String),
    Deferred { real: String, imag: String },
}

enum ParsedModelStringVector {
    Resolved(Vec<String>),
    Deferred(String),
}

fn push_model_scalar_expression_param(
    numeric_params: &mut Vec<(String, Value)>,
    expr_params: &mut Vec<(String, String)>,
    name: String,
    value: ParsedModelScalarExpression,
    line_num: usize,
) -> Result<(), ParseError> {
    match value {
        ParsedModelScalarExpression::Resolved(value) => {
            let value = real_model_value(value, line_num, &name)?;
            numeric_params.push((name, value));
        }
        ParsedModelScalarExpression::Deferred(expr) => {
            expr_params.push((name, expr));
        }
    }
    Ok(())
}

fn xspice_model_type_accepts_contiguous_expressions(model_type: Option<&str>) -> bool {
    model_type
        .map(crate::codemodels::is_builtin_model_name)
        .unwrap_or(false)
}

fn try_xspice_model_scalar_expression(
    stream: &mut TokenStream,
    params: &ParamContext,
    defer_expression_params: bool,
) -> Option<ParsedModelScalarExpression> {
    let first = stream.peek().clone();
    if !model_scalar_expression_token_can_start(&first.kind) {
        return None;
    }

    let mut probe = stream.clone();
    let expr = collect_contiguous_expression(&mut probe)?;
    if !model_scalar_expression_is_compound(&first, &expr) {
        return None;
    }

    let expr = collect_contiguous_expression(stream)?;
    if !expr.contains(['j', 'J'])
        && let Ok(value) = crate::netlist::lexer::parse_spice_value_complete(&expr)
    {
        return Some(ParsedModelScalarExpression::Resolved(value.into()));
    }
    if let Some(value) = parse_boolean_literal(&expr) {
        return Some(ParsedModelScalarExpression::Resolved(value.into()));
    }
    if defer_expression_params
        || stream.model_expression_references_temperature(&expr, params)
        || params.expression_references_spectre_statistics(&expr)
    {
        return Some(ParsedModelScalarExpression::Deferred(expr));
    }

    match stream.evaluate_model_expression(&expr, params) {
        Ok(value) => Some(ParsedModelScalarExpression::Resolved(value)),
        Err(_) => Some(ParsedModelScalarExpression::Deferred(expr)),
    }
}

fn try_deferred_model_temperature_value(
    stream: &mut TokenStream,
    params: &ParamContext,
) -> Option<String> {
    if matches!(stream.peek().kind, TokenKind::Number(_)) {
        return None;
    }
    let checkpoint = stream.checkpoint();
    let expression = if let Some(expression) = take_value_expression_string(stream, params) {
        Some(expression)
    } else if stream.consume(&TokenKind::LParen) {
        take_value_expression_string(stream, params).filter(|_| stream.consume(&TokenKind::RParen))
    } else {
        collect_contiguous_expression(stream)
    };
    let Some(expression) = expression else {
        stream.restore_checkpoint(checkpoint);
        return None;
    };
    if stream.model_expression_references_temperature(&expression, params) {
        Some(expression)
    } else {
        stream.restore_checkpoint(checkpoint);
        None
    }
}

fn model_scalar_expression_token_can_start(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Ident(_)
            | TokenKind::Number(_)
            | TokenKind::Expression(_)
            | TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::LParen
    )
}

fn model_scalar_expression_is_compound(first: &Token, expr: &str) -> bool {
    model_scalar_expression_first_piece(first)
        .map(|piece| piece != expr)
        .unwrap_or(false)
}

fn model_scalar_expression_first_piece(token: &Token) -> Option<String> {
    match &token.kind {
        TokenKind::Ident(value) => Some(value.clone()),
        TokenKind::Expression(expr) => Some(format!("({expr})")),
        TokenKind::Number(value) if token.lexeme.is_empty() => Some(format_compact_number(*value)),
        TokenKind::Number(_) | TokenKind::Plus | TokenKind::Minus | TokenKind::LParen => {
            Some(token.lexeme.clone())
        }
        _ => None,
    }
}

fn bare_model_ident_string_value(
    name: &str,
    value: &str,
    params: &ParamContext,
    defer_expression_params: bool,
    model_type: Option<&str>,
) -> Option<BareModelIdentString> {
    if model_param_accepts_bare_string(name, model_type) {
        // Inside a subcircuit, a bare name its header declares with an
        // expression default is that parameter too, and each instance binds
        // it: ngspice passes `.model ... xfer file=touchstone` its Touchstone
        // file through `.subckt ... touchstone={touchstone}` and
        // `X1 ... touchstone=in_file` (examples/sp/file.cir).
        if defer_expression_params
            && (params.get_string(value).is_some()
                || params.get_parameter_expression(value).is_some())
        {
            return Some(BareModelIdentString::Deferred(value.to_string()));
        }
        if let Some(value) = params.get_string(value) {
            return Some(BareModelIdentString::Literal(value.to_string()));
        }
        return None;
    }

    if params.get(value).is_some()
        || parse_boolean_literal(value).is_some()
        || crate::netlist::lexer::parse_spice_value(value).is_ok()
    {
        return None;
    }

    if defer_expression_params && params.get_string(value).is_some() {
        return Some(BareModelIdentString::Deferred(value.to_string()));
    }

    if let Some(value) = params.get_string(value) {
        return Some(BareModelIdentString::Literal(value.to_string()));
    }

    None
}

pub(super) fn parse_model_bare_string_value(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
) -> Result<String, ParseError> {
    let mut value = String::new();
    let mut previous_end = None;

    loop {
        let token = stream.peek().clone();
        match token.kind {
            TokenKind::Comma
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::Newline
            | TokenKind::Eof => break,
            TokenKind::StringLit(_) if value.is_empty() => break,
            _ => {}
        }

        if let Some(end) = previous_end
            && token.span.start != end
        {
            break;
        }

        let Some(piece) = model_bare_string_piece_from_token(&token) else {
            break;
        };
        if piece.is_empty() {
            break;
        }

        previous_end = Some(token.span.end);
        value.push_str(&piece);
        stream.advance();
    }

    if value.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Expected string value for model parameter '{}', found {}",
                name,
                stream.peek().kind
            ),
        });
    }

    Ok(value)
}

fn model_bare_string_token_can_start(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Ident(_)
            | TokenKind::Number(_)
            | TokenKind::Equals
            | TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::AtSign
            | TokenKind::Tilde
            | TokenKind::Other(_)
    )
}

fn model_bare_string_piece_from_token(token: &Token) -> Option<String> {
    match &token.kind {
        TokenKind::Ident(_)
        | TokenKind::Number(_)
        | TokenKind::Equals
        | TokenKind::Plus
        | TokenKind::Minus
        | TokenKind::Star
        | TokenKind::Slash
        | TokenKind::AtSign
        | TokenKind::Tilde
        | TokenKind::Other(_) => Some(if token.lexeme.is_empty() {
            token.kind.to_string()
        } else {
            token.lexeme.clone()
        }),
        _ => None,
    }
}

fn model_param_accepts_bare_string(name: &str, model_type: Option<&str>) -> bool {
    crate::netlist::xspice_model_param_accepts_bare_string(name)
        || model_param_is_manufacturer_annotation(name)
        || model_param_accepts_contextual_bare_string(name, model_type)
}

/// `MFG=` names the part's manufacturer and carries no electrical meaning.
///
/// PSpice and LTspice both document it, and discrete libraries annotate device
/// cards of every type with it — `MFG=VISHAY`, `MFG=Linear_Systems`. It is kept
/// as a string parameter rather than discarded so the part's origin survives
/// into the model record.
fn model_param_is_manufacturer_annotation(name: &str) -> bool {
    name.eq_ignore_ascii_case("mfg")
}

/// Part annotations name the part a card describes: its manufacturer, vendor,
/// part number and kind (LTspice's diode catalog writes `type=silicon`,
/// `type=schottky`, its capacitor catalog `type=X5R`). They carry no electrical
/// meaning, so a bare word on one is read as text and never reaches a device.
pub(in crate::netlist) fn param_is_part_annotation(name: &str) -> bool {
    ["MFG", "VENDOR", "PN", "TYPE"]
        .iter()
        .any(|annotation| name.eq_ignore_ascii_case(annotation))
}

fn model_param_accepts_contextual_bare_string(name: &str, model_type: Option<&str>) -> bool {
    let Some(model_type) = model_type else {
        return false;
    };
    name.eq_ignore_ascii_case("model") && model_type.eq_ignore_ascii_case("multi_input_pwl")
        || name.eq_ignore_ascii_case("string")
            && model_type.eq_ignore_ascii_case("print_param_types")
        || (name.eq_ignore_ascii_case("fxpdata") || name.eq_ignore_ascii_case("fxmdata"))
            && model_type.eq_ignore_ascii_case("memristor")
        || super::is_nport_model_type(model_type)
            && matches!(
                super::nport_parameter(name),
                Ok((_, super::NPortParameterKind::Word(_)))
            )
}

fn push_model_string_value(
    string_params: &mut Vec<(String, String)>,
    string_vector_params: &mut Vec<(String, Vec<String>)>,
    real_vector_params: &mut Vec<(String, Vec<Value>)>,
    line_num: usize,
    name: &str,
    value: &str,
) -> Result<(), ParseError> {
    if value.trim_start().starts_with('[') {
        match parse_model_vector_string_literal(value, line_num, name)? {
            ModelVectorLiteral::Real(values) => real_vector_params.push((name.to_string(), values)),
            ModelVectorLiteral::String(values) => {
                string_vector_params.push((name.to_string(), values))
            }
        }
    } else {
        string_params.push((name.to_string(), value.to_string()));
    }
    Ok(())
}

pub(super) enum ModelVectorLiteral {
    Real(Vec<Value>),
    String(Vec<String>),
}

pub(super) fn parse_model_vector_string_literal(
    value: &str,
    line_num: usize,
    name: &str,
) -> Result<ModelVectorLiteral, ParseError> {
    let trimmed = value.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Model parameter vector '{}' from string parameter must be enclosed in '[' and ']'",
                name
            ),
        });
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let fields = split_spice_fields(inner);
    if fields.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("Model parameter vector '{}' cannot be empty", name),
        });
    }

    let mut real_values = Vec::with_capacity(fields.len());
    let mut all_numeric = true;
    for field in &fields {
        match crate::netlist::lexer::parse_spice_value(field) {
            Ok(value) if value.is_finite() => real_values.push(value),
            _ => {
                all_numeric = false;
                break;
            }
        }
    }

    if all_numeric {
        return Ok(ModelVectorLiteral::Real(real_values));
    }

    Ok(ModelVectorLiteral::String(
        fields
            .into_iter()
            .map(|field| {
                strip_wrapping_string_literal(&field)
                    .unwrap_or(field.as_str())
                    .to_string()
            })
            .collect(),
    ))
}

fn model_vector_starts_with_string(
    stream: &TokenStream,
    params: &ParamContext,
    defer_expression_params: bool,
) -> bool {
    let mut offset = 1usize;
    loop {
        match &stream.peek_n(offset).kind {
            TokenKind::Comma => offset += 1,
            TokenKind::StringLit(_) => return true,
            TokenKind::Ident(_) => {
                return !token_can_start_model_real_vector_value(
                    &stream.peek_n(offset).kind,
                    params,
                    defer_expression_params,
                );
            }
            TokenKind::Plus | TokenKind::Minus => {
                return !token_can_start_model_real_vector_value(
                    &stream.peek_n(offset + 1).kind,
                    params,
                    defer_expression_params,
                );
            }
            _ => return false,
        }
    }
}

fn model_vector_starts_with_complex(stream: &TokenStream) -> bool {
    let mut offset = 1usize;
    loop {
        match &stream.peek_n(offset).kind {
            TokenKind::Comma => offset += 1,
            TokenKind::Other('<') => return true,
            _ => return false,
        }
    }
}

fn token_can_start_model_real_vector_value(
    kind: &TokenKind,
    params: &ParamContext,
    defer_expression_params: bool,
) -> bool {
    match kind {
        TokenKind::Number(_) | TokenKind::Expression(_) => true,
        TokenKind::Ident(s) => {
            defer_expression_params
                || params.get(s).is_some()
                || crate::netlist::lexer::parse_spice_value(s).is_ok()
        }
        _ => false,
    }
}

fn parse_model_string_vector(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
    params: &ParamContext,
    defer_expression_params: bool,
) -> Result<ParsedModelStringVector, ParseError> {
    if !stream.consume(&TokenKind::LBracket) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("Expected '[' for model parameter vector '{}'", name),
        });
    }

    let mut values = Vec::new();
    let mut deferred_entries = Vec::new();
    loop {
        skip_commas(stream);

        match &stream.peek().kind {
            TokenKind::RBracket => {
                stream.advance();
                if deferred_entries.is_empty() {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!("Model parameter vector '{}' cannot be empty", name),
                    });
                }
                if deferred_entries.iter().any(|entry| {
                    matches!(
                        entry,
                        crate::netlist::DeferredXspiceStringVectorEntry::Complex { .. }
                    )
                }) {
                    return Ok(ParsedModelStringVector::Deferred(
                        crate::netlist::encode_deferred_xspice_complex_vector(&deferred_entries),
                    ));
                }
                return Ok(ParsedModelStringVector::Resolved(values));
            }
            TokenKind::StringLit(value) => {
                let value = value.clone();
                stream.advance();
                deferred_entries.push(crate::netlist::DeferredXspiceStringVectorEntry::Resolved(
                    value.clone(),
                ));
                values.push(value);
            }
            TokenKind::Other('<') => {
                match parse_model_complex_literal(
                    stream,
                    line_num,
                    name,
                    params,
                    defer_expression_params,
                )? {
                    ParsedModelComplexLiteral::Resolved(value) => {
                        deferred_entries.push(
                            crate::netlist::DeferredXspiceStringVectorEntry::Resolved(
                                value.clone(),
                            ),
                        );
                        values.push(value);
                    }
                    ParsedModelComplexLiteral::Deferred { real, imag } => {
                        deferred_entries.push(
                            crate::netlist::DeferredXspiceStringVectorEntry::Complex { real, imag },
                        );
                    }
                }
            }
            TokenKind::RParen | TokenKind::Newline | TokenKind::Eof => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Model parameter vector '{}' is missing ']'", name),
                });
            }
            _ => {
                let value = parse_model_string_vector_bare_value(stream, line_num, name)?;
                deferred_entries.push(crate::netlist::DeferredXspiceStringVectorEntry::Resolved(
                    value.clone(),
                ));
                values.push(value);
            }
        }
    }
}

fn parse_model_string_vector_bare_value(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
) -> Result<String, ParseError> {
    let mut value = String::new();
    let mut previous_end = None;

    loop {
        let token = stream.peek().clone();
        match token.kind {
            TokenKind::Comma | TokenKind::RBracket | TokenKind::Newline | TokenKind::Eof => break,
            TokenKind::StringLit(_) if value.is_empty() => break,
            _ => {}
        }

        if let Some(end) = previous_end
            && token.span.start != end
        {
            break;
        }

        let piece = if token.lexeme.is_empty() {
            token.kind.to_string()
        } else {
            token.lexeme
        };
        if piece.is_empty() {
            break;
        }

        previous_end = Some(token.span.end);
        value.push_str(&piece);
        stream.advance();
    }

    if value.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Expected string value in model parameter vector '{}', found {}",
                name,
                stream.peek().kind
            ),
        });
    }

    Ok(value)
}

fn parse_model_complex_literal(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
    params: &ParamContext,
    defer_expression_params: bool,
) -> Result<ParsedModelComplexLiteral, ParseError> {
    if !matches!(stream.peek().kind, TokenKind::Other('<')) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Expected complex value for model parameter '{}', found {}",
                name,
                stream.peek().kind
            ),
        });
    }
    stream.advance();

    let real = parse_model_complex_component(
        stream,
        line_num,
        name,
        params,
        "real",
        defer_expression_params,
    )?;
    let imag = parse_model_complex_component(
        stream,
        line_num,
        name,
        params,
        "imaginary",
        defer_expression_params,
    )?;

    skip_commas(stream);
    if !stream.consume(&TokenKind::Other('>')) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Expected '>' after complex model parameter '{}', found {}",
                name,
                stream.peek().kind
            ),
        });
    }

    match (real, imag) {
        (
            ParsedModelComplexComponent::Resolved(real),
            ParsedModelComplexComponent::Resolved(imag),
        ) => Ok(ParsedModelComplexLiteral::Resolved(format!(
            "<{} {}>",
            format_compact_number(real),
            format_compact_number(imag)
        ))),
        (real, imag) => Ok(ParsedModelComplexLiteral::Deferred {
            real: model_complex_component_expr(real),
            imag: model_complex_component_expr(imag),
        }),
    }
}

fn parse_model_complex_component(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
    params: &ParamContext,
    component: &str,
    defer_expression_params: bool,
) -> Result<ParsedModelComplexComponent, ParseError> {
    skip_commas(stream);

    let sign = match &stream.peek().kind {
        TokenKind::Plus => {
            stream.advance();
            1.0
        }
        TokenKind::Minus => {
            stream.advance();
            -1.0
        }
        _ => 1.0,
    };

    let expr =
        collect_model_complex_component_expression(stream).ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!(
                "Expected {component} part in complex model parameter '{}', found {}",
                name,
                stream.peek().kind
            ),
        })?;

    if !expr.contains(['j', 'J'])
        && let Ok(value) = crate::netlist::lexer::parse_spice_value_complete(&expr)
    {
        return Ok(ParsedModelComplexComponent::Resolved(sign * value));
    }
    if let Some(value) = parse_boolean_literal(&expr) {
        return Ok(ParsedModelComplexComponent::Resolved(sign * value));
    }
    if defer_expression_params {
        return Ok(ParsedModelComplexComponent::Deferred(signed_model_expr(
            sign, expr,
        )));
    }

    let value = stream.evaluate_model_expression(&expr, params).map_err(|err| {
        ParseError::InvalidValue(format!(
            "line {}: complex model parameter '{}' {} expression '{}' could not be resolved: {}",
            line_num, name, component, expr, err
        ))
    })?;
    Ok(ParsedModelComplexComponent::Resolved(
        sign * real_model_value(value, line_num, name)?,
    ))
}

fn model_complex_component_expr(component: ParsedModelComplexComponent) -> String {
    match component {
        ParsedModelComplexComponent::Resolved(value) => format_compact_number(value),
        ParsedModelComplexComponent::Deferred(expr) => expr,
    }
}

fn signed_model_expr(sign: Value, expr: String) -> String {
    if sign < 0.0 {
        format!("-({expr})")
    } else {
        expr
    }
}

fn collect_model_complex_component_expression(stream: &mut TokenStream) -> Option<String> {
    let mut pieces = Vec::new();
    let mut previous_end = None;
    let mut paren_depth = 0usize;
    let mut offset = 0usize;

    loop {
        let token = stream.peek_n(offset);
        if let Some(end) = previous_end
            && token.span.start != end
        {
            break;
        }

        let piece = match &token.kind {
            TokenKind::Comma | TokenKind::Newline | TokenKind::Eof if paren_depth == 0 => break,
            TokenKind::Other('>') if paren_depth == 0 => break,
            TokenKind::Ident(_)
            | TokenKind::Number(_)
            | TokenKind::Expression(_)
            | TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Other(_) => model_complex_component_piece(token),
            TokenKind::LParen => {
                paren_depth += 1;
                model_complex_component_piece(token)
            }
            TokenKind::RParen if paren_depth > 0 => {
                paren_depth -= 1;
                model_complex_component_piece(token)
            }
            _ => break,
        };

        if piece.is_empty() {
            break;
        }
        previous_end = Some(token.span.end);
        pieces.push(piece);
        offset += 1;
    }

    if pieces.is_empty() || paren_depth != 0 {
        return None;
    }

    for _ in 0..offset {
        stream.advance();
    }
    Some(pieces.join(""))
}

fn model_complex_component_piece(token: &Token) -> String {
    match &token.kind {
        TokenKind::Expression(expr) => format!("({expr})"),
        TokenKind::Number(value) if token.lexeme.is_empty() => format_compact_number(*value),
        _ if !token.lexeme.is_empty() => token.lexeme.clone(),
        _ => token.kind.to_string(),
    }
}

enum ParsedModelRealVector {
    Resolved(Vec<Value>),
    Deferred(Vec<String>),
}

enum ParsedModelRealVectorEntry {
    Resolved(Value),
    Deferred(String),
}

fn parse_model_real_vector(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
    params: &ParamContext,
    defer_expression_params: bool,
) -> Result<ParsedModelRealVector, ParseError> {
    if !stream.consume(&TokenKind::LBracket) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("Expected '[' for model parameter vector '{}'", name),
        });
    }

    let mut entries = Vec::new();
    loop {
        skip_commas(stream);

        match &stream.peek().kind {
            TokenKind::RBracket => {
                stream.advance();
                if entries.is_empty() {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!("Model parameter vector '{}' cannot be empty", name),
                    });
                }
                if entries
                    .iter()
                    .any(|entry| matches!(entry, ParsedModelRealVectorEntry::Deferred(_)))
                {
                    let exprs = entries
                        .into_iter()
                        .map(|entry| match entry {
                            ParsedModelRealVectorEntry::Resolved(value) => {
                                format_compact_number(value)
                            }
                            ParsedModelRealVectorEntry::Deferred(expr) => expr,
                        })
                        .collect();
                    return Ok(ParsedModelRealVector::Deferred(exprs));
                }
                let values = entries
                    .into_iter()
                    .map(|entry| match entry {
                        ParsedModelRealVectorEntry::Resolved(value) => value,
                        ParsedModelRealVectorEntry::Deferred(_) => unreachable!(),
                    })
                    .collect();
                return Ok(ParsedModelRealVector::Resolved(values));
            }
            TokenKind::RParen | TokenKind::Newline | TokenKind::Eof => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Model parameter vector '{}' is missing ']'", name),
                });
            }
            _ => {}
        }

        entries.push(parse_model_real_vector_entry(
            stream,
            line_num,
            name,
            params,
            defer_expression_params,
        )?);
    }
}

fn parse_model_real_vector_entry(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
    params: &ParamContext,
    defer_expression_params: bool,
) -> Result<ParsedModelRealVectorEntry, ParseError> {
    let sign = match &stream.peek().kind {
        TokenKind::Plus => {
            stream.advance();
            1.0
        }
        TokenKind::Minus => {
            stream.advance();
            -1.0
        }
        _ => 1.0,
    };

    let signed_expr = |expr: String| {
        if sign < 0.0 {
            format!("-({expr})")
        } else {
            expr
        }
    };

    let expr = collect_contiguous_expression(stream).ok_or_else(|| ParseError::Syntax {
        line: line_num,
        message: format!(
            "Expected numeric value in model parameter vector '{}', found {}",
            name,
            stream.peek().kind
        ),
    })?;

    let entry = if !expr.contains(['j', 'J'])
        && let Ok(value) = crate::netlist::lexer::parse_spice_value_complete(&expr)
    {
        ParsedModelRealVectorEntry::Resolved(sign * value)
    } else if let Some(value) = parse_boolean_literal(&expr) {
        ParsedModelRealVectorEntry::Resolved(sign * value)
    } else if defer_expression_params
        || stream.model_expression_references_temperature(&expr, params)
    {
        ParsedModelRealVectorEntry::Deferred(signed_expr(expr))
    } else {
        let value = stream.evaluate_model_expression(&expr, params).map_err(|err| {
            ParseError::InvalidValue(format!(
                "line {}: model parameter vector '{}' expression '{}' could not be resolved: {}",
                line_num, name, expr, err
            ))
        })?;
        ParsedModelRealVectorEntry::Resolved(sign * real_model_value(value, line_num, name)?)
    };

    if let ParsedModelRealVectorEntry::Resolved(value) = &entry
        && !value.is_finite()
    {
        return Err(ParseError::InvalidValue(format!(
            "line {}: model parameter vector '{}' contains non-finite value {}",
            stream.line(),
            name,
            value
        )));
    }

    Ok(entry)
}

fn try_dotted_model_version(stream: &mut TokenStream) -> Option<String> {
    skip_commas(stream);

    let mut parts = Vec::new();
    match &stream.peek().kind {
        TokenKind::Number(value) if value.is_finite() => {
            parts.push(format_compact_number(*value));
        }
        _ => return None,
    }

    let mut token_count = 1usize;
    loop {
        let previous_span = stream.peek_n(token_count - 1).span;
        let token = stream.peek_n(token_count);
        if token.span.start != previous_span.end {
            break;
        }

        let TokenKind::Number(value) = &token.kind else {
            break;
        };
        let component =
            dotted_version_tail_component(*value, token.span.end.saturating_sub(token.span.start))?;
        parts.push(component);
        token_count += 1;
    }

    if parts.len() < 2 {
        return None;
    }

    for _ in 0..token_count {
        stream.advance();
    }
    Some(parts.join("."))
}

fn format_compact_number(value: f64) -> String {
    format!("{value}")
}

fn dotted_version_tail_component(value: f64, span_len: usize) -> Option<String> {
    if !value.is_finite() || !(0.0..1.0).contains(&value) || span_len < 2 {
        return None;
    }
    let digits = span_len - 1;
    let scale = 10_f64.powi(digits as i32);
    let scaled = (value * scale).round();
    if (value * scale - scaled).abs() > 1e-9 {
        return None;
    }
    Some(format!("{:0width$}", scaled as u64, width = digits))
}

pub(super) fn expect_ident(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<String, ParseError> {
    skip_commas(stream);

    let first = stream.peek().clone();
    let TokenKind::Ident(head) = &first.kind else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("Expected identifier, found {:?}", first.kind),
        });
    };

    // Xyce permits punctuation-rich model names (for example
    // `TX39-20-13_3C80_25C`).  The lexer keeps `-` and digit fragments
    // separate because they are operators/numeric tokens elsewhere; when
    // those fragments are contiguous in the source they are one identifier
    // at this grammar boundary.
    let mut name = head.clone();
    let mut end = first.span.end;
    stream.advance();
    while stream.peek().span.start == end {
        let token = stream.peek().clone();
        let Some(fragment) = xyce_dev_name_fragment(&token) else {
            break;
        };
        name.push_str(&fragment);
        end = token.span.end;
        stream.advance();
    }
    if !name.chars().all(is_xyce_dev_name_char) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Invalid identifier '{}': contains unsupported punctuation",
                name
            ),
        });
    }
    Ok(name)
}

/// Consume an element-head name using Xyce's contiguous DEV token grammar.
///
/// The lexer intentionally keeps punctuation as separate tokens because those
/// characters are operators or delimiters in other parser contexts.  Xyce
/// nevertheless permits them inside a device name (for example `R+`), so the
/// element head is the one place where adjacent DEV fragments are reassembled.
/// Whitespace remains a hard boundary: a punctuation token after a separated
/// identifier is the next field, not part of the name.
pub(super) fn expect_element_name(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<String, ParseError> {
    skip_commas(stream);

    let first = stream.peek().clone();
    let TokenKind::Ident(head) = &first.kind else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("Expected element name, found {:?}", first.kind),
        });
    };
    if !crate::netlist::lexer::is_xyce_device_name(head) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("Invalid Xyce element name '{}'", first.lexeme),
        });
    }

    let mut name = head.clone();
    let mut end = first.span.end;
    stream.advance();
    while stream.peek().span.start == end {
        let token = stream.peek().clone();
        let Some(fragment) = xyce_dev_name_fragment(&token) else {
            break;
        };
        name.push_str(&fragment);
        end = token.span.end;
        stream.advance();
    }

    Ok(name)
}

fn xyce_dev_name_fragment(token: &Token) -> Option<String> {
    let fragment = match &token.kind {
        TokenKind::Ident(value) => value.clone(),
        TokenKind::Number(_) => token.lexeme.to_ascii_uppercase(),
        TokenKind::Plus => "+".to_string(),
        TokenKind::Minus => "-".to_string(),
        TokenKind::Star => "*".to_string(),
        TokenKind::Slash => "/".to_string(),
        TokenKind::AtSign => "@".to_string(),
        TokenKind::Tilde => "~".to_string(),
        TokenKind::LBracket => "[".to_string(),
        TokenKind::RBracket => "]".to_string(),
        TokenKind::Other(character) => character.to_string(),
        _ => return None,
    };
    fragment
        .chars()
        .all(is_xyce_dev_name_char)
        .then_some(fragment)
}

fn is_xyce_dev_name_char(character: char) -> bool {
    crate::netlist::lexer::is_xyce_device_name_char(character)
}

pub(super) fn expect_node(stream: &mut TokenStream, line_num: usize) -> Result<String, ParseError> {
    expect_node_spelled(stream, line_num, node_label_piece)
}

/// A node name as the deck spells it. `expect_node` folds identifiers to
/// upper case, the spelling every node table matches on; a name kept to be
/// quoted back to the author keeps theirs, and whoever matches it against a
/// node table folds case itself.
pub(super) fn expect_authored_node(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<String, ParseError> {
    expect_node_spelled(stream, line_num, authored_node_label_piece)
}

fn expect_node_spelled(
    stream: &mut TokenStream,
    line_num: usize,
    piece: fn(&crate::netlist::lexer::Token) -> Option<String>,
) -> Result<String, ParseError> {
    skip_commas(stream);

    if let Some(node) = consume_node_label(stream, piece) {
        return Ok(node);
    }

    let other = &stream.peek().kind;
    Err(ParseError::Syntax {
        line: line_num,
        message: format!("Expected node name, found {:?}", other),
    })
}

/// Consume a model name, at a `.model` card or at an instance's model field.
///
/// Model names are far more permissive than identifiers, and real libraries
/// lean on that. Digit-leading names (`1N4148`, `2N2222`, `74HC00`),
/// manufacturer suffixes joined by a hyphen (`2N3819-VSH`) and slash-qualified
/// names (`BC547A/PLP`, `LM741/NS`) are all commonplace, and all are accepted
/// by ngspice. The lexer splits those across several tokens because the same
/// characters are operators elsewhere, so the name is reassembled with the
/// node-label rule: pieces join only where they touch in the source. Whitespace
/// stays a hard boundary, which keeps `.model FOO D` from gluing a name to its
/// type, and the scan still stops cleanly at `(` or `=`.
pub(super) fn expect_model_name(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<String, ParseError> {
    skip_commas(stream);

    if let Some(name) = consume_node_label(stream, node_label_piece) {
        return Ok(name);
    }

    let other = &stream.peek().kind;
    Err(ParseError::Syntax {
        line: line_num,
        message: format!("Expected model name, found {:?}", other),
    })
}

/// Consume one node inside a bracket-delimited field without treating the
/// closing bracket as part of an adjacent punctuation-rich node name.
pub(super) fn expect_node_before_rbracket(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<String, ParseError> {
    skip_commas(stream);

    if let Some(node) = consume_node_label_before_rbracket(stream) {
        return Ok(node);
    }

    let other = &stream.peek().kind;
    Err(ParseError::Syntax {
        line: line_num,
        message: format!("Expected node name before ']', found {:?}", other),
    })
}

fn consume_node_label(
    stream: &mut TokenStream,
    label_piece: fn(&crate::netlist::lexer::Token) -> Option<String>,
) -> Option<String> {
    let mut node = label_piece(stream.peek())?;
    let mut end = stream.peek().span.end;
    stream.advance();

    while stream.peek().span.start == end {
        let Some(piece) = label_piece(stream.peek()) else {
            break;
        };
        node.push_str(&piece);
        end = stream.peek().span.end;
        stream.advance();
    }

    Some(node)
}

fn consume_node_label_before_rbracket(stream: &mut TokenStream) -> Option<String> {
    if matches!(stream.peek().kind, TokenKind::RBracket) {
        return None;
    }

    let mut node = node_label_piece(stream.peek())?;
    let mut end = stream.peek().span.end;
    stream.advance();

    while stream.peek().span.start == end && !matches!(stream.peek().kind, TokenKind::RBracket) {
        let Some(piece) = node_label_piece(stream.peek()) else {
            break;
        };
        node.push_str(&piece);
        end = stream.peek().span.end;
        stream.advance();
    }

    Some(node)
}

fn node_label_piece(token: &crate::netlist::lexer::Token) -> Option<String> {
    match &token.kind {
        TokenKind::Ident(s) => Some(s.clone()),
        TokenKind::Number(value) => Some(if token.lexeme.is_empty() {
            format_compact_number(*value)
        } else {
            token.lexeme.clone()
        }),
        _ => punctuation_node_name(token),
    }
}

fn authored_node_label_piece(token: &crate::netlist::lexer::Token) -> Option<String> {
    match &token.kind {
        TokenKind::Ident(_) if !token.lexeme.is_empty() => Some(token.lexeme.clone()),
        _ => node_label_piece(token),
    }
}

fn punctuation_node_name(token: &crate::netlist::lexer::Token) -> Option<String> {
    let name = match token.kind {
        TokenKind::Plus => "+",
        TokenKind::Minus => "-",
        TokenKind::Star => "*",
        TokenKind::Slash => "/",
        TokenKind::AtSign => "@",
        TokenKind::Tilde => "~",
        TokenKind::LBracket => "[",
        TokenKind::RBracket => "]",
        TokenKind::Other('#')
        | TokenKind::Other('%')
        | TokenKind::Other('.')
        | TokenKind::Other(':')
        | TokenKind::Other('`')
        | TokenKind::Other('!')
        | TokenKind::Other('$')
        | TokenKind::Other('^')
        | TokenKind::Other('&')
        | TokenKind::Other('|')
        | TokenKind::Other('\\')
        | TokenKind::Other('<')
        | TokenKind::Other('>')
        | TokenKind::Other('?') => token.lexeme.as_str(),
        _ => return None,
    };
    Some(name.to_string())
}

pub(super) fn expect_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<Value, ParseError> {
    expect_value_with_direction(stream, line_num, params, None)
}

pub(super) fn expect_value_with_direction(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    direction: Option<&mut Derivative>,
) -> Result<Value, ParseError> {
    let mut captured = Ok(0.0.into());
    let value = expect_value_capturing_direction(
        stream,
        line_num,
        params,
        direction.as_ref().map(|_| &mut captured),
    )?;
    if let Some(direction) = direction {
        *direction = captured.map_err(|error| ParseError::InvalidValue(error.to_string()))?;
    }
    Ok(value)
}

pub(super) fn expect_value_capturing_direction(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    mut direction: Option<&mut Result<Derivative, crate::netlist::expr::ExprError>>,
) -> Result<Value, ParseError> {
    let require_real = stream.requires_real_values();
    if let Some(direction) = direction.as_deref_mut() {
        *direction = Ok(0.0.into());
    }
    skip_commas(stream);

    // Handle optional sign prefix (+15 or -15)
    let sign = match &stream.peek().kind {
        TokenKind::Plus => {
            stream.advance();
            1.0
        }
        TokenKind::Minus => {
            stream.advance();
            -1.0
        }
        _ => 1.0,
    };

    match &stream.peek().kind {
        TokenKind::Number(v) => {
            let v = stream
                .numeric_literal(&stream.peek().lexeme, *v, params)
                .map_err(|error| ParseError::InvalidValue(error.to_string()))?;
            stream.note_literal(line_num, Some(v));
            stream.advance();
            Ok(v * sign)
        }
        TokenKind::Expression(expr) => {
            let expr = expr.clone();
            let value = stream
                .numeric_expression_capturing_direction(&expr, params, direction.as_deref_mut())
                .map_err(|e| ParseError::InvalidValue(e.to_string()))?;
            stream.note_literal(line_num, Some(value));
            stream.advance();
            if let Some(direction) = direction {
                *direction = std::mem::replace(direction, Ok(0.0.into())).map(|value| value * sign);
            }
            Ok(value * sign)
        }
        TokenKind::Ident(s) => {
            // Could be a parameter reference
            let value = if require_real {
                params
                    .get_complex(s)
                    .map(|value| stream.numeric_value(value))
                    .transpose()
                    .map_err(|error| ParseError::InvalidValue(error.to_string()))?
            } else {
                params.get(s)
            };
            if let Some(v) = value {
                if let Some(direction) = direction {
                    *direction = params
                        .parameter_direction(s)
                        .map(|direction| direction.re * sign);
                }
                stream.advance();
                Ok(v * sign)
            } else if let Some(v) = parse_boolean_literal(s) {
                stream.advance();
                Ok(v * sign)
            } else if let Ok(v) = crate::netlist::lexer::parse_spice_value(s) {
                let v = stream
                    .numeric_literal(s, v, params)
                    .map_err(|error| ParseError::InvalidValue(error.to_string()))?;
                stream.note_literal(line_num, Some(v));
                stream.advance();
                Ok(v * sign)
            } else if stream.binding_numeric_values() {
                let name = s.clone();
                let value = stream
                    .numeric_expression(&name, params)
                    .map_err(|error| ParseError::InvalidValue(error.to_string()))?;
                stream.advance();
                Ok(value * sign)
            } else {
                Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Expected value, found identifier '{}'", s),
                })
            }
        }
        other => Err(ParseError::Syntax {
            line: line_num,
            message: format!("Expected value, found {:?}", other),
        }),
    }
}

/// Read an exact integer literal, including a constant wrapped as an expression.
/// The lexer retains spelling even when its numeric payload has rounded to f64.
pub(super) fn expect_u64_literal(
    stream: &mut TokenStream,
    line_num: usize,
    field: &str,
) -> Result<u64, ParseError> {
    skip_commas(stream);
    let offset = usize::from(matches!(
        stream.peek().kind,
        TokenKind::Plus | TokenKind::Minus
    ));
    let token = stream.peek_n(offset);
    let raw = match &token.kind {
        TokenKind::Expression(expression) => expression.trim(),
        _ => token.lexeme.as_str(),
    };
    let negative = matches!(stream.peek().kind, TokenKind::Minus) ^ raw.starts_with('-');
    let magnitude = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let literal = format!("{}{magnitude}", if negative { "-" } else { "" });
    let value = crate::spice_number::parse_spice_u64_complete(&literal).ok_or_else(|| {
        ParseError::Syntax {
            line: line_num,
            message: format!(
                "{field} requires an integer numeric literal from 0 to {}, found '{literal}'",
                u64::MAX
            ),
        }
    })?;
    for _ in 0..=offset {
        stream.advance();
    }
    Ok(value)
}

/// Preserve literal precision while retaining the ordinary parameter/expression
/// grammar. Computed values are already f64; reject any fraction or value at
/// 2^64 before casting, since u64::MAX rounds up to that excluded endpoint.
pub(super) fn expect_u64_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    field: &str,
) -> Result<u64, ParseError> {
    skip_commas(stream);
    let offset = usize::from(matches!(
        stream.peek().kind,
        TokenKind::Plus | TokenKind::Minus
    ));
    let literal = match &stream.peek_n(offset).kind {
        TokenKind::Number(_) => true,
        TokenKind::Ident(name) => params.get(name).is_none() && parse_spice_value(name).is_ok(),
        TokenKind::Expression(expression) => {
            crate::netlist::lexer::parse_spice_value_complete(expression.trim()).is_ok()
        }
        _ => false,
    };
    if literal {
        if stream.requires_real_values() {
            let token = stream.peek_n(offset);
            let spelling = match &token.kind {
                TokenKind::Expression(expression) => expression.trim(),
                _ => token.lexeme.as_str(),
            };
            let value = parse_spice_value(spelling)
                .map_err(|error| ParseError::InvalidValue(error.to_string()))?;
            stream
                .numeric_literal(spelling, value, params)
                .map_err(|error| ParseError::InvalidValue(error.to_string()))?;
        }
        return expect_u64_literal(stream, line_num, field);
    }
    let value = expect_value(stream, line_num, params)?;
    if !(0.0..(u64::MAX as Value)).contains(&value) || value.fract() != 0.0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "{field} requires an integer from 0 to {}, evaluated to {value}",
                u64::MAX
            ),
        });
    }
    Ok(value as u64)
}

/// Keep exact literal spelling until the target platform's range is checked.
/// A floating-point cast would truncate fractions and saturate large values.
pub(super) fn expect_positive_usize_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    field: &str,
) -> Result<usize, ParseError> {
    let value = expect_u64_value(stream, line_num, params, field)?;
    usize::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!(
                "{field} requires a positive integer representable as usize, found {value}"
            ),
        })
}

pub(super) fn try_value(stream: &mut TokenStream, params: &ParamContext) -> Option<Value> {
    skip_commas(stream);
    try_value_unsigned(stream, params)
}

/// Recombine a `Minus`/`Plus` sign token that the lexer split off from a
/// magnitude written without a leading zero (e.g. `-.14`, `+.5`).
pub(super) fn try_signed_value(stream: &mut TokenStream, params: &ParamContext) -> Option<Value> {
    skip_commas(stream);
    let sign = match &stream.peek().kind {
        TokenKind::Plus => Some(1.0),
        TokenKind::Minus => Some(-1.0),
        _ => None,
    };
    if let Some(sign) = sign
        && (token_is_value_like(&stream.peek_n(1).kind, params)
            || (stream.binding_numeric_values()
                && matches!(&stream.peek_n(1).kind, TokenKind::Ident(name)
                    if params.has_parameter_binding(name)
                        || params.get_global_expression(name).is_some())))
    {
        stream.advance();
        if let Some(magnitude) = try_value_unsigned(stream, params) {
            return Some(sign * magnitude);
        }
    }
    try_value_unsigned(stream, params)
}

fn real_model_value(
    value: crate::ComplexValue,
    line: usize,
    name: &str,
) -> Result<Value, ParseError> {
    crate::netlist::expr::require_real(value).map_err(|error| {
        ParseError::InvalidValue(format!("line {line}: model parameter '{name}': {error}"))
    })
}

/// Preserve complex values until the model field admits them. A failed optional
/// probe must not turn an invalid authored scalar into a bare flag or a default.
fn try_signed_model_value(
    stream: &mut TokenStream,
    params: &ParamContext,
    line: usize,
    name: &str,
) -> Result<Option<Value>, ParseError> {
    skip_commas(stream);
    let (offset, sign) = match stream.peek().kind {
        TokenKind::Plus => (1, 1.0),
        TokenKind::Minus => (1, -1.0),
        _ => (0, 1.0),
    };
    let token = stream.peek_n(offset);
    let value = match &token.kind {
        TokenKind::Number(value) if !token.lexeme.contains(['j', 'J']) => Some((*value).into()),
        TokenKind::Number(_) => stream.evaluate_model_expression(&token.lexeme, params).ok(),
        TokenKind::Expression(expression) => {
            stream.evaluate_model_expression(expression, params).ok()
        }
        TokenKind::Ident(reference) => params.get_complex(reference).or_else(|| {
            if let Some(value) = parse_boolean_literal(reference) {
                Some(value.into())
            } else if let Ok(value) = crate::netlist::lexer::parse_spice_value(reference) {
                if reference.contains(['j', 'J']) {
                    stream.evaluate_model_expression(reference, params).ok()
                } else {
                    Some(value.into())
                }
            } else {
                None
            }
        }),
        _ => None,
    };
    let Some(value) = value else { return Ok(None) };
    let value = real_model_value(value, line, name)?;
    for _ in 0..=offset {
        stream.advance();
    }
    Ok(Some(sign * value))
}

#[inline]
fn token_is_value_like(kind: &TokenKind, params: &ParamContext) -> bool {
    match kind {
        TokenKind::Number(_) | TokenKind::Expression(_) => true,
        TokenKind::Ident(s) => {
            params.get(s).is_some()
                || parse_boolean_literal(s).is_some()
                || crate::netlist::lexer::parse_spice_value(s).is_ok()
        }
        _ => false,
    }
}

pub(super) fn parse_boolean_literal(raw: &str) -> Option<Value> {
    if raw.eq_ignore_ascii_case("true") {
        Some(1.0)
    } else if raw.eq_ignore_ascii_case("false") {
        Some(0.0)
    } else {
        None
    }
}

fn try_value_unsigned(stream: &mut TokenStream, params: &ParamContext) -> Option<Value> {
    if stream.requires_real_values() {
        if stream.has_optional_numeric_failure() {
            return None;
        }
        let candidate = token_is_value_like(&stream.peek().kind, params)
            || (stream.binding_numeric_values()
                && matches!(&stream.peek().kind, TokenKind::Ident(name)
                    if params.has_parameter_binding(name) || params.get_global_expression(name).is_some()));
        if !candidate {
            return None;
        }
        let checkpoint = stream.checkpoint();
        match expect_value(stream, stream.peek().span.line, params) {
            Ok(value) => return Some(value),
            Err(error) => {
                // Absence and invalid authored values are different. Retain
                // the failure for the card owner, without replaying a random
                // expression when another optional slot probes this token.
                stream.remember_optional_numeric_failure(error);
                stream.restore_checkpoint(checkpoint);
                return None;
            }
        }
    }
    match &stream.peek().kind {
        TokenKind::Number(v) => {
            let v = *v;
            stream.advance();
            Some(v)
        }
        TokenKind::Expression(expr) => {
            // A failed optional value is still an authored operand. Leave it
            // for the caller's error/forward-binding path instead of silently
            // treating it as an omitted field.
            let expression = expr.clone();
            let value = stream.numeric_expression(&expression, params).ok()?;
            stream.advance();
            Some(value)
        }
        TokenKind::Ident(s) => {
            if let Some(v) = params.get(s) {
                stream.advance();
                Some(v)
            } else if let Some(v) = parse_boolean_literal(s) {
                stream.advance();
                Some(v)
            } else if let Ok(v) = crate::netlist::lexer::parse_spice_value(s) {
                stream.advance();
                Some(v)
            } else if stream.binding_numeric_values()
                && (params.has_parameter_binding(s) || params.get_global_expression(s).is_some())
            {
                let name = s.clone();
                let value = stream.numeric_expression(&name, params).ok()?;
                stream.advance();
                Some(value)
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) fn take_value_expression_string(
    stream: &mut TokenStream,
    params: &ParamContext,
) -> Option<String> {
    skip_commas(stream);

    // A failed expression probe must leave a sign for the numeric reader.
    let offset = usize::from(matches!(
        stream.peek().kind,
        TokenKind::Plus | TokenKind::Minus
    ));
    match &stream.peek_n(offset).kind {
        TokenKind::Expression(_) => {}
        TokenKind::Ident(name) if params.get(name).is_some() => {}
        _ => return None,
    }

    let sign = match &stream.peek().kind {
        TokenKind::Plus => {
            stream.advance();
            ""
        }
        TokenKind::Minus => {
            stream.advance();
            "-"
        }
        _ => "",
    };

    match &stream.peek().kind {
        TokenKind::Expression(expr) => {
            let expr = expr.clone();
            stream.advance();
            if sign.is_empty() {
                Some(expr)
            } else {
                Some(format!("-({expr})"))
            }
        }
        TokenKind::Ident(name) if params.get(name).is_some() => {
            let ident = name.clone();
            stream.advance();
            if sign.is_empty() {
                Some(ident)
            } else {
                Some(format!("-({ident})"))
            }
        }
        _ => None,
    }
}

/// An instance-parameter value: resolved at parse time, or captured as
/// expression text for per-instance evaluation during flattening.
pub(super) enum DeferrableValue {
    Resolved(Value),
    Deferred(String),
}

/// Take one instance-parameter value. With `defer` set (subcircuit bodies),
/// brace expressions and parameter references are captured as expression
/// text instead of being evaluated against the definition-time scope, whose
/// defaults would otherwise shadow per-instance overrides. Plain numerics
/// resolve immediately in both modes.
pub(super) fn take_deferrable_value(
    stream: &mut TokenStream,
    params: &ParamContext,
    defer: bool,
) -> Option<DeferrableValue> {
    take_deferrable_value_with_direction(stream, params, defer, None)
}

pub(super) fn take_deferrable_value_with_direction(
    stream: &mut TokenStream,
    params: &ParamContext,
    defer: bool,
    mut direction: Option<&mut Result<Derivative, crate::netlist::expr::ExprError>>,
) -> Option<DeferrableValue> {
    if let Some(direction) = direction.as_deref_mut() {
        *direction = Ok(0.0.into());
    }
    skip_commas(stream);
    // Determine the complete expression before evaluating it: an evaluation
    // used only to classify a token would consume and discard a random draw.
    if let Some(value) =
        take_contiguous_instance_expression(stream, params, defer, direction.as_deref_mut())
    {
        return Some(value);
    }
    if !defer
        && (matches!(stream.peek().kind, TokenKind::Expression(_))
            || matches!(stream.peek().kind, TokenKind::Plus | TokenKind::Minus)
                && matches!(stream.peek_n(1).kind, TokenKind::Expression(_)))
    {
        let expression = take_value_expression_string(stream, params)?;
        return Some(
            match stream.evaluate_value_capturing_direction(
                &expression,
                params,
                direction.as_deref_mut(),
            ) {
                Ok(value) => DeferrableValue::Resolved(value),
                Err(_) => {
                    if let Some(direction) = direction {
                        *direction = Err(crate::netlist::expr::ExprError::InvalidArgument(
                            "Parameter derivative is unavailable after behavioral expansion".into(),
                        ));
                    }
                    let prepared = stream
                        .prepare_behavioral_expression(&expression, params)
                        .ok()?;
                    match stream.evaluate_expression(&prepared, params) {
                        Ok(value) => DeferrableValue::Resolved(value),
                        Err(_) => DeferrableValue::Deferred(expression),
                    }
                }
            },
        );
    }
    if defer {
        match &stream.peek().kind {
            TokenKind::Expression(_) => {
                return take_value_expression_string(stream, params).map(DeferrableValue::Deferred);
            }
            TokenKind::Plus | TokenKind::Minus => {
                if let TokenKind::Ident(expression) | TokenKind::Expression(expression) =
                    &stream.peek_n(1).kind
                {
                    let sign = if matches!(stream.peek().kind, TokenKind::Minus) {
                        "-"
                    } else {
                        "+"
                    };
                    let expression = format!("{sign}({expression})");
                    stream.advance();
                    stream.advance();
                    return Some(DeferrableValue::Deferred(expression));
                }
            }
            // Engineering-suffixed numerics ("1u", "2.5k") resolve below;
            // anything non-numeric here is a parameter reference that may
            // be overridden (or only provided) at the instance, so it has
            // to survive to flattening as text.
            TokenKind::Ident(name) if crate::netlist::lexer::parse_spice_value(name).is_err() => {
                let expr = name.clone();
                stream.advance();
                return Some(DeferrableValue::Deferred(expr));
            }
            _ => {}
        }
    }
    let (offset, sign) = match stream.peek().kind {
        TokenKind::Plus => (1, 1.0),
        TokenKind::Minus => (1, -1.0),
        _ => (0, 1.0),
    };
    if let TokenKind::Ident(name) = &stream.peek_n(offset).kind
        && let Some(value) = params.get(name)
    {
        if let Some(direction) = direction {
            *direction = params
                .parameter_direction(name)
                .map(|tangent| tangent.re * sign);
        }
        for _ in 0..=offset {
            stream.advance();
        }
        return Some(DeferrableValue::Resolved(value * sign));
    }
    try_signed_value(stream, params).map(DeferrableValue::Resolved)
}

/// Take an unbraced arithmetic expression from an instance parameter.
///
/// Foundry PDK subcircuits write instance geometry as plain arithmetic over the
/// subcircuit's own parameters — IHP SG13G2's diode subcircuits carry
/// `area=mf*aws pj=mf*pws`, and the same shape appears on MOS `w`/`l` across
/// sky130 and GF180MCU. ngspice evaluates these through numparam without
/// requiring braces, so `{...}` cannot be the only accepted spelling.
///
/// The scan only claims a token run that is genuinely *compound*, reusing the
/// same guards as the `.model` card path. A lone value or a bare parameter
/// reference is left to the caller, which keeps engineering suffixes (`1u`) and
/// deferred single-identifier references on their existing paths.
fn take_contiguous_instance_expression(
    stream: &mut TokenStream,
    params: &ParamContext,
    defer: bool,
    direction: Option<&mut Result<Derivative, crate::netlist::expr::ExprError>>,
) -> Option<DeferrableValue> {
    let first = stream.peek().clone();
    if !model_scalar_expression_token_can_start(&first.kind) {
        return None;
    }

    let mut probe = stream.clone();
    let probed = collect_contiguous_expression(&mut probe)?;
    if !model_scalar_expression_is_compound(&first, &probed) {
        return None;
    }

    let expr = collect_contiguous_expression(stream)?;
    // A signed literal (`ic=-5`) reads as compound but is still just a number;
    // resolving it here keeps it off the deferred path it never used before.
    // This boundary must require complete consumption: the compatibility
    // parser intentionally accepts numeric prefixes, which would turn
    // `pd=2*(length+width)` into the literal `2` and discard the arithmetic.
    if let Ok(value) = crate::netlist::lexer::parse_spice_value_complete(&expr) {
        return Some(DeferrableValue::Resolved(value));
    }
    if defer {
        return Some(DeferrableValue::Deferred(expr));
    }
    Some(
        match stream.evaluate_value_capturing_direction(&expr, params, direction) {
            Ok(value) => DeferrableValue::Resolved(value),
            Err(_) => DeferrableValue::Deferred(expr),
        },
    )
}

pub(super) fn skip_optional_param_name(stream: &mut TokenStream, param_name: &str) {
    if let TokenKind::Ident(s) = &stream.peek().kind
        && s == param_name
        && matches!(stream.peek_n(1).kind, TokenKind::Equals)
    {
        stream.advance();
        stream.consume(&TokenKind::Equals);
    }
}

pub(super) fn skip_commas(stream: &mut TokenStream) {
    while stream.consume(&TokenKind::Comma) {}
}

/// The lexer counts lines from the start of the text it was handed, which
/// for a card or a re-lexed field is line 1; the card's own source line is
/// the one to report.
pub(super) fn lex_to_parse_error(e: LexError, line_num: usize) -> ParseError {
    ParseError::Syntax {
        line: line_num,
        message: e.message(),
    }
}

#[cfg(test)]
mod tests {
    use super::TokenStream;
    use crate::Netlist;
    use crate::netlist::expr::ParamContext;
    use crate::netlist::lexer::{TokenKind, tokenize};

    fn coalesce(line: &str) -> Vec<String> {
        super::coalesce_assignment_fields(super::split_spice_fields(line))
    }

    #[test]
    fn numeric_fields_and_instance_arguments_preserve_complete_expressions() {
        use crate::config::ExpressionDialect;
        use crate::netlist::ParametricValue;
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            let mut context = ParamContext::new();
            context.set_expression_dialect(dialect);
            context.set("p", 3.0);
            for (expression, scalar) in [
                (
                    "2^p",
                    if dialect == ExpressionDialect::Xyce {
                        0.0
                    } else {
                        8.0
                    },
                ),
                ("2**p", 8.0),
                ("5%p", 2.0),
                ("1<p", 1.0),
                ("3==p", 1.0),
                ("0||p", 1.0),
                ("1j", 0.0),
            ] {
                assert_eq!(
                    super::parse_numeric_field_value(expression, &context, 1).unwrap(),
                    scalar
                );
                assert!(matches!(
                    super::parse_parametric_field_value(expression, &context),
                    ParametricValue::Expression(_)
                ));
            }
        }
    }

    /// ngspice reads the Fortran exponent `1d3` as 1000 (inpeval.c); the
    /// unknown `D` suffix used to make it 1, silently. ngspice 46 on this
    /// deck: V(2) = 1000, V(3) = 20, I(V1) = -1 mA.
    #[test]
    fn fortran_d_exponent_values_reach_the_circuit() {
        use crate::netlist::{ElementKind, SourceSpec};
        let netlist = Netlist::parse(
            "d exponent\nV1 1 0 1\nR1 1 0 1d3\nV2 2 0 1d3\nV3 3 0 DC 2d1\nR3 3 0 1k\n.op\n.end\n",
        )
        .unwrap();
        let kind = |name: &str| {
            &netlist
                .elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("{name} parsed"))
                .kind
        };
        assert!(matches!(kind("R1"), ElementKind::Resistor { value, .. } if *value == 1000.0));
        assert!(
            matches!(kind("V2"), ElementKind::VoltageSource(SourceSpec::Dc(v)) if *v == 1000.0)
        );
        assert!(matches!(kind("V3"), ElementKind::VoltageSource(SourceSpec::Dc(v)) if *v == 20.0));
    }

    /// ngspice ignores a unit word after a value's scale suffix whether the
    /// mantissa is an integer or a decimal. The decimal spellings used to
    /// leave the word behind as a stray token (`4.7uFarad` named a model
    /// `ARAD`). ngspice 46 on this deck reads V1 = 2.5 mV, R1 = 2.2k,
    /// I2 = 3.3 uA, R2 = 1.5 Meg and C1 = 4.7 uF.
    #[test]
    fn decimal_values_with_unit_words_reach_the_circuit() {
        use crate::netlist::{ElementKind, SourceSpec};
        let netlist = Netlist::parse(
            "unit words\nV1 1 0 2.5mVolts\nR1 1 0 2.2kohm\nI2 0 2 3.3uAmp\n\
             R2 2 0 1.5MEGohm\nC1 1 0 4.7uFarad\nV3 3 0 SIN(0 1.5Volt 1.5kHz)\n\
             R3 3 0 1k\n.tran 0.1us 1.5msec\n.end\n",
        )
        .unwrap();
        let kind = |name: &str| {
            &netlist
                .elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("{name} parsed"))
                .kind
        };
        let close = |actual: f64, expected: f64| (actual - expected).abs() <= expected * 1.0e-15;
        assert!(
            matches!(kind("V1"), ElementKind::VoltageSource(SourceSpec::Dc(v)) if close(*v, 2.5e-3))
        );
        assert!(matches!(kind("R1"), ElementKind::Resistor { value, .. } if close(*value, 2.2e3)));
        assert!(
            matches!(kind("I2"), ElementKind::CurrentSource(SourceSpec::Dc(v)) if close(*v, 3.3e-6))
        );
        assert!(matches!(kind("R2"), ElementKind::Resistor { value, .. } if close(*value, 1.5e6)));
        assert!(
            matches!(kind("C1"), ElementKind::Capacitor { value, .. } if close(*value, 4.7e-6))
        );
        assert!(matches!(
            kind("V3"),
            ElementKind::VoltageSource(SourceSpec::Sin { amplitude, frequency, .. })
                if close(*amplitude, 1.5) && close(*frequency, 1.5e3)
        ));
    }

    /// ngspice 46 runs audit decks u1.cir and uni/u1-u5: `10µ` and `{5µ}`
    /// are 10 uV and 5 uV, `1kΩ` is 1k, and `nΩ`, `α` and `Vé` are names.
    #[test]
    fn micro_signs_and_non_ascii_names_reach_the_circuit() {
        use crate::netlist::{ElementKind, SourceSpec};
        let netlist = Netlist::parse(
            "unicode\n.param α=2\nV1 1 0 10µ\nV2 2 0 {5µ}\nR1 1 nΩ 1kΩ\nVé nΩ 0 {α}\n\
             R2 2 0 1k\n.op\n.end\n",
        )
        .unwrap();
        let kind = |name: &str| {
            &netlist
                .elements
                .iter()
                .find(|element| element.name == name)
                .unwrap_or_else(|| panic!("{name} parsed"))
                .kind
        };
        let close = |actual: f64, expected: f64| (actual - expected).abs() <= expected * 1.0e-15;
        assert!(
            matches!(kind("V1"), ElementKind::VoltageSource(SourceSpec::Dc(v)) if close(*v, 10.0e-6))
        );
        assert!(
            matches!(kind("V2"), ElementKind::VoltageSource(SourceSpec::Dc(v)) if close(*v, 5.0e-6))
        );
        assert!(matches!(kind("R1"), ElementKind::Resistor { value, .. } if *value == 1.0e3));
        assert!(matches!(kind("Vé"), ElementKind::VoltageSource(SourceSpec::Dc(v)) if *v == 2.0));
        let r1 = netlist
            .elements
            .iter()
            .find(|element| element.name == "R1")
            .unwrap();
        assert_eq!(r1.nodes, ["1", "NΩ"]);
    }

    #[test]
    fn instance_value_expressions_consume_each_authored_random_draw_once() {
        use crate::config::ExpressionDialect;
        use crate::netlist::expr::{StatisticalParamMode, eval_expression};
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for (source, expression) in [
                ("{aunif(2,0.25)}", "aunif(2,0.25)"),
                ("-{aunif(2,0.25)}", "-(aunif(2,0.25))"),
                ("+{aunif(2,0.25)}", "aunif(2,0.25)"),
                ("{aunif(2,0.25)}+1", "(aunif(2,0.25))+1"),
                ("2*aunif(2,0.25)", "2*aunif(2,0.25)"),
                ("{aunif(2,0.25)+aunif(3,0.5)}", "aunif(2,0.25)+aunif(3,0.5)"),
            ] {
                let mut context = ParamContext::new();
                context.set_expression_dialect(dialect);
                context.set_random_seed(841);
                context.set_statistical_mode(StatisticalParamMode::Sample);
                let expected = eval_expression(expression, &context).unwrap();
                let next_draw = context.random().next_uniform();
                context.set_random_seed(841);
                let mut stream =
                    TokenStream::new(tokenize(&format!("{source} NEXT=99\n")).unwrap());
                let parsed = super::take_deferrable_value(&mut stream, &context, false).unwrap();
                let super::DeferrableValue::Resolved(actual) = parsed else {
                    panic!("{source} was not resolved");
                };
                assert_eq!(actual, expected, "{dialect:?}: {source}");
                assert_eq!(
                    context.random().next_uniform(),
                    next_draw,
                    "{dialect:?}: {source}"
                );
                assert_eq!(stream.peek().kind, TokenKind::Ident("NEXT".into()));
            }
        }
    }

    #[test]
    fn instance_values_distinguish_complete_numbers_from_numeric_prefixed_expressions() {
        let mut params = ParamContext::new();
        params.set("X", 4.0);
        let cases = [
            ("2*X", 2.0_f64 * 4.0),
            ("2/X", 2.0 / 4.0),
            ("2+X", 2.0 + 4.0),
            ("2-X", 2.0 - 4.0),
            (".5*X", 0.5 * 4.0),
            ("2u*X", 2.0e-6 * 4.0),
            ("2*(X+1)", 2.0 * (4.0 + 1.0)),
            ("2", 2.0),
            ("-5", -5.0),
            ("1u", 1.0e-6),
        ];

        for (source, expected) in cases {
            let tokens = tokenize(&format!("{source} NEXT=99\n")).expect("tokenize value");
            let mut stream = TokenStream::new(tokens);
            let parsed = super::take_deferrable_value(&mut stream, &params, false)
                .unwrap_or_else(|| panic!("{source} did not parse as an instance value"));
            let super::DeferrableValue::Resolved(actual) = parsed else {
                panic!("{source} unexpectedly remained deferred");
            };
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "instance value {source} was truncated or mis-evaluated as {actual}"
            );
            assert_eq!(
                stream.peek().kind,
                TokenKind::Ident("NEXT".to_string()),
                "instance value {source} consumed the following assignment"
            );
        }
    }

    #[test]
    fn assignment_fields_rejoin_across_every_spacing_of_equals() {
        for line in [
            "xmn1 d g 0 0 nmos_3p3 W = 10u L = 0.28u",
            "xmn1 d g 0 0 nmos_3p3 W= 10u L= 0.28u",
            "xmn1 d g 0 0 nmos_3p3 W =10u L =0.28u",
            "xmn1 d g 0 0 nmos_3p3 W=10u L=0.28u",
        ] {
            assert_eq!(
                coalesce(line),
                vec!["xmn1", "d", "g", "0", "0", "nmos_3p3", "W=10u", "L=0.28u"],
                "{line}"
            );
        }
    }

    /// The node list must survive: a rejoin that swallowed a field would move
    /// the subcircuit name and silently reconnect the instance.
    #[test]
    fn assignment_coalescing_leaves_positional_fields_alone() {
        assert_eq!(coalesce("x1 a b c sub"), vec!["x1", "a", "b", "c", "sub"]);
    }

    /// Braced and quoted values arrive pre-grouped from `split_spice_fields`,
    /// so an `=` inside one is not an assignment separator.
    #[test]
    fn assignment_coalescing_does_not_reach_inside_grouped_values() {
        assert_eq!(
            coalesce("x1 a b sub W = {wn = 2} L = 'lmin'"),
            vec!["x1", "a", "b", "sub", "W={wn = 2}", "L='lmin'"]
        );
    }

    /// A leading `=` has no name to attach to; leave it for the caller to
    /// reject rather than inventing an assignment.
    #[test]
    fn leading_equals_is_left_for_the_caller_to_diagnose() {
        assert_eq!(coalesce("= 5"), vec!["=", "5"]);
    }

    #[test]
    fn an_instance_takes_either_letter_and_every_array_spelling() {
        use crate::netlist::{ElementKind, ParametricValue};
        let netlist = Netlist::parse(
            "array instances
             X1 a 0 dev pa=[4 5 6]
             N2 a 0 dev pa=[4,5,6]
             X3 a 0 dev pa='{4,5,6}' r=2
             .end
",
        )
        .expect("array values parse");
        assert_eq!(netlist.elements.len(), 3);
        for element in &netlist.elements {
            let ElementKind::Subcircuit {
                subckt_name,
                params,
            } = &element.kind
            else {
                panic!("{} is an instance, got {:?}", element.name, element.kind);
            };
            assert!(subckt_name.eq_ignore_ascii_case("dev"), "{subckt_name}");
            assert_eq!(element.nodes, vec!["A", "0"], "{}", element.name);
            let (_, value) = params
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("pa"))
                .expect("pa was parsed");
            let ParametricValue::Array(values) = value else {
                panic!("{}: pa is an array, got {value:?}", element.name);
            };
            assert_eq!(
                values
                    .iter()
                    .map(|value| match value {
                        ParametricValue::Resolved(value) => *value,
                        other => panic!("an element is a number, got {other:?}"),
                    })
                    .collect::<Vec<_>>(),
                [4.0, 5.0, 6.0],
                "{}",
                element.name
            );
        }
    }

    #[test]
    fn an_instance_in_a_subcircuit_finds_a_local_card_of_a_module_only() {
        use crate::netlist::ElementKind;
        let netlist = Netlist::parse(
            "local cards
             .subckt cell x
             .model inner somemodule r=1
             .model res R tc1=0
             X1 x 0 inner
             X2 x 0 res
             .ends
             .end
",
        )
        .expect("local cards parse");
        let cell = netlist
            .subcircuits
            .iter()
            .find(|definition| definition.name.eq_ignore_ascii_case("cell"))
            .expect("the subcircuit was parsed");
        let master = |name: &str| {
            let element = cell
                .only_cards()
                .elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case(name))
                .expect("the instance was parsed");
            let ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
                panic!("{name} is an instance");
            };
            subckt_name.to_ascii_uppercase()
        };
        assert_eq!(master("X1"), "CELL::INNER");
        assert_eq!(master("X2"), "RES");
    }

    #[test]
    fn subcircuit_instance_reads_the_subckt_name_past_spaced_parameters() {
        let netlist = Netlist::parse(
            "spaced instance parameters\n\
             .subckt myamp d g s b\n\
             R1 d s 1k\n\
             .ends\n\
             X1 nd ng 0 0 myamp W = 10u L = 0.28u\n\
             .end\n",
        )
        .expect("spaced instance parameters parse");

        let instance = netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("X1"))
            .expect("X1 was parsed");
        let crate::netlist::ElementKind::Subcircuit {
            subckt_name,
            params,
        } = &instance.kind
        else {
            panic!("X1 is a subcircuit instance, got {:?}", instance.kind);
        };

        assert!(subckt_name.eq_ignore_ascii_case("myamp"), "{subckt_name}");
        assert_eq!(instance.nodes, vec!["ND", "NG", "0", "0"]);
        assert_eq!(params.len(), 2, "{params:?}");
        assert!(
            params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("W"))
        );
        assert!(
            params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("L"))
        );
    }

    #[test]
    fn model_accepts_positional_numeric_parameters_and_bare_flags() {
        let netlist = Netlist::parse(
            "positional model parameters\n\
             .model Q1 NPN BF 20 RB 100 TF .1NS CJC 2PF FLAG\n\
             .end\n",
        )
        .expect("positional model values parse");
        let model = netlist
            .models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case("Q1"))
            .expect("Q1 model was parsed");

        let value = |name: &str| {
            model
                .params
                .iter()
                .find(|(parameter, _)| parameter.eq_ignore_ascii_case(name))
                .map(|(_, value)| *value)
                .unwrap_or_else(|| panic!("missing model parameter {name}"))
        };

        assert_eq!(value("BF"), 20.0);
        assert_eq!(value("RB"), 100.0);
        assert!((value("TF") - 0.1e-9).abs() < 1e-20);
        assert!((value("CJC") - 2e-12).abs() < 1e-20);
        assert_eq!(value("FLAG"), 1.0);
    }
}
