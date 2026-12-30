//! Reading PSpice's `DEV` and `LOT` spreads and `.DISTRIBUTION` cards.

use super::stream::TokenStream;
use super::values::{expect_ident, expect_value, skip_commas, try_value};
use super::{ParamContext, ParametricValue, ParseError, TokenKind};
use crate::Value;
use crate::netlist::model_tolerances::{
    ModelTolerance, ModelToleranceScope, ToleranceDistribution,
};

/// The model types whose cards take PSpice's spreads. A card of another type
/// may have a parameter of its own called `dev` or `lot`, so there only a
/// percent sign or a slash says that a spread is meant.
fn is_spice_model_type(model_type: &str) -> bool {
    const TYPES: [&str; 32] = [
        "R", "RES", "C", "CAP", "L", "IND", "CORE", "D", "NPN", "PNP", "LPNP", "NMOS", "PMOS",
        "VDMOS", "NJF", "PJF", "NMF", "PMF", "GASFET", "NHFET", "PHFET", "NIGBT", "PIGBT", "SW",
        "CSW", "VSWITCH", "ISWITCH", "SWITCH", "TRN", "LTRA", "URC", "NSOI",
    ];
    TYPES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(model_type))
        || crate::netlist::is_functional_part_type(model_type)
}

/// The spread the token at the front of `stream` starts, when the parameter
/// before it can carry one.
pub(super) fn tolerance_keyword(
    stream: &TokenStream,
    model_type: Option<&str>,
) -> Option<ModelToleranceScope> {
    let TokenKind::Ident(word) = &stream.peek().kind else {
        return None;
    };
    let scope = match word.as_str() {
        word if word.eq_ignore_ascii_case("DEV") => ModelToleranceScope::Device,
        word if word.eq_ignore_ascii_case("LOT") => ModelToleranceScope::Lot,
        _ => return None,
    };
    let percent_follows = || {
        (1..=4)
            .map(|offset| &stream.peek_n(offset).kind)
            .take_while(|kind| !matches!(kind, TokenKind::Newline | TokenKind::Eof))
            .any(is_percent)
    };
    (matches!(stream.peek_n(1).kind, TokenKind::Slash)
        || model_type.is_none_or(is_spice_model_type)
        || percent_follows())
    .then_some(scope)
}

fn is_percent(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Ident(word) if word == "%")
}

/// Whether `model_type` is a timing model of PSpice's digital devices, whose
/// delays no spread varies.
fn is_digital_timing_type(model_type: &str) -> bool {
    [
        "UGATE", "UTGATE", "UEFF", "UGFF", "UDLY", "UWDTH", "USUHD", "UPLD", "UROM", "URAM",
        "UADC", "UDAC", "UIO", "DINPUT", "DOUTPUT",
    ]
    .iter()
    .any(|digital| digital.eq_ignore_ascii_case(model_type))
}

/// The parameter a spread is written after.
pub(super) struct SpreadParameter<'a> {
    pub(super) model_type: Option<&'a str>,
    pub(super) card: &'a str,
    pub(super) parameter: &'a str,
}

/// Read `DEV[/generator][/distribution] [=] value[%]` for a parameter of a
/// model card. The stream stands on the keyword.
pub(super) fn parse_model_tolerance(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_expressions: bool,
    scope: ModelToleranceScope,
    SpreadParameter {
        model_type,
        card,
        parameter,
    }: SpreadParameter<'_>,
) -> Result<ModelTolerance, ParseError> {
    let refuse = |reason: String| ParseError::Syntax {
        line: line_num,
        message: format!(
            "The {} spread of {parameter} in model {card} {reason}",
            scope.keyword()
        ),
    };
    if let Some(model_type) = model_type.filter(|name| is_digital_timing_type(name)) {
        return Err(refuse(format!(
            "cannot be drawn: RSpice does not vary the timing models of digital devices, and \
             this one is of type {model_type}"
        )));
    }
    stream.advance();
    let mut generator = None;
    let mut distribution = None;
    while stream.consume(&TokenKind::Slash) {
        match &stream.peek().kind {
            TokenKind::Number(number) if generator.is_none() && distribution.is_none() => {
                let number = *number;
                if number.fract() != 0.0 || !(0.0..=9.0).contains(&number) {
                    return Err(refuse(format!(
                        "names the generator {number}; the generators are numbered 0 to 9"
                    )));
                }
                generator = Some(number as u8);
                stream.advance();
            }
            TokenKind::Ident(name) if distribution.is_none() => {
                distribution = Some(name.to_ascii_uppercase());
                stream.advance();
            }
            other => {
                return Err(refuse(format!(
                    "has {other} after the slash, where a generator from 0 to 9 or the name of \
                     a distribution belongs"
                )));
            }
        }
    }
    stream.consume(&TokenKind::Equals);
    let value = match &stream.peek().kind {
        TokenKind::Expression(expression) => {
            let expression = expression.clone();
            stream.advance();
            match crate::netlist::expr::eval_expression(&expression, params) {
                Ok(value) if !defer_expressions => ParametricValue::Resolved(value),
                _ => ParametricValue::Expression(expression),
            }
        }
        _ => ParametricValue::Resolved(
            try_value(stream, params)
                .ok_or_else(|| refuse(format!("has no value before {}", stream.peek().kind)))?,
        ),
    };
    if let ParametricValue::Resolved(value) = value {
        check_tolerance_value(value).map_err(refuse)?;
    }
    let percent = is_percent(&stream.peek().kind);
    if percent {
        stream.advance();
    }
    Ok(ModelTolerance {
        card: card.to_owned(),
        parameter: parameter.to_ascii_uppercase(),
        scope,
        generator,
        distribution,
        value,
        percent,
    })
}

/// Why `value` is no spread, to follow the words that name the spread.
pub(super) fn check_tolerance_value(value: Value) -> Result<(), String> {
    if value.is_finite() && value >= 0.0 {
        Ok(())
    } else {
        Err(format!("is {value}, which is not a size a spread can have"))
    }
}

/// Read `.DISTRIBUTION name (deviation, probability) ...`.
pub(super) fn parse_distribution_command(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<ToleranceDistribution, ParseError> {
    let syntax = |message: String| ParseError::Syntax {
        line: line_num,
        message,
    };
    let name = expect_ident(stream, line_num)?;
    if ["UNIFORM", "GAUSS"]
        .iter()
        .any(|built_in| built_in.eq_ignore_ascii_case(&name))
    {
        return Err(syntax(format!(
            ".DISTRIBUTION cannot define {name} again, which is a built-in distribution"
        )));
    }
    let mut points = Vec::new();
    while !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        let opened = stream.consume(&TokenKind::LParen);
        let deviation = expect_value(stream, line_num, params)?;
        skip_commas(stream);
        let probability = expect_value(stream, line_num, params)?;
        if opened && !stream.consume(&TokenKind::RParen) {
            return Err(syntax(format!(
                "Distribution {name} needs a ')' after the point ({deviation}, {probability})"
            )));
        }
        points.push((deviation, probability));
        skip_commas(stream);
    }
    ToleranceDistribution::new(&name, points).map_err(syntax)
}

/// Give each spread written as an expression its number in `scope`.
pub(in crate::netlist) fn resolve_tolerance_values(
    tolerances: &mut [ModelTolerance],
    scope: &ParamContext,
) -> Result<(), ParseError> {
    for tolerance in tolerances {
        let ParametricValue::Expression(expression) = &tolerance.value else {
            continue;
        };
        let refuse = |reason: String| {
            ParseError::InvalidValue(format!(
                "The {} spread of {} in model {} {reason}",
                tolerance.scope.keyword(),
                tolerance.parameter,
                crate::netlist::name_without_branches(&tolerance.card)
            ))
        };
        let value = crate::netlist::expr::eval_expression(expression, scope)
            .map_err(|error| refuse(format!("cannot be read: {error}")))?;
        check_tolerance_value(value).map_err(refuse)?;
        tolerance.value = ParametricValue::Resolved(value);
    }
    Ok(())
}
