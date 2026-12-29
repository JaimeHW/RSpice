//! Device and subcircuit element parsers.

use super::pspice_hdl;
use super::*;
use crate::netlist::expr::ExprError;
use crate::netlist::lexer::Token;
use crate::netlist::{
    ElectronicLoadMode, ElementProvenance, FreqTableUnits, GeneratedPassiveHelperRole,
    PassiveScaleDirections, PspiceHdlDevice, XspicePort,
};

/// Reads `Rname node node value` straight from its fields when the value is
/// a literal and nothing follows it, the form every resistor of a generated
/// or extracted deck takes. Any other spelling returns `None` for
/// [`parse_resistor`] to read through the token stream.
pub(super) fn parse_literal_resistor(
    line: &str,
    params: &ParamContext,
    line_num: usize,
    diagnostics: &mut Vec<ParseDiagnostic>,
) -> Option<Element> {
    use crate::netlist::lexer::{is_xyce_device_name, single_token};

    if !line.starts_with(['R', 'r']) {
        return None;
    }
    let mut fields = line.split([' ', '\t']).filter(|field| !field.is_empty());
    let (name, node_pos, node_neg, value) = (
        fields.next()?,
        fields.next()?,
        fields.next()?,
        fields.next()?,
    );
    let is_plain = |field: &str| {
        field
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    };
    if fields.next().is_some() || ![name, node_pos, node_neg, value].into_iter().all(is_plain) {
        return None;
    }
    let TokenKind::Ident(name) = single_token(name)? else {
        return None;
    };
    if !is_xyce_device_name(&name) {
        return None;
    }
    let node = |field: &str| match single_token(field)? {
        TokenKind::Ident(node) => Some(node),
        TokenKind::Number(_) if field.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(field.to_string())
        }
        _ => None,
    };
    let nodes = vec![node(node_pos)?, node(node_neg)?];
    let spelling = value;
    let value = match single_token(value)? {
        TokenKind::Number(value) => value,
        TokenKind::Ident(value) if params.get(&value).is_none() => {
            parse_spice_value(&value).ok()?
        }
        _ => return None,
    };
    if let Some(note) = literal_warnings::warning(spelling, Some(value), line_num) {
        diagnostics.push(note);
    }
    Some(Element {
        name,
        kind: ElementKind::Resistor {
            value,
            value_expr: None,
            model: None,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    })
}

/// Reads `Dname node node model` straight from its fields when nothing
/// follows the model, the form every diode of a generated deck takes. Any
/// other spelling returns `None` for [`parse_diode`] to read through the
/// token stream.
pub(super) fn parse_literal_diode(line: &str) -> Option<Element> {
    use crate::netlist::lexer::{is_xyce_device_name, single_token};

    if !line.starts_with(['D', 'd']) {
        return None;
    }
    let mut fields = line.split([' ', '\t']).filter(|field| !field.is_empty());
    let (name, anode, cathode, model) = (
        fields.next()?,
        fields.next()?,
        fields.next()?,
        fields.next()?,
    );
    let is_plain = |field: &str| {
        field
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    };
    if fields.next().is_some() || ![name, anode, cathode, model].into_iter().all(is_plain) {
        return None;
    }
    let TokenKind::Ident(name) = single_token(name)? else {
        return None;
    };
    if !is_xyce_device_name(&name) {
        return None;
    }
    let node = |field: &str| match single_token(field)? {
        TokenKind::Ident(node) => Some(node),
        TokenKind::Number(_) if field.bytes().all(|byte| byte.is_ascii_digit()) => {
            Some(field.to_string())
        }
        _ => None,
    };
    let nodes = vec![node(anode)?, node(cathode)?];
    let TokenKind::Ident(model) = single_token(model)? else {
        return None;
    };
    Some(Element {
        name,
        kind: ElementKind::Diode {
            model,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    })
}

pub(super) fn parse_resistor(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    diagnostics: &mut Vec<ParseDiagnostic>,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;

    // Skip optional parameter names (R=)
    let assigned = matches!(&stream.peek().kind, TokenKind::Ident(key) if key == "R")
        && matches!(stream.peek_n(1).kind, TokenKind::Equals);
    skip_optional_param_name(stream, "R");

    let capture_direction = parameter_direction.is_some();
    let mut direction = capture_direction.then(|| Ok(Derivative::from(0.0)));
    let mut scales = PassiveScaleDirections::constant();
    let mut value: Option<Value> = None;
    let mut value_expr: Option<String> = assigned
        .then(|| take_unbraced_value_expression(stream))
        .flatten();
    let mut model: Option<String> = None;
    let mut instance_params: Vec<(String, Value)> = Vec::new();
    let mut deferred_params: Vec<(String, String)> = Vec::new();
    let mut tc_vector_given = [false; 2];

    skip_commas(stream);

    // First token after nodes can be:
    // 1) Explicit value (numeric/expression/param ref)
    // 2) Model name
    // 3) First named parameter (e.g. R=, VALUE=, MODEL=, L=, W=...)
    if value_expr.is_none()
        && let Some(expr) = take_unbraced_arithmetic(stream, params, |_| false)
    {
        value_expr = Some(expr);
    } else if !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        match &stream.peek().kind {
            TokenKind::Number(_) => {
                value = Some(expect_value_capturing_direction(
                    stream,
                    line_num,
                    params,
                    direction.as_mut(),
                )?);
                consume_passive_unit_word(stream, PASSIVE_RESISTOR_UNITS);
            }
            TokenKind::Expression(_) => {
                stream.note_literal(line_num, None);
                if let Some(expr) = take_value_expression_string(stream, params) {
                    if !defer_simple_param_refs && let Some(resolved) = params.get(&expr) {
                        value = Some(resolved);
                        if let Some(direction) = &mut direction {
                            *direction = params
                                .parameter_direction(&expr)
                                .map(|direction| direction.re);
                        }
                    } else {
                        value_expr = Some(expr);
                    }
                }
            }
            TokenKind::Plus | TokenKind::Minus => {
                if defer_simple_param_refs && let TokenKind::Ident(ident) = &stream.peek_n(1).kind {
                    let sign = if matches!(stream.peek().kind, TokenKind::Minus) {
                        "-"
                    } else {
                        "+"
                    };
                    value_expr = Some(format!("{sign}({ident})"));
                    stream.advance();
                    stream.advance();
                } else if matches!(stream.peek_n(1).kind, TokenKind::Expression(_)) {
                    if let Some(expr) = take_value_expression_string(stream, params) {
                        if !defer_simple_param_refs && let Some(resolved) = params.get(&expr) {
                            value = Some(resolved);
                            if let Some(direction) = &mut direction {
                                *direction = params
                                    .parameter_direction(&expr)
                                    .map(|direction| direction.re);
                            }
                        } else {
                            value_expr = Some(expr);
                        }
                    }
                } else {
                    value = Some(expect_value_capturing_direction(
                        stream,
                        line_num,
                        params,
                        direction.as_mut(),
                    )?);
                }
            }
            TokenKind::Ident(s) => {
                let ident = s.clone();
                // A word before `=` starts an assignment, whatever a
                // parameter of the same name holds: IHP's
                // `R1 1 2 R=r*res_rpara TC1=TC1 TC2=TC2`.
                if matches!(stream.peek_n(1).kind, TokenKind::Equals) {
                } else if params.get(&ident).is_some() {
                    stream.advance();
                    if defer_simple_param_refs {
                        value_expr = Some(ident);
                    } else {
                        value = params.get(&ident);
                        if let Some(direction) = &mut direction {
                            *direction = params
                                .parameter_direction(&ident)
                                .map(|direction| direction.re);
                        }
                    }
                } else if let Ok(v) = crate::netlist::lexer::parse_spice_value(&ident) {
                    stream.note_literal(line_num, Some(v));
                    stream.advance();
                    value = Some(v);
                } else {
                    model = Some(ident);
                    stream.advance();
                }
            }
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "Expected resistor value, model name, or parameter assignment, found {:?}",
                        stream.peek().kind
                    ),
                });
            }
        }
    }

    // Retain the accepted primary assignment. Model and optional fields still
    // exclude the element from qualification below.
    skip_commas(stream);
    // Parse remaining instance parameters.
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        match &stream.peek().kind {
            TokenKind::Ident(name) => {
                let raw_name = name.clone();
                let name_upper = raw_name.to_ascii_uppercase();
                stream.advance();
                let has_equals = stream.consume(&TokenKind::Equals);

                if name_upper == "TC" {
                    let first = take_passive_tc_component(stream, params, defer_simple_param_refs)
                        .ok_or_else(|| ParseError::Syntax {
                            line: line_num,
                            message:
                                "Expected first temperature coefficient in resistor parameter 'TC'"
                                    .to_string(),
                        })?;
                    parse_passive_tc_assignment(
                        stream,
                        line_num,
                        PassiveAssignmentContext {
                            params,
                            element_label: "resistor",
                            defer_simple_param_refs,
                            polynomial_tc: params.expression_dialect()
                                != crate::config::ExpressionDialect::Xyce,
                        },
                        first,
                        ElementParamSink {
                            instance_params: &mut instance_params,
                            deferred_params: &mut deferred_params,
                        },
                        &mut tc_vector_given,
                    )?;
                    continue;
                }

                if has_equals {
                    if name_upper == "MODEL" {
                        let model_name = expect_model_name(stream, line_num)?;
                        model = Some(model_name);
                        continue;
                    }
                    if skip_part_annotation(stream, line_num, &name_upper)? {
                        continue;
                    }

                    if (name_upper == "R" || name_upper == "VALUE")
                        && let Some(expr) = take_unbraced_value_expression(stream)
                    {
                        value_expr = Some(expr);
                        value = None;
                        continue;
                    }
                    if (name_upper == "R" || name_upper == "VALUE")
                        && let Some(expr) = take_value_expression_string(stream, params)
                    {
                        if !defer_simple_param_refs && let Some(resolved) = params.get(&expr) {
                            value = Some(resolved);
                            value_expr = None;
                            direction = capture_direction.then(|| {
                                params
                                    .parameter_direction(&expr)
                                    .map(|direction| direction.re)
                            });
                        } else {
                            value_expr = Some(expr);
                            value = None;
                        }
                        continue;
                    }

                    let primary = matches!(name_upper.as_str(), "R" | "VALUE");
                    let scale = scales.field(&name_upper);
                    let mut assigned_direction = Ok(Derivative::from(0.0));
                    let parsed = take_deferrable_value_with_direction(
                        stream,
                        params,
                        defer_simple_param_refs,
                        (capture_direction && (primary || scale.is_some()))
                            .then_some(&mut assigned_direction),
                    )
                    .ok_or_else(|| ParseError::Syntax {
                        line: line_num,
                        message: format!("Expected value for resistor parameter '{raw_name}'"),
                    })?;
                    if primary {
                        direction = capture_direction.then_some(assigned_direction);
                    } else if let Some(field) = scale {
                        *field = assigned_direction.ok();
                    }
                    match parsed {
                        DeferrableValue::Resolved(param_value) => {
                            if name_upper == "R" || name_upper == "VALUE" {
                                value = Some(param_value);
                                value_expr = None;
                                continue;
                            }
                            if matches!(name_upper.as_str(), "TC1" | "TC2") {
                                upsert_passive_scalar_tc(
                                    ElementParamSink {
                                        instance_params: &mut instance_params,
                                        deferred_params: &mut deferred_params,
                                    },
                                    &tc_vector_given,
                                    &name_upper,
                                    DeferrableValue::Resolved(param_value),
                                );
                            } else {
                                upsert_instance_param(
                                    ElementParamSink {
                                        instance_params: &mut instance_params,
                                        deferred_params: &mut deferred_params,
                                    },
                                    &name_upper,
                                    DeferrableValue::Resolved(param_value),
                                );
                            }
                        }
                        DeferrableValue::Deferred(expr) => {
                            if name_upper == "R" || name_upper == "VALUE" {
                                value_expr = Some(expr);
                                value = None;
                            } else if matches!(name_upper.as_str(), "TC1" | "TC2") {
                                upsert_passive_scalar_tc(
                                    ElementParamSink {
                                        instance_params: &mut instance_params,
                                        deferred_params: &mut deferred_params,
                                    },
                                    &tc_vector_given,
                                    &name_upper,
                                    DeferrableValue::Deferred(expr),
                                );
                            } else {
                                upsert_instance_param(
                                    ElementParamSink {
                                        instance_params: &mut instance_params,
                                        deferred_params: &mut deferred_params,
                                    },
                                    &name_upper,
                                    DeferrableValue::Deferred(expr),
                                );
                            }
                        }
                    }
                } else if name_upper == "NOISELESS" {
                    instance_params.push(noiseless_flag());
                } else if name_upper == "SHORTED" {
                    // QSPICE reads this schematic flag and solves the resistor as written.
                } else if model.is_none() {
                    // Bare identifier after the optional value is the resistor
                    // model name. This covers both model-only instances and
                    // SPICE-compatible value-plus-model form.
                    model = Some(raw_name);
                } else if let Ok(param_value) = crate::netlist::lexer::parse_spice_value(&raw_name)
                {
                    value = Some(param_value);
                    value_expr = None;
                    direction = capture_direction.then(|| Ok(0.0.into()));
                    continue;
                } else {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "Unexpected trailing token in resistor specification: {raw_name}"
                        ),
                    });
                }
            }
            TokenKind::Number(_) => {
                // Allow trailing unnamed numeric value as explicit resistance override.
                value = Some(expect_value_capturing_direction(
                    stream,
                    line_num,
                    params,
                    direction.as_mut(),
                )?);
                value_expr = None;
                direction = capture_direction.then(|| Ok(0.0.into()));
                consume_passive_unit_word(stream, PASSIVE_RESISTOR_UNITS);
            }
            TokenKind::Expression(_) | TokenKind::Plus | TokenKind::Minus => {
                if let Some(expr) = take_value_expression_string(stream, params) {
                    if !defer_simple_param_refs && let Some(resolved) = params.get(&expr) {
                        value = Some(resolved);
                        value_expr = None;
                        direction = capture_direction.then(|| {
                            params
                                .parameter_direction(&expr)
                                .map(|direction| direction.re)
                        });
                    } else {
                        value_expr = Some(expr);
                        value = None;
                    }
                } else {
                    direction = capture_direction.then(|| Ok(0.0.into()));
                    value = Some(expect_value_capturing_direction(
                        stream,
                        line_num,
                        params,
                        direction.as_mut(),
                    )?);
                    value_expr = None;
                }
            }
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "Unexpected trailing token in resistor specification: {}",
                        stream.peek().kind
                    ),
                });
            }
        }
    }

    let missing_value = value.is_none() && value_expr.is_none();
    if missing_value {
        if model.is_none() {
            diagnostics.push(ParseDiagnostic::warning(
                line_num,
                "xyce_resistor_missing_value",
                format!("Resistor '{name}' has no value; it is taken as 1 kΩ"),
            ));
        } else {
            diagnostics.push(ParseDiagnostic::warning(
                line_num,
                "xyce_resistor_model_missing_value",
                format!(
                    "Resistor '{name}' has no value; unless its model gives one, it is taken as 1 kΩ"
                ),
            ));
        }
        value = Some(0.0);
        if !instance_params.iter().any(|(param, _)| {
            param.eq_ignore_ascii_case(crate::netlist::XYCE_DEFAULT_RESISTOR_VALUE_MARKER)
        }) {
            instance_params.push((
                crate::netlist::XYCE_DEFAULT_RESISTOR_VALUE_MARKER.to_string(),
                1.0,
            ));
        }
    }

    if !defer_simple_param_refs
        && model.is_none()
        && deferred_params.is_empty()
        && let Some(capture) = parameter_direction
    {
        if value_expr.is_some()
            && !instance_params.is_empty()
            && PassiveScaleDirections::supports(&instance_params)
        {
            capture.elements.insert(
                name.clone(),
                ElementParameterDirection::PendingResistance(scales),
            );
        } else if value_expr.is_none()
            && let (Some(direction), Some(value)) = (direction, value)
            && let Some(field) = scales.apply(
                &instance_params,
                false,
                value,
                direction.map_err(|error| ParseError::InvalidValue(error.to_string()))?,
            )
        {
            capture.elements.insert(name.clone(), field);
        }
    }
    let mut nodes = vec![node_pos, node_neg];
    expand_passive_parasitics(
        elements,
        &name,
        &mut nodes,
        ElementParamSink {
            instance_params: &mut instance_params,
            deferred_params: &mut deferred_params,
        },
        params.source_profile,
        line_num,
        diagnostics,
    );
    elements.push(Element {
        name,
        kind: ElementKind::Resistor {
            value: value.unwrap_or(Value::NAN),
            value_expr,
            model,
            instance_params,
            deferred_params,
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

const PASSIVE_RESISTOR_UNITS: &[&str] = &["OHM", "OHMS"];
const PASSIVE_CAPACITOR_UNITS: &[&str] = &["F", "FARAD", "FARADS"];
const PASSIVE_INDUCTOR_UNITS: &[&str] = &["H", "HENRY", "HENRIES"];

fn consume_passive_unit_word(stream: &mut TokenStream, allowed_units: &[&str]) {
    let TokenKind::Ident(unit) = &stream.peek().kind else {
        return;
    };
    if allowed_units
        .iter()
        .any(|allowed| unit.eq_ignore_ascii_case(allowed))
    {
        stream.advance();
    }
}

/// Shared value/model/parameter tail for capacitors and inductors.
///
/// Accepts the same instance grammar SPICE dialects use for passives:
/// an optional leading value (`1u`, `{expr}`, a parameter reference), an
/// optional bare model name, and named `PARAM=value` assignments. `IC` and
/// `MODEL` are extracted specially; every other assignment is preserved as
/// an instance parameter for build-time resolution (M/SCALE/TC1/TC2/W/L...).
/// Where an element parser accumulates the parameters it reads: the ones with
/// a resolved value now, and the ones whose expression is deferred until the
/// parameter scope is complete. The two vectors are written in lockstep, so
/// they travel together.
struct ElementParamSink<'a> {
    instance_params: &'a mut Vec<(String, Value)>,
    deferred_params: &'a mut Vec<(String, String)>,
}

/// The scope one passive element's trailing assignments are read against.
#[derive(Clone, Copy)]
struct PassiveAssignmentContext<'a> {
    params: &'a ParamContext,
    element_label: &'a str,
    defer_simple_param_refs: bool,
    /// LTspice's resistor `tc`: a polynomial of any length whose
    /// coefficients may be separated by blanks.
    polynomial_tc: bool,
}

/// The three model names a PSpice `U` compound gate names: the terminal model,
/// the output model, and the constant field the format requires but ignores.
#[derive(Clone, Copy)]
struct PspiceUGateModels<'a> {
    term_model: &'a str,
    output_model: &'a str,
    ignored_constant: &'a str,
}

struct PassiveTail {
    scales: PassiveScaleDirections,
    direction: Option<Result<Derivative, crate::netlist::expr::ExprError>>,
    value: Option<Value>,
    value_expr: Option<String>,
    model: Option<String>,
    ic: Option<Value>,
    instance_params: Vec<(String, Value)>,
    deferred_params: Vec<(String, String)>,
}

/// Store one scalar instance parameter. Resolved and deferred forms share a
/// single namespace so replacing an assignment cannot leave stale state in
/// the other representation.
fn upsert_instance_param(
    sink: ElementParamSink<'_>,
    name: impl Into<String>,
    value: DeferrableValue,
) {
    let mut name = name.into();
    if name.eq_ignore_ascii_case("MULT") {
        name.clear();
        name.push('M');
    }
    let ElementParamSink {
        instance_params,
        deferred_params,
    } = sink;
    instance_params.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
    deferred_params.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
    match value {
        DeferrableValue::Resolved(value) => instance_params.push((name, value)),
        DeferrableValue::Deferred(expression) => deferred_params.push((name, expression)),
    }
}

fn take_passive_tc_component(
    stream: &mut TokenStream,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Option<DeferrableValue> {
    if matches!(
        stream.peek().kind,
        TokenKind::Comma | TokenKind::Equals | TokenKind::Newline | TokenKind::Eof
    ) {
        return None;
    }
    take_deferrable_value(stream, params, defer_simple_param_refs)
}

fn passive_tc_assignment_ended(stream: &TokenStream) -> bool {
    matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof)
        || matches!(
            (&stream.peek().kind, &stream.peek_n(1).kind),
            (TokenKind::Ident(_), TokenKind::Equals)
        )
}

fn upsert_passive_scalar_tc(
    sink: ElementParamSink<'_>,
    vector_given: &[bool; 2],
    name: &str,
    value: DeferrableValue,
) {
    let index = usize::from(name.eq_ignore_ascii_case("TC2"));
    if !vector_given[index] {
        upsert_instance_param(sink, name, value);
    }
}

/// Canonicalize Xyce's passive `TC=a[,b]` vector spelling to the same
/// `TC1`/`TC2` parameter namespace used by the scalar spelling.
///
/// Xyce declares TC as a vector with at most two components for R/C/L
/// instances: one component assigns TC1, while two assign TC1 and TC2.  A
/// third component and a dangling comma are syntax errors.  Canonicalizing at
/// parse time keeps model resolution, stepping, sensitivity, and flattening on
/// one representation. Xyce stores scalar TC1/TC2 in fixed metadata slots and
/// appends vector components, so a supplied vector component dominates scalar
/// assignments for that component regardless of textual order; repeated
/// vectors remain component-wise last-wins.
fn parse_passive_tc_assignment(
    stream: &mut TokenStream,
    line_num: usize,
    context: PassiveAssignmentContext<'_>,
    first: DeferrableValue,
    sink: ElementParamSink<'_>,
    vector_given: &mut [bool; 2],
) -> Result<(), ParseError> {
    let ElementParamSink {
        instance_params,
        deferred_params,
    } = sink;
    let PassiveAssignmentContext {
        params,
        element_label,
        defer_simple_param_refs,
        polynomial_tc,
    } = context;
    if polynomial_tc {
        return parse_polynomial_tc(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            first,
            ElementParamSink {
                instance_params,
                deferred_params,
            },
            vector_given,
        );
    }
    let second = if !stream.consume(&TokenKind::Comma) {
        if passive_tc_assignment_ended(stream) {
            None
        } else {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "Unexpected token after {element_label} parameter 'TC'; separate a second coefficient with a comma"
                ),
            });
        }
    } else {
        let second = take_passive_tc_component(stream, params, defer_simple_param_refs)
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: format!(
                    "Expected second temperature coefficient in {element_label} parameter 'TC'"
                ),
            })?;
        if stream.consume(&TokenKind::Comma) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "{element_label} parameter 'TC' accepts at most two temperature coefficients"
                ),
            });
        }
        if !passive_tc_assignment_ended(stream) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Unexpected token after {element_label} parameter 'TC'"),
            });
        }
        Some(second)
    };

    upsert_instance_param(
        ElementParamSink {
            instance_params,
            deferred_params,
        },
        "TC1",
        first,
    );
    vector_given[0] = true;
    if let Some(second) = second {
        upsert_instance_param(
            ElementParamSink {
                instance_params,
                deferred_params,
            },
            "TC2",
            second,
        );
        vector_given[1] = true;
    }
    Ok(())
}

/// LTspice's resistor `tc=tc1[,] tc2[,] tc3 ...`: R = R0·(1 + tc1·dT +
/// tc2·dT² + tc3·dT³ + ...). Coefficients run until the card ends or a name
/// follows, and the k-th one is `TCk`.
fn parse_polynomial_tc(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    first: DeferrableValue,
    sink: ElementParamSink<'_>,
    vector_given: &mut [bool; 2],
) -> Result<(), ParseError> {
    let ElementParamSink {
        instance_params,
        deferred_params,
    } = sink;
    let mut coefficients = vec![first];
    loop {
        let separated = stream.consume(&TokenKind::Comma);
        // A number with a scale suffix (`2u`) lexes as a name.
        let is_number = |kind: &TokenKind| match kind {
            TokenKind::Number(_) | TokenKind::Expression(_) => true,
            TokenKind::Ident(name) => crate::netlist::lexer::parse_spice_value(name).is_ok(),
            _ => false,
        };
        let starts_value = match &stream.peek().kind {
            TokenKind::Minus | TokenKind::Plus => is_number(&stream.peek_n(1).kind),
            TokenKind::Ident(_) if separated => !matches!(stream.peek_n(1).kind, TokenKind::Equals),
            kind => is_number(kind),
        };
        if !starts_value {
            if separated {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message:
                        "Expected a temperature coefficient after ',' in resistor parameter 'TC'"
                            .to_string(),
                });
            }
            break;
        }
        let coefficient = take_passive_tc_component(stream, params, defer_simple_param_refs)
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: "Expected a temperature coefficient in resistor parameter 'TC'"
                    .to_string(),
            })?;
        coefficients.push(coefficient);
    }
    for (index, coefficient) in coefficients.into_iter().enumerate() {
        upsert_instance_param(
            ElementParamSink {
                instance_params,
                deferred_params,
            },
            format!("TC{}", index + 1),
            coefficient,
        );
        if let Some(given) = vector_given.get_mut(index) {
            *given = true;
        }
    }
    Ok(())
}

/// Remove one instance parameter by name, returning its value.
fn extract_instance_param(params: &mut Vec<(String, Value)>, key: &str) -> Option<Value> {
    let idx = params
        .iter()
        .position(|(name, _)| name.eq_ignore_ascii_case(key))?;
    Some(params.remove(idx).1)
}

/// LTspice's `noiseless` instance flag: the element, and any resistor its
/// parasitics bring, adds no noise (`noisy=0`).
fn noiseless_flag() -> (String, Value) {
    ("NOISY".to_owned(), 0.0)
}

/// Keep invalid values for the same check as expressions resolved at
/// flattening. A literal zero needs no extra element or internal node.
fn take_parasitic(params: &mut ElementParamSink<'_>, key: &str) -> Option<(Value, Option<String>)> {
    if let Some(value) = extract_instance_param(params.instance_params, key) {
        return (value != 0.0).then_some((value, None));
    }
    let index = params
        .deferred_params
        .iter()
        .position(|(name, _)| name.eq_ignore_ascii_case(key))?;
    Some((Value::NAN, Some(params.deferred_params.remove(index).1)))
}

/// LTspice-style passive parasitics: peel explicit `Rser`/`Rpar`/`Cpar`/`Lser`
/// instance parameters off an R/L/C and synthesize them as real elements
/// (`Rser` inserts an internal series node `NAME#SER`). Only *explicit*
/// parameters expand — LTspice's implicit defaults are never imposed on
/// a deck that didn't ask for them. A value written as an expression inside
/// a subcircuit stays one on the synthesized element.
fn expand_passive_parasitics(
    elements: &mut Vec<Element>,
    name: &str,
    nodes: &mut [String],
    mut params: ElementParamSink<'_>,
    profile: Option<crate::netlist::SourceSimulator>,
    line: usize,
    diagnostics: &mut Vec<ParseDiagnostic>,
) {
    if params.instance_params.is_empty() && params.deferred_params.is_empty() {
        return;
    }
    let tag = name.to_ascii_uppercase();
    let qspice = profile == Some(crate::netlist::SourceSimulator::Qspice);
    if qspice {
        // QSPICE warns and skips these instance parameters. Drop deferred
        // expressions here too, before a subcircuit can resolve them.
        let unsupported: &[&str] = if tag.starts_with('R') {
            &["RSER", "RPAR", "CPAR", "LSER"]
        } else if tag.starts_with('C') {
            &["CPAR"]
        } else {
            &["LSER"]
        };
        let mut keep = |key: &str| {
            if !unsupported
                .iter()
                .any(|word| key.eq_ignore_ascii_case(word))
            {
                return true;
            }
            diagnostics.push(ParseDiagnostic::warning(
                line,
                "qspice_ignored_parasitic",
                format!("QSPICE ignores {key} on {name}"),
            ));
            false
        };
        params.instance_params.retain(|(key, _)| keep(key));
        params.deferred_params.retain(|(key, _)| keep(key));
        if tag.starts_with('R') {
            return;
        }
    }
    // Preserve literal NOISY in the parsed representation for consumers
    // inspecting a deck before elaboration. The engine replaces this hint
    // with the owner's resolved noise policy after hierarchy and sweeps.
    let helper_params = |params: &ElementParamSink<'_>| {
        params
            .instance_params
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("NOISY"))
            .cloned()
            .collect::<Vec<_>>()
    };
    // LTspice puts capacitor shunts across the external terminals.
    // QSPICE connects Rpar directly across the plates, inside Rser/Lser.
    // Inductor shunts stay outside in both profiles.
    let outside = tag.starts_with('L') || (tag.starts_with('C') && !qspice);
    let terminal = outside.then(|| nodes[0].clone());

    // The capacitor's IC stays on the plate, inside both series elements.
    if tag.starts_with('C')
        && let Some((value, value_expr)) = take_parasitic(&mut params, "LSER")
    {
        let internal = format!("{tag}#LSER");
        let outside = std::mem::replace(&mut nodes[0], internal.clone());
        elements.push(Element {
            name: format!("L{tag}#SER"),
            kind: ElementKind::Inductor {
                value,
                value_expr,
                initial_current: None,
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
            nodes: vec![outside, internal],
            provenance: ElementProvenance::GeneratedPassiveHelper {
                owner: name.to_string(),
                role: GeneratedPassiveHelperRole::SeriesInductance,
            },
        });
    }

    if let Some((rser, rser_expr)) = take_parasitic(&mut params, "RSER") {
        let internal = format!("{tag}#SER");
        let outer_pos = std::mem::replace(&mut nodes[0], internal.clone());
        elements.push(Element {
            name: format!("R{tag}#SER"),
            kind: ElementKind::Resistor {
                value: rser,
                value_expr: rser_expr,
                model: None,
                instance_params: helper_params(&params),
                deferred_params: Vec::new(),
            },
            nodes: vec![outer_pos, internal],
            provenance: ElementProvenance::GeneratedPassiveHelper {
                owner: name.to_string(),
                role: GeneratedPassiveHelperRole::SeriesResistance,
            },
        });
    }

    let shunt_pos = terminal.as_ref().unwrap_or(&nodes[0]);
    if let Some((rpar, rpar_expr)) = take_parasitic(&mut params, "RPAR") {
        elements.push(Element {
            name: format!("R{tag}#PAR"),
            kind: ElementKind::Resistor {
                value: rpar,
                value_expr: rpar_expr,
                model: None,
                instance_params: helper_params(&params),
                deferred_params: Vec::new(),
            },
            nodes: vec![shunt_pos.clone(), nodes[1].clone()],
            provenance: ElementProvenance::GeneratedPassiveHelper {
                owner: name.to_string(),
                role: GeneratedPassiveHelperRole::ParallelResistance,
            },
        });
    }

    if let Some((cpar, cpar_expr)) = take_parasitic(&mut params, "CPAR") {
        elements.push(Element {
            name: format!("C{tag}#PAR"),
            kind: ElementKind::Capacitor {
                value: cpar,
                value_expr: cpar_expr,
                initial_voltage: None,
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
            nodes: vec![shunt_pos.clone(), nodes[1].clone()],
            provenance: ElementProvenance::GeneratedPassiveHelper {
                owner: name.to_string(),
                role: GeneratedPassiveHelperRole::ParallelCapacitance,
            },
        });
    }
}

/// What distinguishes one two-terminal passive family from another while its
/// tail is read: the name a diagnostic calls it, the keyword spellings of its
/// value, and the unit words a positional value may carry.
#[derive(Clone, Copy)]
struct PassiveFamily<'a> {
    element_label: &'a str,
    value_keys: &'a [&'a str],
    unit_words: &'a [&'a str],
}

/// Give a capacitor or inductor the value of `expr`: evaluated now where it
/// can be, kept for the parameter pass when references are deferred, and
/// kept for the runtime evaluator when it reads more than parameters.
fn resolve_passive_value_expression(
    stream: &TokenStream,
    params: &ParamContext,
    tail: &mut PassiveTail,
    expr: String,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    if defer_simple_param_refs {
        tail.value_expr = Some(expr);
        return Ok(());
    }
    match stream.evaluate_value_capturing_direction(&expr, params, tail.direction.as_mut()) {
        Ok(value) => tail.value = Some(value),
        Err(error) => {
            tail.direction = None;
            match stream.prepare_behavioral_expression(&expr, params) {
                Ok(prepared) => match stream.evaluate_expression(&prepared, params) {
                    Ok(value) => tail.value = Some(value),
                    // Parameter and user-function expansion has already
                    // succeeded.  Preserve that prepared expression for the
                    // runtime evaluator rather than reintroducing identifiers
                    // which only existed in the parser's parameter scope.
                    Err(_) => tail.value_expr = Some(prepared),
                },
                Err(_) => return Err(ParseError::InvalidValue(error.to_string())),
            }
        }
    }
    Ok(())
}

fn parse_passive_tail(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    family: PassiveFamily<'_>,
    defer_simple_param_refs: bool,
    capture_direction: bool,
) -> Result<PassiveTail, ParseError> {
    let PassiveFamily {
        element_label,
        value_keys,
        unit_words,
    } = family;
    let mut tail = PassiveTail {
        scales: PassiveScaleDirections::constant(),
        direction: capture_direction.then(|| Ok(0.0.into())),
        value: None,
        value_expr: None,
        model: None,
        ic: None,
        instance_params: Vec::new(),
        deferred_params: Vec::new(),
    };
    let mut tc_vector_given = [false; 2];

    skip_commas(stream);

    // Optional leading positional value or model name.
    if let Some(expr) = take_unbraced_arithmetic(stream, params, |_| false) {
        resolve_passive_value_expression(stream, params, &mut tail, expr, defer_simple_param_refs)?;
    } else if !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        match &stream.peek().kind {
            TokenKind::Number(_) => {
                tail.value = Some(expect_value(stream, line_num, params)?);
                consume_passive_unit_word(stream, unit_words);
            }
            TokenKind::Expression(_) | TokenKind::Plus | TokenKind::Minus => {
                let expr = take_value_expression_string(stream, params).ok_or_else(|| {
                    ParseError::Syntax {
                        line: line_num,
                        message: format!("Expected value for {element_label}"),
                    }
                })?;
                resolve_passive_value_expression(
                    stream,
                    params,
                    &mut tail,
                    expr,
                    defer_simple_param_refs,
                )?;
            }
            TokenKind::Ident(s) => {
                let ident = s.clone();
                if params.get(&ident).is_some() {
                    stream.advance();
                    if defer_simple_param_refs {
                        tail.value_expr = Some(ident);
                    } else {
                        tail.value = params.get(&ident);
                        if let Some(direction) = &mut tail.direction {
                            *direction = params
                                .parameter_direction(&ident)
                                .map(|direction| direction.re);
                        }
                    }
                } else if let Ok(v) = crate::netlist::lexer::parse_spice_value(&ident) {
                    stream.advance();
                    tail.value = Some(v);
                } else if !matches!(stream.peek_n(1).kind, TokenKind::Equals) {
                    tail.model = Some(ident);
                    stream.advance();
                }
            }
            _ => {}
        }
    }

    skip_commas(stream);
    // Remaining named parameters (and a possible bare model name).
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        match &stream.peek().kind {
            TokenKind::Ident(raw_name) => {
                let raw_name = raw_name.clone();
                let name_upper = raw_name.to_ascii_uppercase();
                stream.advance();
                let has_equals = stream.consume(&TokenKind::Equals);

                if name_upper == "TC" {
                    let first = take_passive_tc_component(
                        stream,
                        params,
                        defer_simple_param_refs,
                    )
                    .ok_or_else(|| ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "Expected first temperature coefficient in {element_label} parameter 'TC'"
                        ),
                    })?;
                    parse_passive_tc_assignment(
                        stream,
                        line_num,
                        PassiveAssignmentContext {
                            params,
                            element_label,
                            defer_simple_param_refs,
                            polynomial_tc: false,
                        },
                        first,
                        ElementParamSink {
                            instance_params: &mut tail.instance_params,
                            deferred_params: &mut tail.deferred_params,
                        },
                        &mut tc_vector_given,
                    )?;
                    continue;
                }

                if has_equals {
                    if name_upper == "MODEL" {
                        tail.model = Some(expect_model_name(stream, line_num)?);
                        continue;
                    }
                    if skip_part_annotation(stream, line_num, &name_upper)? {
                        continue;
                    }

                    if name_upper == "IC" {
                        let parsed = take_ic_value(
                            stream,
                            line_num,
                            params,
                            defer_simple_param_refs,
                            element_label,
                        )?;
                        tail.deferred_params
                            .retain(|(name, _)| !name.eq_ignore_ascii_case("IC"));
                        match parsed {
                            DeferrableValue::Resolved(value) => tail.ic = Some(value),
                            DeferrableValue::Deferred(expression)
                                if defer_simple_param_refs
                                    || params
                                        .expression_references_spectre_statistics(&expression) =>
                            {
                                tail.ic = None;
                                tail.deferred_params.push(("IC".into(), expression));
                            }
                            DeferrableValue::Deferred(expression) => {
                                return Err(ParseError::InvalidValue(format!(
                                    "{element_label} IC must resolve to a finite scalar: {expression}"
                                )));
                            }
                        }
                        continue;
                    }

                    let primary = value_keys.iter().any(|key| name_upper == *key);
                    let scale = tail.scales.field(&name_upper);
                    let mut assigned_direction = Ok(Derivative::from(0.0));
                    let parsed = take_deferrable_value_with_direction(
                        stream,
                        params,
                        defer_simple_param_refs,
                        (capture_direction && (primary || scale.is_some()))
                            .then_some(&mut assigned_direction),
                    )
                    .ok_or_else(|| ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "Expected value for {element_label} parameter '{raw_name}'"
                        ),
                    })?;
                    if primary {
                        tail.direction = capture_direction.then_some(assigned_direction);
                    } else if let Some(field) = scale {
                        *field = assigned_direction.ok();
                    }
                    match parsed {
                        DeferrableValue::Resolved(param_value) => {
                            if value_keys.iter().any(|key| name_upper == *key) {
                                tail.value = Some(param_value);
                                tail.value_expr = None;
                                continue;
                            }
                            if matches!(name_upper.as_str(), "TC1" | "TC2") {
                                upsert_passive_scalar_tc(
                                    ElementParamSink {
                                        instance_params: &mut tail.instance_params,
                                        deferred_params: &mut tail.deferred_params,
                                    },
                                    &tc_vector_given,
                                    &name_upper,
                                    DeferrableValue::Resolved(param_value),
                                );
                            } else {
                                upsert_instance_param(
                                    ElementParamSink {
                                        instance_params: &mut tail.instance_params,
                                        deferred_params: &mut tail.deferred_params,
                                    },
                                    &name_upper,
                                    DeferrableValue::Resolved(param_value),
                                );
                            }
                        }
                        DeferrableValue::Deferred(expr) => {
                            if value_keys.iter().any(|key| name_upper == *key) {
                                tail.value_expr = Some(expr);
                                tail.value = None;
                                continue;
                            }
                            if matches!(name_upper.as_str(), "TC1" | "TC2") {
                                upsert_passive_scalar_tc(
                                    ElementParamSink {
                                        instance_params: &mut tail.instance_params,
                                        deferred_params: &mut tail.deferred_params,
                                    },
                                    &tc_vector_given,
                                    &name_upper,
                                    DeferrableValue::Deferred(expr),
                                );
                            } else {
                                upsert_instance_param(
                                    ElementParamSink {
                                        instance_params: &mut tail.instance_params,
                                        deferred_params: &mut tail.deferred_params,
                                    },
                                    &name_upper,
                                    DeferrableValue::Deferred(expr),
                                );
                            }
                        }
                    }
                } else if let Some(param_value) = params.get(&raw_name) {
                    if defer_simple_param_refs {
                        tail.value_expr = Some(raw_name);
                        tail.value = None;
                    } else {
                        tail.value = Some(param_value);
                        tail.value_expr = None;
                        tail.direction = capture_direction.then(|| {
                            params
                                .parameter_direction(&raw_name)
                                .map(|direction| direction.re)
                        });
                    }
                } else if let Ok(param_value) = crate::netlist::lexer::parse_spice_value(&raw_name)
                {
                    tail.value = Some(param_value);
                    tail.value_expr = None;
                    tail.direction = capture_direction.then(|| Ok(0.0.into()));
                } else if name_upper == "NOISELESS" {
                    tail.instance_params.push(noiseless_flag());
                } else if tail.model.is_none() {
                    tail.model = Some(raw_name);
                } else {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "Unexpected trailing token in {element_label} specification: {raw_name}"
                        ),
                    });
                }
            }
            TokenKind::Number(_) => {
                tail.value = Some(expect_value(stream, line_num, params)?);
                tail.value_expr = None;
                tail.direction = capture_direction.then(|| Ok(0.0.into()));
                consume_passive_unit_word(stream, unit_words);
            }
            TokenKind::Expression(_) | TokenKind::Plus | TokenKind::Minus => {
                let expr = take_value_expression_string(stream, params).ok_or_else(|| {
                    ParseError::Syntax {
                        line: line_num,
                        message: format!("Expected value for {element_label}"),
                    }
                })?;
                if defer_simple_param_refs {
                    tail.value_expr = Some(expr);
                    tail.value = None;
                } else {
                    tail.direction = capture_direction.then(|| Ok(0.0.into()));
                    match stream.evaluate_value_capturing_direction(
                        &expr,
                        params,
                        tail.direction.as_mut(),
                    ) {
                        Ok(value) => {
                            tail.value = Some(value);
                            tail.value_expr = None;
                        }
                        Err(error) => {
                            tail.direction = None;
                            match stream.prepare_behavioral_expression(&expr, params) {
                                Ok(prepared) => match stream.evaluate_expression(&prepared, params)
                                {
                                    Ok(value) => {
                                        tail.value = Some(value);
                                        tail.value_expr = None;
                                    }
                                    Err(_) => {
                                        // Keep the parameter-expanded form for
                                        // solution-dependent passive values. The
                                        // expression VM has circuit probes but no
                                        // access to the parser's ParamContext.
                                        tail.value_expr = Some(prepared);
                                        tail.value = None;
                                    }
                                },
                                Err(_) => {
                                    return Err(ParseError::InvalidValue(error.to_string()));
                                }
                            }
                        }
                    }
                }
            }
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "Unexpected trailing token in {element_label} specification: {}",
                        stream.peek().kind
                    ),
                });
            }
        }
    }

    Ok(tail)
}

/// Reads past a part annotation on a passive instance (LTspice's component
/// catalog writes `mfg="KEMET" pn="C0805C106K7PAC" type="X5R"`). Annotations
/// name the part and carry no electrical meaning, so the value is set aside.
fn skip_part_annotation(
    stream: &mut TokenStream,
    line_num: usize,
    name_upper: &str,
) -> Result<bool, ParseError> {
    if !param_is_part_annotation(name_upper) {
        return Ok(false);
    }
    if matches!(stream.peek().kind, TokenKind::StringLit(_)) {
        stream.advance();
    } else {
        parse_model_bare_string_value(stream, line_num, name_upper)?;
    }
    Ok(true)
}

pub(super) fn parse_capacitor(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    diagnostics: &mut Vec<ParseDiagnostic>,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;

    if take_state_function(
        stream,
        line_num,
        elements,
        params,
        StateFunction::Charge,
        (&name, &node_pos, &node_neg),
    )? {
        return Ok(());
    }
    skip_optional_param_name(stream, "C");
    let tail = parse_passive_tail(
        stream,
        line_num,
        params,
        PassiveFamily {
            element_label: "capacitor",
            value_keys: &["C", "VALUE", "CAP"],
            unit_words: PASSIVE_CAPACITOR_UNITS,
        },
        defer_simple_param_refs,
        parameter_direction.is_some(),
    )?;

    if tail.value.is_none() && tail.value_expr.is_none() && tail.model.is_none() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Capacitor requires either a value or a model".to_string(),
        });
    }
    if tail
        .instance_params
        .iter()
        .any(|(key, x)| key.eq_ignore_ascii_case("LSER") && (!x.is_finite() || *x < 0.))
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("Capacitor '{name}' requires finite nonnegative Lser"),
        });
    }

    if !defer_simple_param_refs
        && tail.value_expr.is_none()
        && tail.model.is_none()
        && tail.deferred_params.is_empty()
        && let (Some(capture), Some(direction), Some(value)) =
            (parameter_direction, tail.direction, tail.value)
        && let Some(field) = tail.scales.apply(
            &tail.instance_params,
            true,
            value,
            direction.map_err(|error| ParseError::InvalidValue(error.to_string()))?,
        )
    {
        capture.elements.insert(name.clone(), field);
    }
    let mut instance_params = tail.instance_params;
    let mut deferred_params = tail.deferred_params;
    let mut nodes = vec![node_pos, node_neg];
    expand_passive_parasitics(
        elements,
        &name,
        &mut nodes,
        ElementParamSink {
            instance_params: &mut instance_params,
            deferred_params: &mut deferred_params,
        },
        params.source_profile,
        line_num,
        diagnostics,
    );
    elements.push(Element {
        name,
        kind: ElementKind::Capacitor {
            value: tail.value.unwrap_or(Value::NAN),
            value_expr: tail.value_expr,
            initial_voltage: tail.ic,
            model: tail.model,
            instance_params,
            deferred_params,
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

pub(super) fn parse_inductor(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    diagnostics: &mut Vec<ParseDiagnostic>,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;

    if take_state_function(
        stream,
        line_num,
        elements,
        params,
        StateFunction::Flux,
        (&name, &node_pos, &node_neg),
    )? {
        return Ok(());
    }
    skip_optional_param_name(stream, "L");
    let tail = parse_passive_tail(
        stream,
        line_num,
        params,
        PassiveFamily {
            element_label: "inductor",
            value_keys: &["L", "VALUE", "IND"],
            unit_words: PASSIVE_INDUCTOR_UNITS,
        },
        defer_simple_param_refs,
        parameter_direction.is_some(),
    )?;

    if tail.value.is_none() && tail.value_expr.is_none() && tail.model.is_none() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Inductor requires either a value or a model".to_string(),
        });
    }

    // Magnetic-core (Jiles-Atherton) vs linear model-card dispatch happens at
    // circuit-build time based on the referenced model's type; the parser
    // records the reference only.
    if !defer_simple_param_refs
        && tail.value_expr.is_none()
        && tail.model.is_none()
        && tail.deferred_params.is_empty()
        && let (Some(capture), Some(direction), Some(value)) =
            (parameter_direction, tail.direction, tail.value)
        && let Some(field) = tail.scales.apply(
            &tail.instance_params,
            false,
            value,
            direction.map_err(|error| ParseError::InvalidValue(error.to_string()))?,
        )
    {
        capture.elements.insert(name.clone(), field);
    }
    let mut instance_params = tail.instance_params;
    let mut deferred_params = tail.deferred_params;
    let mut nodes = vec![node_pos, node_neg];
    expand_passive_parasitics(
        elements,
        &name,
        &mut nodes,
        ElementParamSink {
            instance_params: &mut instance_params,
            deferred_params: &mut deferred_params,
        },
        params.source_profile,
        line_num,
        diagnostics,
    );
    elements.push(Element {
        name,
        kind: ElementKind::Inductor {
            value: tail.value.unwrap_or(Value::NAN),
            value_expr: tail.value_expr,
            initial_current: tail.ic,
            model: tail.model,
            instance_params,
            deferred_params,
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

/// LTspice's `Rser=` and `Cpar=` on a voltage source: a resistance in series
/// with it and a capacitance across its terminals. They are taken off the line
/// before the source specification is read, so every waveform form keeps them.
///
/// A value written with a parameter of the subcircuit the source stands in is
/// each instance's own, so it goes to the element that carries it as text.
fn take_voltage_source_parasitics(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    name: &str,
    in_subcircuit: bool,
) -> Result<[Option<DeferrableValue>; 2], ParseError> {
    let mut rser = None;
    let mut cpar = None;
    loop {
        let base = stream.checkpoint();
        let tokens = stream.remaining_line_tokens();
        let mut depth = 0usize;
        let mut found = None;
        for (index, token) in tokens.iter().enumerate() {
            match &token.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                TokenKind::Ident(word)
                    if depth == 0
                        && (word.eq_ignore_ascii_case("RSER")
                            || word.eq_ignore_ascii_case("CPAR"))
                        && matches!(
                            tokens.get(index + 1).map(|token| &token.kind),
                            Some(TokenKind::Equals)
                        ) =>
                {
                    found = Some((index, word.to_ascii_uppercase()));
                    break;
                }
                _ => {}
            }
        }
        let Some((index, key)) = found else {
            return Ok([rser, cpar]);
        };
        let mut probe = stream.clone();
        probe.restore_checkpoint(base + index + 2);
        let value = take_deferrable_value(&mut probe, params, in_subcircuit).ok_or_else(|| {
            ParseError::Syntax {
                line: line_num,
                message: format!("Voltage source '{name}' {key}= needs a value"),
            }
        })?;
        let value = match value {
            DeferrableValue::Resolved(value) if !value.is_finite() || value < 0.0 => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "Voltage source '{name}' {key}={value} must be finite and non-negative"
                    ),
                });
            }
            DeferrableValue::Resolved(0.0) => None,
            value => Some(value),
        };
        let end = probe.checkpoint();
        stream.remove_tokens(base + index..end);
        let slot = if key == "RSER" { &mut rser } else { &mut cpar };
        *slot = value;
    }
}

pub(super) fn parse_voltage_source(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_source_spec: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let mut node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;
    let [rser, cpar] =
        take_voltage_source_parasitics(stream, line_num, params, &name, defer_source_spec)?;
    let split = |value: DeferrableValue| match value {
        DeferrableValue::Resolved(value) => (value, None),
        DeferrableValue::Deferred(text) => (Value::NAN, Some(text)),
    };
    if let Some((cpar, cpar_expr)) = cpar.map(split) {
        elements.push(Element {
            name: format!("C{}#PAR", name.to_ascii_uppercase()),
            kind: ElementKind::Capacitor {
                value: cpar,
                value_expr: cpar_expr,
                initial_voltage: None,
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
            nodes: vec![node_pos.clone(), node_neg.clone()],
            provenance: ElementProvenance::GeneratedPassiveHelper {
                owner: name.clone(),
                role: GeneratedPassiveHelperRole::ParallelCapacitance,
            },
        });
    }
    if let Some((rser, rser_expr)) = rser.map(split) {
        let tag = name.to_ascii_uppercase();
        let internal = format!("{tag}#SER");
        let outer = std::mem::replace(&mut node_pos, internal.clone());
        elements.push(Element {
            name: format!("R{tag}#SER"),
            kind: ElementKind::Resistor {
                value: rser,
                value_expr: rser_expr,
                model: None,
                instance_params: Vec::new(),
                deferred_params: Vec::new(),
            },
            nodes: vec![outer, internal],
            provenance: ElementProvenance::GeneratedPassiveHelper {
                owner: name.clone(),
                role: GeneratedPassiveHelperRole::SeriesResistance,
            },
        });
    }

    if params.expression_dialect() != crate::config::ExpressionDialect::Xyce
        && source_specs::voltage_source_assigns_multiplier(stream)
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Voltage source '{name}' has no M parameter; only current sources take a parallel multiplier"
            ),
        });
    }

    if defer_source_spec {
        let raw_spec = collect_deferred_source_spec(stream);
        elements.push(Element {
            name,
            kind: if raw_spec.trim().is_empty() {
                ElementKind::VoltageSource(SourceSpec::Dc(0.0))
            } else {
                ElementKind::VoltageSourceDeferred(raw_spec)
            },
            nodes: vec![node_pos, node_neg],
            provenance: crate::netlist::ElementProvenance::Authored,
        });
        return Ok(());
    }

    let raw_spec = collect_deferred_source_spec(&mut stream.clone());
    let mut parsed_stream = stream.clone();
    let directions = std::cell::RefCell::new([Derivative::from(0.0); 3]);
    let (source_spec, _) = match source_specs::parse_source_spec_with_direction(
        &mut parsed_stream,
        line_num,
        params,
        parameter_direction.as_ref().map(|_| &directions),
    ) {
        Ok(source_spec) => {
            *stream = parsed_stream;
            source_spec
        }
        Err(err)
            if source_spec_error_can_defer(&err, &raw_spec, params, stream)
                && !raw_spec.trim().is_empty() =>
        {
            stream.collect_line();
            elements.push(Element {
                name,
                kind: ElementKind::VoltageSourceDeferred(raw_spec),
                nodes: vec![node_pos, node_neg],
                provenance: crate::netlist::ElementProvenance::Authored,
            });
            return Ok(());
        }
        Err(err) => return Err(err),
    };

    if source_spec.supports_parameter_direction(true)
        && let Some(capture) = parameter_direction
    {
        let [dc, magnitude, phase] = directions.into_inner();
        capture.elements.insert(
            name.clone(),
            ElementParameterDirection::Source {
                dc,
                magnitude,
                phase,
            },
        );
    }
    params.reach_note_source_spec(&name, &raw_spec);

    elements.push(Element {
        name,
        kind: ElementKind::VoltageSource(source_spec),
        nodes: vec![node_pos, node_neg],
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

pub(super) fn parse_current_source(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_source_spec: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;

    if let Some((card, spec)) = take_load_card(stream, line_num, params, defer_source_spec)? {
        return push_electronic_load(
            name,
            node_pos,
            node_neg,
            card,
            spec,
            line_num,
            elements,
            params,
            defer_source_spec,
        );
    }

    let (kind, provenance) = parse_current_source_kind(
        stream,
        line_num,
        &name,
        params,
        defer_source_spec,
        parameter_direction,
    )?;
    elements.push(Element {
        name,
        kind,
        nodes: vec![node_pos, node_neg],
        provenance,
    });
    Ok(())
}

/// A current source's specification: a parsed one, or its text when it
/// names a parameter bound later.
fn parse_current_source_kind(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
    params: &ParamContext,
    defer_source_spec: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(ElementKind, ElementProvenance), ParseError> {
    if defer_source_spec {
        let raw_spec = collect_deferred_source_spec(stream);
        let kind = if raw_spec.trim().is_empty() {
            ElementKind::CurrentSource(SourceSpec::Dc(0.0))
        } else {
            ElementKind::CurrentSourceDeferred(raw_spec)
        };
        return Ok((kind, ElementProvenance::Authored));
    }

    let raw_spec = collect_deferred_source_spec(&mut stream.clone());
    let mut parsed_stream = stream.clone();
    let directions = std::cell::RefCell::new([Derivative::from(0.0); 3]);
    let (source_spec, provenance) = match source_specs::parse_source_spec_with_direction(
        &mut parsed_stream,
        line_num,
        params,
        parameter_direction.as_ref().map(|_| &directions),
    ) {
        Ok(source_spec) => {
            *stream = parsed_stream;
            source_spec
        }
        Err(err)
            if source_spec_error_can_defer(&err, &raw_spec, params, stream)
                && !raw_spec.trim().is_empty() =>
        {
            stream.collect_line();
            return Ok((
                ElementKind::CurrentSourceDeferred(raw_spec),
                ElementProvenance::Authored,
            ));
        }
        Err(err) => return Err(err),
    };

    if source_spec.supports_parameter_direction(true)
        && let Some(capture) = parameter_direction
    {
        let [dc, magnitude, phase] = directions.into_inner();
        capture.elements.insert(
            name.to_string(),
            ElementParameterDirection::Source {
                dc,
                magnitude,
                phase,
            },
        );
    }
    params.reach_note_source_spec(name, &raw_spec);
    Ok((ElementKind::CurrentSource(source_spec), provenance))
}

fn collect_deferred_source_spec(stream: &mut TokenStream) -> String {
    stream
        .collect_line()
        .into_iter()
        .filter_map(|token| (!token.lexeme.is_empty()).then_some(token.lexeme))
        .collect::<Vec<_>>()
        .join(" ")
}

/// An electronic load's card, read off a current source's tail: its mode,
/// its parameters, and LTspice's `R=` setpoint when the card gives one in
/// place of a waveform.
struct LoadCard {
    mode: ElectronicLoadMode,
    instance_params: Vec<(String, Value)>,
    deferred_params: Vec<(String, String)>,
    setpoint: Option<DeferrableValue>,
    /// `RPAR=` and `CPAR=`: (resistive, value, value expression).
    parallel: Vec<(bool, Value, Option<String>)>,
}

/// The ways a current source's tail makes it a load, as their keys.
const LOAD_FORMS: [&str; 4] = ["LOAD", "R", "VSAT", "VSAT2"];

/// Every key a load's tail carries after its waveform.
const LOAD_KEYS: [&str; 12] = [
    "LOAD", "R", "VSAT", "VSAT2", "VKNEE", "VON", "LATCH", "ILIMIT", "RSLOPE", "REVERSE", "RPAR",
    "CPAR",
];

/// How a key is written in messages, and what its value is.
fn load_key_spelling(key: &str) -> (&str, &'static str) {
    match key {
        "VSAT" => ("Vsat", "a voltage"),
        "VKNEE" | "VON" | "VSAT2" => (key, "a voltage"),
        "ILIMIT" => (key, "a current"),
        "R" | "RSLOPE" | "RPAR" => (key, "a resistance"),
        "CPAR" => (key, "a capacitance"),
        "LATCH" => (key, "1 or 0"),
        "LOAD" => (key, "CC, CR, CP or CV"),
        _ => (key, "BLOCK or CONDUCT"),
    }
}

/// Takes an electronic load's keys off a current source's tail: LTspice's
/// trailing `load` flag and its `R=<r>`, QSPICE's `Vsat=` and `VSAT2=`, and
/// RSpice's `LOAD=` with its options. Returns the card and what is left of
/// the tail, or `None`, leaving the tail alone, for a current source.
fn take_load_card<'a>(
    stream: &mut TokenStream<'a>,
    line_num: usize,
    params: &ParamContext,
    defer: bool,
) -> Result<Option<(LoadCard, TokenStream<'a>)>, ParseError> {
    let syntax = |message: String| ParseError::Syntax {
        line: line_num,
        message,
    };
    let mut tokens = stream.clone().collect_line();
    let flag = tokens
        .last()
        .is_some_and(|token| matches!(&token.kind, TokenKind::Ident(word) if word == "LOAD"));
    if flag {
        tokens.pop();
    }
    // A trailing R= belongs to PWL (repeat time) or PAT (repeat count).
    // Check only preceding top-level words so R=PAT still reads a resistance.
    let waveform_repeat = |tokens: &[Token], index: usize| {
        let mut depth = 0usize;
        for token in tokens.iter().take(index) {
            match &token.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                TokenKind::Ident(word) if depth == 0 && matches!(word.as_str(), "PWL" | "PAT") => {
                    return true;
                }
                _ => {}
            }
        }
        false
    };
    let key_at = |tokens: &[Token], index: usize, depth: usize| match &tokens[index].kind {
        TokenKind::Ident(word)
            if depth == 0
                && LOAD_KEYS.contains(&word.as_str())
                && matches!(
                    tokens.get(index + 1).map(|token| &token.kind),
                    Some(TokenKind::Equals)
                )
                && !(word == "R" && waveform_repeat(tokens, index)) =>
        {
            Some(word.clone())
        }
        _ => None,
    };
    let mut depth = 0usize;
    let mut forms = usize::from(flag);
    for index in 0..tokens.len() {
        if key_at(&tokens, index, depth).is_some_and(|key| LOAD_FORMS.contains(&key.as_str())) {
            forms += 1;
        }
        match tokens[index].kind {
            TokenKind::LParen => depth += 1,
            TokenKind::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    if forms == 0 {
        return Ok(None);
    }
    if forms > 1 {
        return Err(syntax(
            "A current source takes only one of 'load', 'LOAD=', 'R=', 'Vsat=' and 'VSAT2='"
                .to_string(),
        ));
    }

    let mut found: Vec<(String, String)> = Vec::new();
    let mut depth = 0usize;
    let mut index = 0;
    while index < tokens.len() {
        let Some(key) = key_at(&tokens, index, depth) else {
            match tokens[index].kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth = depth.saturating_sub(1),
                _ => {}
            }
            index += 1;
            continue;
        };
        let (spelled, what) = load_key_spelling(&key);
        let signed = matches!(
            tokens.get(index + 2).map(|token| &token.kind),
            Some(TokenKind::Minus | TokenKind::Plus)
        );
        let value_end = index + 3 + usize::from(signed);
        let text = tokens
            .get(index + 2..value_end)
            .filter(|value| {
                matches!(
                    value.last().map(|token| &token.kind),
                    Some(TokenKind::Number(_) | TokenKind::Ident(_) | TokenKind::Expression(_))
                )
            })
            .ok_or_else(|| syntax(format!("Expected {what} after '{spelled}='")))?
            .iter()
            .map(value_text)
            .collect::<String>();
        if found.iter().any(|(seen, _)| *seen == key) {
            return Err(syntax(format!("'{spelled}=' is given twice")));
        }
        found.push((key, text));
        tokens.drain(index..value_end);
    }
    let rest = stream.with_tokens(tokens);
    stream.collect_line();

    let resolve = |text: &str| -> DeferrableValue {
        if let Ok(value) = crate::netlist::lexer::parse_spice_value_complete(text) {
            return DeferrableValue::Resolved(value);
        }
        if defer {
            return DeferrableValue::Deferred(text.to_string());
        }
        match rest.evaluate_value_capturing_direction(text, params, None) {
            Ok(value) => DeferrableValue::Resolved(value),
            Err(_) => DeferrableValue::Deferred(text.to_string()),
        }
    };
    let positive = |key: &str, text: &str| -> Result<DeferrableValue, ParseError> {
        let value = resolve(text);
        if let DeferrableValue::Resolved(resolved) = value
            && (resolved.is_nan() || resolved <= 0.0)
        {
            let (spelled, _) = load_key_spelling(key);
            return Err(syntax(format!(
                "'{spelled}' must be positive, found {text}"
            )));
        }
        Ok(value)
    };

    let mut card = LoadCard {
        mode: if flag {
            ElectronicLoadMode::ConstantCurrent
        } else {
            ElectronicLoadMode::ConstantResistance
        },
        instance_params: Vec::new(),
        deferred_params: Vec::new(),
        setpoint: None,
        parallel: Vec::new(),
    };
    let mut reverse_blocks = None;
    let store = |card: &mut LoadCard, name: &str, value: DeferrableValue| match value {
        DeferrableValue::Resolved(value) => card.instance_params.push((name.to_string(), value)),
        DeferrableValue::Deferred(text) => card.deferred_params.push((name.to_string(), text)),
    };
    for (key, text) in &found {
        match key.as_str() {
            "LOAD" => {
                card.mode = match text.to_ascii_uppercase().as_str() {
                    "CC" => ElectronicLoadMode::ConstantCurrent,
                    "CR" => ElectronicLoadMode::ConstantResistance,
                    "CP" => ElectronicLoadMode::ConstantPower,
                    "CV" => ElectronicLoadMode::ConstantVoltage,
                    _ => {
                        return Err(syntax(format!(
                            "LOAD= takes CC, CR, CP or CV, found {text}"
                        )));
                    }
                }
            }
            "R" => card.setpoint = Some(positive(key, text)?),
            "VSAT" | "VSAT2" => {
                card.mode = if key == "VSAT" {
                    ElectronicLoadMode::SaturatingCurrent
                } else {
                    ElectronicLoadMode::ConstantCurrentBlocking
                };
                let knee = positive(key, text)?;
                store(&mut card, "VKNEE", knee);
            }
            "VKNEE" | "ILIMIT" | "RSLOPE" => {
                let value = positive(key, text)?;
                store(&mut card, key, value);
            }
            "VON" => {
                let value = resolve(text);
                store(&mut card, key, value);
            }
            "LATCH" => match resolve(text) {
                DeferrableValue::Resolved(value) if value == 0.0 || value == 1.0 => {
                    card.instance_params.push((key.clone(), value));
                }
                DeferrableValue::Deferred(text) if defer => {
                    card.deferred_params.push((key.clone(), text));
                }
                _ => return Err(syntax(format!("LATCH= takes 1 or 0, found {text}"))),
            },
            "REVERSE" => {
                reverse_blocks = Some(match text.to_ascii_uppercase().as_str() {
                    "BLOCK" => true,
                    "CONDUCT" => false,
                    _ => {
                        return Err(syntax(format!(
                            "REVERSE= takes BLOCK or CONDUCT, found {text}"
                        )));
                    }
                })
            }
            _ => {
                let (value, value_expr) = match resolve(text) {
                    DeferrableValue::Resolved(value) => (value, None),
                    DeferrableValue::Deferred(text) => (Value::NAN, Some(text)),
                };
                if value != 0.0 {
                    card.parallel.push((key == "RPAR", value, value_expr));
                }
            }
        }
    }
    if let Some(blocks) = reverse_blocks {
        if card.mode != ElectronicLoadMode::ConstantCurrent {
            return Err(syntax(
                "REVERSE= applies only to a constant-current load (LOAD=CC)".to_string(),
            ));
        }
        if blocks {
            card.mode = ElectronicLoadMode::ConstantCurrentBlocking;
        }
    }
    let voltage = card.mode == ElectronicLoadMode::ConstantVoltage;
    for (key, _) in &found {
        let modes = match key.as_str() {
            "ILIMIT"
                if !matches!(
                    card.mode,
                    ElectronicLoadMode::ConstantResistance
                        | ElectronicLoadMode::ConstantPower
                        | ElectronicLoadMode::ConstantVoltage
                ) =>
            {
                "a resistive, power or voltage load (LOAD=CR, CP or CV)"
            }
            "RSLOPE" if !voltage => "a voltage load (LOAD=CV)",
            "VKNEE" | "VON" | "LATCH" if voltage => {
                "a current, resistive or power load (LOAD=CC, CR or CP)"
            }
            _ => continue,
        };
        return Err(syntax(format!("{key}= applies only to {modes}")));
    }
    if card.setpoint.is_some() && card.mode != ElectronicLoadMode::ConstantResistance {
        return Err(syntax(
            "'R=' gives a resistive load its resistance and takes no 'LOAD='".to_string(),
        ));
    }
    Ok(Some((card, rest)))
}

/// Pushes an electronic load, the private voltage source that carries its
/// setpoint and the setpoint's waveform and AC magnitude, and its parallel
/// resistor and capacitor.
#[allow(clippy::too_many_arguments)]
fn push_electronic_load(
    name: String,
    node_pos: String,
    node_neg: String,
    card: LoadCard,
    mut spec: TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer: bool,
) -> Result<(), ParseError> {
    let tag = name.to_ascii_uppercase();
    let holder = format!("{tag}#WAVE");
    let kind = match card.setpoint {
        Some(setpoint) => {
            if !spec.clone().collect_line().is_empty() {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "{name} gives 'R=' and a current; a resistive load takes only 'R='"
                    ),
                });
            }
            match setpoint {
                DeferrableValue::Resolved(value) => {
                    ElementKind::VoltageSource(SourceSpec::Dc(value))
                }
                DeferrableValue::Deferred(text) => {
                    ElementKind::VoltageSourceDeferred(format!("{{{text}}}"))
                }
            }
        }
        None => match parse_current_source_kind(&mut spec, line_num, &name, params, defer, None)?.0
        {
            ElementKind::CurrentSource(spec) => ElementKind::VoltageSource(spec),
            ElementKind::CurrentSourceDeferred(spec) => ElementKind::VoltageSourceDeferred(spec),
            kind => kind,
        },
    };
    elements.push(Element {
        name: format!("V{holder}"),
        kind,
        nodes: vec![holder.clone(), "0".to_string()],
        provenance: crate::netlist::ElementProvenance::Authored,
    });
    push_parallel_helpers(&name, &node_pos, &node_neg, card.parallel, elements);
    elements.push(Element {
        name,
        kind: ElementKind::ElectronicLoad {
            mode: card.mode,
            instance_params: card.instance_params,
            deferred_params: card.deferred_params,
        },
        nodes: vec![node_pos, node_neg, holder],
        provenance: crate::netlist::ElementProvenance::Authored,
    });
    Ok(())
}

/// The resistor and capacitor `RPAR=` and `CPAR=` put across a source.
fn push_parallel_helpers(
    owner: &str,
    node_pos: &str,
    node_neg: &str,
    parallel: Vec<(bool, Value, Option<String>)>,
    elements: &mut Vec<Element>,
) {
    let tag = owner.to_ascii_uppercase();
    for (resistive, value, value_expr) in parallel {
        let nodes = vec![node_pos.to_string(), node_neg.to_string()];
        elements.push(if resistive {
            Element {
                name: format!("R{tag}#PAR"),
                kind: ElementKind::Resistor {
                    value,
                    value_expr,
                    model: None,
                    instance_params: Vec::new(),
                    deferred_params: Vec::new(),
                },
                nodes,
                provenance: ElementProvenance::GeneratedPassiveHelper {
                    owner: owner.to_string(),
                    role: GeneratedPassiveHelperRole::ParallelResistance,
                },
            }
        } else {
            Element {
                name: format!("C{tag}#PAR"),
                kind: ElementKind::Capacitor {
                    value,
                    value_expr,
                    initial_voltage: None,
                    model: None,
                    instance_params: Vec::new(),
                    deferred_params: Vec::new(),
                },
                nodes,
                provenance: ElementProvenance::GeneratedPassiveHelper {
                    owner: owner.to_string(),
                    role: GeneratedPassiveHelperRole::ParallelCapacitance,
                },
            }
        });
    }
}

/// The text of one value token inside an expression: a braced or quoted
/// expression loses its delimiters.
fn value_text(token: &Token) -> &str {
    match &token.kind {
        TokenKind::Expression(expression) => expression,
        _ => &token.lexeme,
    }
}

pub(super) fn parse_pspice_u_device(
    line: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let mut fields = split_spice_fields(line);
    join_split_pspice_u_type_dimensions(&mut fields);
    if fields.len() < 5 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "PSpice U-device requires name, type, power pins, and logic pins".to_string(),
        });
    }

    let name = fields[0].to_ascii_uppercase();
    if params.expression_dialect() == crate::config::ExpressionDialect::Xyce {
        check_xyce_u_node_count(&name, &fields, line_num)?;
    }

    if let Some(gate) = parse_pspice_simple_u_gate(&fields[1]) {
        return parse_pspice_simple_u_gate_instance(
            &name,
            &fields,
            gate,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        );
    }

    let (kind, count) = parse_pspice_u_kind_and_count(&fields[1]);
    match kind.as_str() {
        "ADC" => parse_pspice_u_converter(
            &name,
            &fields,
            PspiceConverter::Adc,
            count,
            line_num,
            elements,
            params,
        ),
        "DAC" => parse_pspice_u_converter(
            &name,
            &fields,
            PspiceConverter::Dac,
            count,
            line_num,
            elements,
            params,
        ),
        "ADD" => parse_pspice_u_add(&name, &fields, line_num, elements, params),
        "BUF3" | "BUF3A" => parse_pspice_u_tristate(
            &name,
            &fields,
            count.unwrap_or(1),
            false,
            line_num,
            elements,
            params,
        ),
        "BUFA" => parse_pspice_u_unary_gate_array(
            &name,
            &fields,
            count.unwrap_or(1),
            "d_buffer",
            line_num,
            elements,
            params,
        ),
        "CONSTRAINT" => parse_pspice_u_constraint(
            &name, &fields, count, line, line_num, elements, params,
        ),
        "DFF" => parse_pspice_u_dff(
            &name,
            &fields,
            count.unwrap_or(1),
            line_num,
            elements,
            params,
        ),
        "TFF" => parse_pspice_u_tff(&name, &fields, line_num, elements, params),
        "DLYLINE" => parse_pspice_u_dlyline(&name, &fields, line_num, elements, params),
        "DLTCH" => parse_pspice_u_dlatch(
            &name,
            &fields,
            count.unwrap_or(1),
            line_num,
            elements,
            params,
        ),
        "INVA" => parse_pspice_u_unary_gate_array(
            &name,
            &fields,
            count.unwrap_or(1),
            "d_inverter",
            line_num,
            elements,
            params,
        ),
        "INV3" | "INV3A" => parse_pspice_u_tristate(
            &name,
            &fields,
            count.unwrap_or(1),
            true,
            line_num,
            elements,
            params,
        ),
        "JKFF" => parse_pspice_u_jkff(
            &name,
            &fields,
            count.unwrap_or(1),
            line_num,
            elements,
            params,
        ),
        "LOGICEXP" => parse_pspice_u_logicexp(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            line,
            line_num,
            elements,
            params,
        ),
        "ANDA" => parse_pspice_u_vector_gate_array(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            "d_and",
            line_num,
            elements,
            params,
        ),
        "AND3" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            count.map(|input_count| (input_count, 1)),
            "d_and",
            line_num,
            elements,
            params,
        ),
        "AND3A" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            "d_and",
            line_num,
            elements,
            params,
        ),
        "AO" => parse_pspice_u_compound_gate(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            PspiceUGateModels {
                term_model: "d_and",
                output_model: "d_or",
                ignored_constant: "$D_HI",
            },
            line_num,
            elements,
            params,
        ),
        "AOI" => parse_pspice_u_compound_gate(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            PspiceUGateModels {
                term_model: "d_and",
                output_model: "d_nor",
                ignored_constant: "$D_HI",
            },
            line_num,
            elements,
            params,
        ),
        "NANDA" => parse_pspice_u_vector_gate_array(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            "d_nand",
            line_num,
            elements,
            params,
        ),
        "NAND3" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            count.map(|input_count| (input_count, 1)),
            "d_nand",
            line_num,
            elements,
            params,
        ),
        "NAND3A" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            "d_nand",
            line_num,
            elements,
            params,
        ),
        "NORA" => parse_pspice_u_vector_gate_array(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            "d_nor",
            line_num,
            elements,
            params,
        ),
        "NOR3" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            count.map(|input_count| (input_count, 1)),
            "d_nor",
            line_num,
            elements,
            params,
        ),
        "NOR3A" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            "d_nor",
            line_num,
            elements,
            params,
        ),
        "NXORA" => parse_pspice_u_vector_gate_array(
            &name,
            &fields,
            count.map(|gate_count| (2, gate_count)),
            "d_xnor",
            line_num,
            elements,
            params,
        ),
        "NXOR3" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            Some((2, 1)),
            "d_xnor",
            line_num,
            elements,
            params,
        ),
        "NXOR3A" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            count.map(|gate_count| (2, gate_count)),
            "d_xnor",
            line_num,
            elements,
            params,
        ),
        "ORA" => parse_pspice_u_vector_gate_array(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            "d_or",
            line_num,
            elements,
            params,
        ),
        "OA" => parse_pspice_u_compound_gate(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            PspiceUGateModels {
                term_model: "d_or",
                output_model: "d_and",
                ignored_constant: "$D_LO",
            },
            line_num,
            elements,
            params,
        ),
        "OAI" => parse_pspice_u_compound_gate(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            PspiceUGateModels {
                term_model: "d_or",
                output_model: "d_nand",
                ignored_constant: "$D_LO",
            },
            line_num,
            elements,
            params,
        ),
        "PINDLY" => parse_pspice_u_pindly(
            &name,
            &fields,
            pspice_u_count_triple(&fields[1]),
            line,
            line_num,
            elements,
            params,
        ),
        "OR3" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            count.map(|input_count| (input_count, 1)),
            "d_or",
            line_num,
            elements,
            params,
        ),
        "OR3A" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            "d_or",
            line_num,
            elements,
            params,
        ),
        "PULLDN" | "PULLDOWN" => parse_pspice_u_pull(
            &name,
            &fields,
            count.unwrap_or(1),
            "d_pulldown",
            line_num,
            elements,
        ),
        "PULLUP" => parse_pspice_u_pull(
            &name,
            &fields,
            count.unwrap_or(1),
            "d_pullup",
            line_num,
            elements,
        ),
        "STIM" => parse_pspice_u_stim(&name, &fields, line_num, elements, params),
        "SRFF" => parse_pspice_u_srlatch(
            &name,
            &fields,
            count.unwrap_or(1),
            line_num,
            elements,
            params,
        ),
        "XORA" => parse_pspice_u_vector_gate_array(
            &name,
            &fields,
            count.map(|gate_count| (2, gate_count)),
            "d_xor",
            line_num,
            elements,
            params,
        ),
        "XOR3" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            Some((2, 1)),
            "d_xor",
            line_num,
            elements,
            params,
        ),
        "XOR3A" => parse_pspice_u_tristate_vector_gate_array(
            &name,
            &fields,
            count.map(|gate_count| (2, gate_count)),
            "d_xor",
            line_num,
            elements,
            params,
        ),
        "ROM" => parse_pspice_u_memory(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            false,
            line,
            line_num,
            elements,
            params,
        ),
        "RAM" => parse_pspice_u_memory(
            &name,
            &fields,
            pspice_u_count_pair(&fields[1]),
            true,
            line,
            line_num,
            elements,
            params,
        ),
        "FSTIM" => parse_pspice_u_fstim(&name, &fields, count, line_num, elements, params),
        _ => Err(urc::unbound_line(&fields, line_num).unwrap_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!(
                "Unsupported PSpice U-device type '{}'; supported frontend lowerings are simple gates, ADC, DAC, CONSTRAINT, DFF, DLTCH, DLYLINE, JKFF, TFF, LOGICEXP, PINDLY, PULLUP, PULLDN, RAM, ROM, SRFF, STIM, FSTIM, BUFA, INVA, ANDA, NANDA, ORA, NORA, XORA, NXORA, BUF3, INV3, AND3, NAND3, OR3, NOR3, XOR3, NXOR3, BUF3A, INV3A, AND3A, NAND3A, OR3A, NOR3A, XOR3A, NXOR3A, AO, AOI, OA, and OAI",
                fields[1]
            ),
        })),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PspiceConverter {
    Adc,
    Dac,
}

/// The widest word the `adc` and `dac` code models take.
const PSPICE_CONVERTER_BITS_MAX: usize = 52;

/// PSpice's `ADC(n)` and `DAC(n)` primitives as the `adc` and `dac` code
/// models (PSpice Reference Guide, "Multi-bit A/D converter" and "Multi-bit
/// digital-to-analog converter").
///
/// `ADC(n) dpwr dgnd in ref gnd convert status over-range msb..lsb` reads
/// `in` single-ended against `[V(gnd), V(ref)]`, which is PSpice's
/// `V(in,gnd)/V(ref,gnd)`, rounded to the nearest code and sampled on the
/// rising edge of `convert`; `over-range` is `ovr` and `status`, high while
/// a conversion is busy, is `~rdy`. `DAC(n) dpwr dgnd out ref gnd msb..lsb`
/// drives `out` over the same span. The bits are listed least significant
/// first, so PSpice's order is reversed. The builder takes the delays from
/// the `UADC`/`UDAC` timing card. Where the digital pins meet analog nodes,
/// the I/O model's interfaces convert them, as every other U-device's do.
fn parse_pspice_u_converter(
    name: &str,
    fields: &[String],
    converter: PspiceConverter,
    bits: Option<usize>,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let kind = match converter {
        PspiceConverter::Adc => "ADC",
        PspiceConverter::Dac => "DAC",
    };
    let Some(bits) = bits.filter(|bits| (1..=PSPICE_CONVERTER_BITS_MAX).contains(bits)) else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice {kind} U-device '{name}' needs a bit count from 1 to \
                 {PSPICE_CONVERTER_BITS_MAX}, as {kind}(8)"
            ),
        });
    };
    let pins = &fields[4..];
    let analog_pins = match converter {
        PspiceConverter::Adc => 6,
        PspiceConverter::Dac => 3,
    };
    if pins.len() < analog_pins + bits + 1 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: match converter {
                PspiceConverter::Adc => format!(
                    "PSpice ADC U-device '{name}' needs in, ref, gnd, convert, status and \
                     over-range nodes, {bits} output nodes and a timing model"
                ),
                PspiceConverter::Dac => format!(
                    "PSpice DAC U-device '{name}' needs out, ref and gnd nodes, {bits} input \
                     nodes and a timing model"
                ),
            },
        });
    }
    let node = |raw: &String| normalize_pspice_u_node(raw);
    let word_pins = &pins[analog_pins..analog_pins + bits];
    let timing = pspice_u_timing_from_token(&pins[analog_pins + bits], fields, params, line_num);
    let (model, ports) = match converter {
        PspiceConverter::Adc => {
            let convert = pspice_u_required_digital_port(
                &pins[3],
                "convert input",
                fields,
                line_num,
                elements,
            )?;
            let status = if pspice_u_is_no_connect(&pins[4]) {
                XspicePort::Null
            } else {
                XspicePort::DigitalInverted(node(&pins[4]))
            };
            // An output PSpice leaves unconnected still holds its bit.
            let outputs = word_pins
                .iter()
                .enumerate()
                .rev()
                .map(|(index, raw)| {
                    if pspice_u_is_no_connect(raw) {
                        format!("{name}#{}", bits - 1 - index)
                    } else {
                        node(raw)
                    }
                })
                .collect();
            (
                "adc",
                vec![
                    XspicePort::Analog(node(&pins[0])),
                    XspicePort::Analog(node(&pins[1])),
                    XspicePort::Analog(node(&pins[2])),
                    convert,
                    XspicePort::DigitalVector(outputs),
                    pspice_u_nullable_output_port(&pins[5]),
                    status,
                ],
            )
        }
        PspiceConverter::Dac => {
            let mut inputs = Vec::with_capacity(bits);
            for raw in word_pins.iter().rev() {
                inputs.push(pspice_u_required_digital_node(
                    raw, "input", fields, line_num, elements,
                )?);
            }
            (
                "dac",
                vec![
                    XspicePort::DigitalVector(inputs),
                    XspicePort::Null,
                    XspicePort::Analog(node(&pins[1])),
                    XspicePort::Analog(node(&pins[2])),
                    XspicePort::Analog(node(&pins[0])),
                ],
            )
        }
    };
    push_pspice_u_xspice_element_with_timing(elements, name.to_string(), model, ports, timing);
    Ok(())
}

fn parse_pspice_u_add(
    name: &str,
    fields: &[String],
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let pins = &fields[4..];
    let required = 3 + 2 + 1;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice ADD U-device '{}' requires three input pins, two output pins, and a timing model",
                name
            ),
        });
    }

    let timing_model =
        pspice_u_timing_model_token(&pins[required - 1]).ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice ADD U-device '{}' requires a timing model after its output pins",
                name
            ),
        })?;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num)
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice ADD U-device '{}' requires a valid timing model",
                name
            ),
        })?;
    debug_assert_eq!(
        pspice_u_timing.timing_model.as_deref(),
        Some(timing_model.as_str())
    );

    for (role, pin) in [
        ("input", &pins[0]),
        ("input", &pins[1]),
        ("input", &pins[2]),
        ("sum output", &pins[3]),
        ("carry output", &pins[4]),
    ] {
        if pspice_u_is_no_connect(pin) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "PSpice ADD U-device '{}' cannot use {} as a required {}",
                    name, pin, role
                ),
            });
        }
    }

    let instance_params = parse_pspice_u_add_ic_params(&pins[required..], name, line_num)?;
    let ports = vec![
        XspicePort::Analog(normalize_pspice_u_node(&fields[2])),
        XspicePort::Analog(normalize_pspice_u_node(&fields[3])),
        XspicePort::AnalogVector(
            pins[..3]
                .iter()
                .map(|pin| normalize_pspice_u_node(pin))
                .collect(),
        ),
        XspicePort::Conductance(normalize_pspice_u_node(&pins[3])),
        XspicePort::Conductance(normalize_pspice_u_node(&pins[4])),
    ];
    push_pspice_u_xspice_element_with_params(
        elements,
        name.to_string(),
        "d_add",
        ports,
        instance_params,
        Some(pspice_u_timing),
    );
    Ok(())
}

fn parse_pspice_u_add_ic_params(
    tokens: &[String],
    name: &str,
    line_num: usize,
) -> Result<Vec<(String, Value)>, ParseError> {
    let mut values = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        let Some((key, raw_value)) = token.split_once('=') else {
            index += 1;
            continue;
        };
        let key = key.trim().to_ascii_uppercase();
        let raw_value = raw_value.trim();
        match key.as_str() {
            "IC" => {
                let mut parts = raw_value.split(',').map(str::trim).collect::<Vec<_>>();
                if parts.len() == 1 && index + 1 < tokens.len() && !tokens[index + 1].contains('=')
                {
                    parts.push(tokens[index + 1].trim());
                    index += 1;
                }
                if parts.len() != 2 {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "PSpice ADD U-device '{}' IC= requires exactly two output states",
                            name
                        ),
                    });
                }
                values.push((
                    "ic_sum".to_string(),
                    parse_pspice_u_add_ic_value(parts[0], name, line_num)?,
                ));
                values.push((
                    "ic_carry".to_string(),
                    parse_pspice_u_add_ic_value(parts[1], name, line_num)?,
                ));
            }
            "IC1" | "IC2" => {
                let parameter = if key == "IC1" { "ic_sum" } else { "ic_carry" };
                values.push((
                    parameter.to_string(),
                    parse_pspice_u_add_ic_value(raw_value, name, line_num)?,
                ));
            }
            _ => {}
        }
        index += 1;
    }
    Ok(values)
}

fn parse_pspice_u_add_ic_value(
    raw: &str,
    name: &str,
    line_num: usize,
) -> Result<Value, ParseError> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "FALSE" | "LOW" | "0" => Ok(0.0),
        "TRUE" | "HIGH" | "1" => Ok(1.0),
        _ => Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice ADD U-device '{}' IC state '{}' is not TRUE/FALSE",
                name,
                raw.trim()
            ),
        }),
    }
}

fn join_split_pspice_u_type_dimensions(fields: &mut Vec<String>) {
    if fields.len() <= 2 || !fields[1].contains('(') || fields[1].contains(')') {
        return;
    }

    let mut joined = fields[1].clone();
    let mut consumed = 0usize;
    for field in fields.iter().skip(2) {
        joined.push(',');
        joined.push_str(field);
        consumed += 1;
        if field.contains(')') {
            break;
        }
    }

    if !joined.contains(')') {
        return;
    }

    fields[1] = joined;
    for _ in 0..consumed {
        fields.remove(2);
    }
}

fn parse_pspice_simple_u_gate_instance(
    name: &str,
    fields: &[String],
    gate: PspiceSimpleUGate,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let pins = &fields[4..]; // fields[2] and fields[3] are DPWR/DGND pins.
    if pins.len() < gate.input_count + 1 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' requires {} input pin(s) and one output pin",
                name, fields[1], gate.input_count
            ),
        });
    }

    let output = normalize_pspice_u_node(&pins[gate.input_count]);
    let ports = if gate.input_count == 1 {
        vec![
            XspicePort::Digital(normalize_pspice_u_node(&pins[0])),
            XspicePort::Digital(output),
        ]
    } else {
        vec![
            XspicePort::DigitalVector(
                pins[..gate.input_count]
                    .iter()
                    .map(|pin| normalize_pspice_u_node(pin))
                    .collect(),
            ),
            XspicePort::Digital(output),
        ]
    };

    let pspice_u_timing = pins
        .get(gate.input_count + 1)
        .and_then(|token| pspice_u_timing_from_token(token, fields, params, line_num));

    // Xyce's generic U-gates accept a scalar IC/IC1 instance parameter.  U
    // devices are also valid inside subcircuits, so a formal such as
    // `ic=valx` must survive parsing until the subcircuit instance scope is
    // available.  Preserve unresolved values as XSPICE expression parameters
    // instead of silently dropping them.
    let timing_field = gate.input_count + 1;
    let parameter_start = if pins
        .get(timing_field)
        .and_then(|token| pspice_u_timing_model_token(token))
        .is_some()
    {
        timing_field + 1
    } else {
        timing_field
    };
    let mut instance_params = Vec::new();
    let mut expr_params = Vec::new();
    for field in pins.iter().skip(parameter_start) {
        let Some((raw_name, raw_value)) = field.split_once('=') else {
            continue;
        };
        if !matches!(raw_name.trim().to_ascii_uppercase().as_str(), "IC" | "IC1") {
            continue;
        }
        let (resolved, deferred) = parse_pspice_u_gate_ic_value(
            raw_value,
            params,
            defer_simple_param_refs,
            name,
            line_num,
        )?;
        if let Some(value) = resolved {
            instance_params.push(("ic".to_string(), value));
        }
        if let Some(expression) = deferred {
            expr_params.push(("ic".to_string(), expression));
        }
    }

    elements.push(Element {
        name: name.to_string(),
        kind: ElementKind::Xspice {
            model: gate.xspice_model.to_string(),
            pspice_u_timing,
            ports,
            params: instance_params,
            expr_params,
            string_params: Vec::new(),
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: Vec::new(),
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

fn parse_pspice_u_gate_ic_value(
    raw_value: &str,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    name: &str,
    line_num: usize,
) -> Result<(Option<Value>, Option<String>), ParseError> {
    parse_digital_gate_ic_value(
        raw_value,
        params,
        defer_simple_param_refs,
        "PSpice U-device",
        name,
        line_num,
    )
}

/// Parse a scalar digital-gate initial condition without prematurely binding
/// subcircuit formals to their definition defaults.
///
/// Both PSpice U gates and Xyce's legacy Y gates permit `IC=<formal>` inside a
/// parameterized subcircuit.  At definition time the formal's default is
/// visible, but the authoritative value belongs to the eventual instance
/// scope.  Returning it through `expr_params` lets the ordinary XSPICE
/// flattener resolve it once that scope exists.
fn parse_digital_gate_ic_value(
    raw_value: &str,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    device_family: &str,
    name: &str,
    line_num: usize,
) -> Result<(Option<Value>, Option<String>), ParseError> {
    let expression = strip_wrapping_expression_delimiters(raw_value).trim();
    let upper = expression.to_ascii_uppercase();
    if matches!(upper.as_str(), "FALSE" | "LOW") {
        return Ok((Some(0.0), None));
    }
    if matches!(upper.as_str(), "TRUE" | "HIGH") {
        return Ok((Some(1.0), None));
    }

    if !defer_simple_param_refs && let Some(value) = params.get(expression) {
        return Ok((Some(value), None));
    }

    match parse_parametric_field_value(expression, params) {
        // A resolved literal is independent of the subcircuit scope and
        // remains safe to materialize at parse time.
        ParametricValue::Resolved(value) => Ok((Some(value), None)),
        ParametricValue::Expression(expression) => Ok((None, Some(expression))),
        ParametricValue::String(_)
        | ParametricValue::StringExpression(_)
        | ParametricValue::Array(_) => Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "{device_family} '{name}' IC parameter requires a numeric or logic-state value"
            ),
        }),
    }
}

fn parse_pspice_u_sequential_ic_params(
    tokens: &[String],
    name: &str,
    line_num: usize,
    params: &ParamContext,
) -> Result<Vec<(String, Value)>, ParseError> {
    let mut values = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        index += 1;
        let Some((raw_name, raw_value)) = token.split_once('=') else {
            continue;
        };
        let key = raw_name.trim().to_ascii_uppercase();
        let canonical: &[&str] = match key.as_str() {
            // Xyce's IC is a two-element vector, IC=<Q>,<QBAR>
            // (N_DEV_Digital.C: makeVector("IC", 2)); one value sets Q only.
            "IC" => &["ic1", "ic2"],
            "IC1" => &["ic1"],
            "IC2" => &["ic2"],
            _ => continue,
        };
        let mut parts = raw_value
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        // The card's commas may already have split the vector into fields.
        if canonical.len() == 2
            && parts.len() == 1
            && let Some(next) = tokens.get(index).filter(|next| !next.contains('='))
        {
            parts.push(next.trim());
            index += 1;
        }
        if parts.is_empty() || parts.len() > canonical.len() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "PSpice sequential U-device '{}' {}= takes {} output state{}, found '{}'",
                    name,
                    key,
                    canonical.len(),
                    if canonical.len() == 1 { "" } else { "s" },
                    raw_value.trim()
                ),
            });
        }
        for (canonical, raw_part) in canonical.iter().zip(parts) {
            let expression = strip_wrapping_expression_delimiters(raw_part).trim();
            let upper = expression.to_ascii_uppercase();
            let value = match upper.as_str() {
                "FALSE" | "LOW" => 0.0,
                "TRUE" | "HIGH" => 1.0,
                _ => params
                    .get(expression)
                    .or_else(|| crate::netlist::lexer::parse_spice_value(expression).ok())
                    .ok_or_else(|| ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "PSpice sequential U-device '{}' IC parameter '{}' requires a finite numeric or logic-state value",
                            name, raw_part
                        ),
                    })?,
            };
            if !value.is_finite() {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "PSpice sequential U-device '{}' IC parameter '{}' is not finite",
                        name, raw_part
                    ),
                });
            }
            values.push((canonical.to_string(), value));
        }
    }
    Ok(values)
}

fn parse_pspice_u_constraint(
    name: &str,
    fields: &[String],
    count: Option<usize>,
    line: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let Some(input_count) = count else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice CONSTRAINT U-device '{}' requires a monitored pin count",
                name
            ),
        });
    };
    if input_count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice CONSTRAINT U-device '{}' requires at least one monitored pin",
                name
            ),
        });
    }

    let section_index = pspice_u_first_behavior_section_field(fields).unwrap_or(fields.len());
    let pins = &fields[4..section_index];
    let required = input_count
        .checked_add(1)
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice CONSTRAINT U-device '{}' is too large", name),
        })?;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice CONSTRAINT U-device '{}' requires {} monitored pin(s) and an I/O model",
                name, input_count
            ),
        });
    }

    for pin in &pins[..input_count] {
        if pspice_u_is_no_connect(pin) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "PSpice CONSTRAINT U-device '{}' cannot monitor {}",
                    name, pin
                ),
            });
        }
    }
    let io_model = pspice_u_timing_model_token(&pins[input_count]);
    if io_model.is_none() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice CONSTRAINT U-device '{}' requires an I/O model after monitored pins",
                name
            ),
        });
    }

    let mut inputs = Vec::with_capacity(input_count);
    for pin in &pins[..input_count] {
        inputs.push(pspice_u_required_digital_node(
            pin,
            "CONSTRAINT input",
            fields,
            line_num,
            elements,
        )?);
    }
    let timing = pspice_u_device_record(io_model, &fields[..section_index], params, line_num);
    let device = pspice_u_generated_hdl(
        name,
        "CONSTRAINT",
        pspice_hdl::Pins::Constraint { inputs: &inputs },
        line,
        line_num,
        timing,
        params,
    )?;
    elements.extend(device);
    Ok(())
}

/// The Verilog module a CONSTRAINT or PINDLY device's sections describe,
/// instanced on the device's nodes under its name, so `%m` names the device;
/// `None` for a CONSTRAINT with nothing to check. The parse's last pass
/// loads each module once and gives a module with a delay selection its
/// `MODE`.
fn pspice_u_generated_hdl(
    name: &str,
    kind: &str,
    pins: pspice_hdl::Pins<'_>,
    line: &str,
    line_num: usize,
    timing: PspiceUTiming,
    params: &ParamContext,
) -> Result<Option<Element>, ParseError> {
    let sections = pspice_u_sections_text(line);
    if sections.trim().is_empty() && matches!(pins, pspice_hdl::Pins::Constraint { .. }) {
        return Ok(None);
    }
    let evaluate = |text: &str| {
        parse_numeric_field_value(text, params, line_num).map_err(|error| match error {
            ParseError::Syntax { message, .. } => message,
            other => other.to_string(),
        })
    };
    // A DELAY's unspecified values are estimated as a timing model's are; one
    // with none given is no delay.
    let resolve = |[minimum, typical, maximum]: [Option<Value>; 3]| {
        [
            PspiceUTimingMode::Min,
            PspiceUTimingMode::Typ,
            PspiceUTimingMode::Max,
        ]
        .map(|mode| {
            pspice_delay_choice(typical, minimum, maximum, mode, |low, high| {
                (low + high) / 2.0
            })
            .unwrap_or(0.0)
        })
    };
    let generated =
        pspice_hdl::generate(pins, sections, &evaluate, &resolve).map_err(|message| {
            ParseError::Syntax {
                line: line_num,
                message: format!("PSpice {kind} U-device '{name}' {message}"),
            }
        })?;
    Ok(Some(Element {
        name: name.to_string(),
        kind: ElementKind::Subcircuit {
            subckt_name: generated.module.clone(),
            params: Vec::new(),
        },
        nodes: generated.ports.clone(),
        provenance: ElementProvenance::GeneratedPspiceHdl(Box::new(PspiceHdlDevice {
            module: generated.module,
            source: generated.source.into(),
            // The line's file is set where the line is read.
            card: NetlistSourceLocation::in_memory(line_num),
            nodes: generated.ports,
            takes_delay_mode: generated.takes_delay_mode,
            timing,
            ports: generated.directions,
            ram_write_checks: None,
        })),
    }))
}

/// A U line's text from its first section marker on.
fn pspice_u_sections_text(line: &str) -> &str {
    const MARKERS: [&str; 7] = [
        "BOOLEAN:",
        "FREQ:",
        "GENERAL:",
        "PINDLY:",
        "SETUP_HOLD:",
        "TRISTATE:",
        "WIDTH:",
    ];
    let upper = line.to_ascii_uppercase();
    MARKERS
        .iter()
        .filter_map(|marker| {
            upper
                .match_indices(marker)
                .map(|(at, _)| at)
                .find(|&at| at == 0 || upper.as_bytes()[at - 1].is_ascii_whitespace())
        })
        .min()
        .map_or("", |start| &line[start..])
}

fn parse_pspice_u_dff(
    name: &str,
    fields: &[String],
    count: usize,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    if count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' requires at least one DFF",
                name, fields[1]
            ),
        });
    }

    let pins = &fields[4..];
    let required = 3 + count * 3 + 1;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice DFF U-device '{}' requires PREBAR, CLRBAR, CLK, {} D input(s), {} Q output(s), {} QBAR output(s), and a timing model",
                name, count, count, count
            ),
        });
    }

    let prebar = pspice_u_active_low_control_port(&pins[0], elements);
    let clrbar = pspice_u_active_low_control_port(&pins[1], elements);
    let clk = pspice_u_required_digital_port(&pins[2], "clock", fields, line_num, elements)?;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);
    let instance_params =
        parse_pspice_u_sequential_ic_params(&pins[required..], name, line_num, params)?;
    let d_offset = 3;
    let q_offset = d_offset + count;
    let qb_offset = q_offset + count;

    for index in 0..count {
        let data = pspice_u_required_digital_port(
            &pins[d_offset + index],
            "D input",
            fields,
            line_num,
            elements,
        )?;
        let q = pspice_u_nullable_output_port(&pins[q_offset + index]);
        let qb = pspice_u_nullable_output_port(&pins[qb_offset + index]);
        let instance_name = pspice_u_lowered_instance_name(name, count, index);
        let ports = vec![data, clk.clone(), prebar.clone(), clrbar.clone(), q, qb];
        push_pspice_u_xspice_element_with_params(
            elements,
            instance_name,
            "d_dff",
            ports,
            instance_params.clone(),
            pspice_u_timing.clone(),
        );
    }

    Ok(())
}

fn parse_pspice_u_tff(
    name: &str,
    fields: &[String],
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let pins = &fields[4..];
    let required = 5;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice TFF U-device '{}' requires T input, CLK input, Q output, QBAR output, and a timing model",
                name
            ),
        });
    }

    let dpwr = XspicePort::Analog(normalize_pspice_u_node(&fields[2]));
    let dgnd = XspicePort::Analog(normalize_pspice_u_node(&fields[3]));
    let toggle = pspice_u_required_digital_port(&pins[0], "T input", fields, line_num, elements)?;
    let clock = pspice_u_required_digital_port(&pins[1], "clock", fields, line_num, elements)?;
    let output = pspice_u_nullable_conductance_output_port(&pins[2]);
    let inverted_output = pspice_u_nullable_conductance_output_port(&pins[3]);
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);
    let instance_params =
        parse_pspice_u_sequential_ic_params(&pins[required..], name, line_num, params)?;
    push_pspice_u_xspice_element_with_params(
        elements,
        name.to_string(),
        "xyce_d_tff",
        vec![dpwr, dgnd, toggle, clock, output, inverted_output],
        instance_params,
        pspice_u_timing,
    );

    Ok(())
}

fn parse_pspice_u_vector_gate_array(
    name: &str,
    fields: &[String],
    shape: Option<(usize, usize)>,
    model: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let Some((input_count, gate_count)) = shape else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice vector gate array '{}' requires valid type dimensions",
                name
            ),
        });
    };
    if input_count < 2 || gate_count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice vector gate array '{}' requires at least two inputs and one gate",
                name
            ),
        });
    }

    let input_total = input_count
        .checked_mul(gate_count)
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice vector gate array '{}' is too large", name),
        })?;
    let required = input_total
        .checked_add(gate_count)
        .and_then(|count| count.checked_add(1))
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice vector gate array '{}' is too large", name),
        })?;

    let pins = &fields[4..];
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice vector gate array '{}' requires {} input pin(s), {} output pin(s), and a timing model",
                name, input_total, gate_count
            ),
        });
    }

    let output_offset = input_total;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);
    for gate_index in 0..gate_count {
        let input_start = gate_index * input_count;
        let inputs = pins[input_start..input_start + input_count]
            .iter()
            .map(|pin| {
                pspice_u_required_digital_node(pin, "gate input", fields, line_num, elements)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let output = pspice_u_required_digital_port(
            &pins[output_offset + gate_index],
            "gate output",
            fields,
            line_num,
            elements,
        )?;
        let instance_name = pspice_u_lowered_instance_name(name, gate_count, gate_index);
        push_pspice_u_xspice_element_with_timing(
            elements,
            instance_name,
            model,
            vec![XspicePort::DigitalVector(inputs), output],
            pspice_u_timing.clone(),
        );
    }

    Ok(())
}

fn parse_pspice_u_unary_gate_array(
    name: &str,
    fields: &[String],
    count: usize,
    model: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    if count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' requires at least one unary gate",
                name, fields[1]
            ),
        });
    }

    let pins = &fields[4..];
    let required = count * 2 + 1;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice unary gate array '{}' requires {} input pin(s), {} output pin(s), and a timing model",
                name, count, count
            ),
        });
    }

    let output_offset = count;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);
    for index in 0..count {
        let input =
            pspice_u_required_digital_port(&pins[index], "gate input", fields, line_num, elements)?;
        let output = pspice_u_required_digital_port(
            &pins[output_offset + index],
            "gate output",
            fields,
            line_num,
            elements,
        )?;
        let instance_name = pspice_u_lowered_instance_name(name, count, index);
        push_pspice_u_xspice_element_with_timing(
            elements,
            instance_name,
            model,
            vec![input, output],
            pspice_u_timing.clone(),
        );
    }

    Ok(())
}

fn parse_pspice_u_logicexp(
    name: &str,
    fields: &[String],
    shape: Option<(usize, usize)>,
    line: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let Some((input_count, output_count)) = shape else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice LOGICEXP U-device '{}' requires valid dimensions",
                name
            ),
        });
    };
    if output_count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice LOGICEXP U-device '{}' requires at least one output",
                name
            ),
        });
    }

    let Some(logic_index) = fields
        .iter()
        .position(|field| field.eq_ignore_ascii_case("LOGIC:"))
    else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice LOGICEXP U-device '{}' requires a LOGIC: section",
                name
            ),
        });
    };

    let pins = &fields[4..logic_index];
    let required = input_count
        .checked_add(output_count)
        .and_then(|count| count.checked_add(1))
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice LOGICEXP U-device '{}' is too large", name),
        })?;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice LOGICEXP U-device '{}' requires {} input pin(s), {} output pin(s), and a timing model",
                name, input_count, output_count
            ),
        });
    }

    for pin in &pins[..input_count] {
        pspice_u_required_digital_node(pin, "LOGICEXP input", fields, line_num, elements)?;
    }
    for pin in &pins[input_count..input_count + output_count] {
        pspice_u_required_digital_port(pin, "LOGICEXP output", fields, line_num, elements)?;
    }

    let logic_section = pspice_u_logicexp_section(line).ok_or_else(|| ParseError::Syntax {
        line: line_num,
        message: format!(
            "PSpice LOGICEXP U-device '{}' requires a LOGIC: section",
            name
        ),
    })?;
    let statements = PspiceLogicexpParser::new(logic_section, line_num).parse_statements()?;
    if statements.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice LOGICEXP U-device '{}' requires at least one assignment",
                name
            ),
        });
    }

    let record = pspice_u_device_record(
        pins.get(required)
            .and_then(|field| pspice_u_timing_model_token(field)),
        &fields[..logic_index],
        params,
        line_num,
    );
    let first = elements.len();
    let mut lowerer = PspiceLogicexpLowerer::new(name, elements);
    for statement in statements {
        let target = normalize_pspice_u_node(&statement.output);
        lowerer.lower_to_target(&statement.expr, target);
    }
    for element in &mut elements[first..] {
        if let ElementKind::Xspice {
            model,
            pspice_u_timing,
            ..
        } = &mut element.kind
            && !matches!(model.as_str(), "d_pullup" | "d_pulldown")
        {
            *pspice_u_timing = Some(record.clone());
        }
    }

    Ok(())
}

fn pspice_u_logicexp_section(line: &str) -> Option<&str> {
    let upper = line.to_ascii_uppercase();
    let index = upper.find("LOGIC:")?;
    Some(&line[index + "LOGIC:".len()..])
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PspiceLogicexpStatement {
    output: String,
    expr: PspiceLogicexpExpr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PspiceLogicexpExpr {
    Ident(String),
    Not(Box<PspiceLogicexpExpr>),
    Binary {
        op: PspiceLogicexpOp,
        left: Box<PspiceLogicexpExpr>,
        right: Box<PspiceLogicexpExpr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PspiceLogicexpOp {
    And,
    Xor,
    Or,
}

struct PspiceLogicexpParser<'a> {
    input: &'a str,
    pos: usize,
    line_num: usize,
}

impl<'a> PspiceLogicexpParser<'a> {
    fn new(input: &'a str, line_num: usize) -> Self {
        Self {
            input,
            pos: 0,
            line_num,
        }
    }

    fn parse_statements(mut self) -> Result<Vec<PspiceLogicexpStatement>, ParseError> {
        let mut statements = Vec::new();
        loop {
            self.skip_ws();
            if self.is_eof() {
                break;
            }
            let output = self.parse_ident("LOGICEXP assignment output")?;
            self.skip_ws();
            self.expect_char('=')?;
            self.skip_ws();
            self.expect_char('{')?;
            let expr = self.parse_expr()?;
            self.skip_ws();
            self.expect_char('}')?;
            statements.push(PspiceLogicexpStatement { output, expr });
        }
        Ok(statements)
    }

    fn parse_expr(&mut self) -> Result<PspiceLogicexpExpr, ParseError> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<PspiceLogicexpExpr, ParseError> {
        let mut expr = self.parse_xor()?;
        loop {
            self.skip_ws();
            if !self.consume_char('|') {
                break;
            }
            let right = self.parse_xor()?;
            expr = PspiceLogicexpExpr::Binary {
                op: PspiceLogicexpOp::Or,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_xor(&mut self) -> Result<PspiceLogicexpExpr, ParseError> {
        let mut expr = self.parse_and()?;
        loop {
            self.skip_ws();
            if !self.consume_char('^') {
                break;
            }
            let right = self.parse_and()?;
            expr = PspiceLogicexpExpr::Binary {
                op: PspiceLogicexpOp::Xor,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_and(&mut self) -> Result<PspiceLogicexpExpr, ParseError> {
        let mut expr = self.parse_unary()?;
        loop {
            self.skip_ws();
            if !self.consume_char('&') {
                break;
            }
            let right = self.parse_unary()?;
            expr = PspiceLogicexpExpr::Binary {
                op: PspiceLogicexpOp::And,
                left: Box::new(expr),
                right: Box::new(right),
            };
        }
        Ok(expr)
    }

    fn parse_unary(&mut self) -> Result<PspiceLogicexpExpr, ParseError> {
        self.skip_ws();
        if self.consume_char('~') {
            let expr = self.parse_unary()?;
            return Ok(PspiceLogicexpExpr::Not(Box::new(expr)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<PspiceLogicexpExpr, ParseError> {
        self.skip_ws();
        if self.consume_char('(') {
            let expr = self.parse_expr()?;
            self.skip_ws();
            self.expect_char(')')?;
            return Ok(expr);
        }
        Ok(PspiceLogicexpExpr::Ident(
            self.parse_ident("LOGICEXP expression input")?,
        ))
    }

    fn parse_ident(&mut self, role: &str) -> Result<String, ParseError> {
        self.skip_ws();
        let start = self.pos;
        let Some(ch) = self.peek_char() else {
            return self.error(format!("expected {role}"));
        };
        if !pspice_logicexp_ident_start(ch) {
            return self.error(format!("expected {role}"));
        }
        self.pos += ch.len_utf8();
        while let Some(ch) = self.peek_char() {
            if !pspice_logicexp_ident_continue(ch) {
                break;
            }
            self.pos += ch.len_utf8();
        }
        Ok(self.input[start..self.pos].to_string())
    }

    fn expect_char(&mut self, expected: char) -> Result<(), ParseError> {
        self.skip_ws();
        if self.consume_char(expected) {
            Ok(())
        } else {
            self.error(format!("expected '{expected}' in LOGICEXP section"))
        }
    }

    fn consume_char(&mut self, expected: char) -> bool {
        if self.peek_char() == Some(expected) {
            self.pos += expected.len_utf8();
            true
        } else {
            false
        }
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek_char() {
            if !ch.is_whitespace() {
                break;
            }
            self.pos += ch.len_utf8();
        }
    }

    fn peek_char(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.input.len()
    }

    fn error<T>(&self, message: String) -> Result<T, ParseError> {
        Err(ParseError::Syntax {
            line: self.line_num,
            message,
        })
    }
}

fn pspice_logicexp_ident_start(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '/' | '-' | '$')
}

fn pspice_logicexp_ident_continue(ch: char) -> bool {
    pspice_logicexp_ident_start(ch) || ch == '+'
}

struct PspiceLogicexpLowerer<'a> {
    owner: &'a str,
    elements: &'a mut Vec<Element>,
    next_gate: usize,
}

impl<'a> PspiceLogicexpLowerer<'a> {
    fn new(owner: &'a str, elements: &'a mut Vec<Element>) -> Self {
        Self {
            owner,
            elements,
            next_gate: 0,
        }
    }

    fn lower_to_target(&mut self, expr: &PspiceLogicexpExpr, target: String) -> String {
        self.lower_expr(expr, Some(target))
    }

    fn lower_expr(&mut self, expr: &PspiceLogicexpExpr, target: Option<String>) -> String {
        match expr {
            PspiceLogicexpExpr::Ident(raw) => {
                let node = normalize_pspice_u_node(raw);
                ensure_pspice_u_constant_driver(raw, self.elements);
                if let Some(target) = target {
                    if node.eq_ignore_ascii_case(&target) {
                        node
                    } else {
                        self.push_scalar_gate("d_buffer", node, target)
                    }
                } else {
                    node
                }
            }
            PspiceLogicexpExpr::Not(inner) => {
                if let PspiceLogicexpExpr::Not(double_inner) = inner.as_ref() {
                    return self.lower_expr(double_inner, target);
                }
                if let PspiceLogicexpExpr::Binary { op, .. } = inner.as_ref() {
                    return self.lower_binary(inner, *op, true, target);
                }
                let input = self.lower_expr(inner, None);
                let output = target.unwrap_or_else(|| self.next_connector("LOGIC"));
                self.push_scalar_gate("d_inverter", input, output)
            }
            PspiceLogicexpExpr::Binary { op, .. } => self.lower_binary(expr, *op, false, target),
        }
    }

    fn lower_binary(
        &mut self,
        expr: &PspiceLogicexpExpr,
        op: PspiceLogicexpOp,
        inverted: bool,
        target: Option<String>,
    ) -> String {
        let mut operands = Vec::new();
        collect_pspice_logicexp_operands(expr, op, &mut operands);
        let inputs = operands
            .into_iter()
            .map(|operand| self.lower_expr(operand, None))
            .collect::<Vec<_>>();
        let output = target.unwrap_or_else(|| self.next_connector("LOGIC"));
        let model = pspice_logicexp_gate_model(op, inverted);
        self.push_vector_gate(model, inputs, output)
    }

    fn push_scalar_gate(&mut self, model: &str, input: String, output: String) -> String {
        let name = self.next_gate_name();
        push_pspice_u_xspice_element_with_params(
            self.elements,
            name,
            model,
            vec![
                XspicePort::Digital(input),
                XspicePort::Digital(output.clone()),
            ],
            pspice_u_zero_gate_delay_params(),
            None,
        );
        output
    }

    fn push_vector_gate(&mut self, model: &str, inputs: Vec<String>, output: String) -> String {
        let name = self.next_gate_name();
        push_pspice_u_xspice_element_with_params(
            self.elements,
            name,
            model,
            vec![
                XspicePort::DigitalVector(inputs),
                XspicePort::Digital(output.clone()),
            ],
            pspice_u_zero_gate_delay_params(),
            None,
        );
        output
    }

    fn next_gate_name(&mut self) -> String {
        let name = format!("{}__LOGIC_{}", self.owner, self.next_gate);
        self.next_gate += 1;
        name
    }

    fn next_connector(&mut self, suffix: &str) -> String {
        pspice_u_internal_connector_name_with_suffix(
            &format!("{}_{}", self.owner, self.next_gate),
            suffix,
        )
    }
}

fn collect_pspice_logicexp_operands<'a>(
    expr: &'a PspiceLogicexpExpr,
    op: PspiceLogicexpOp,
    operands: &mut Vec<&'a PspiceLogicexpExpr>,
) {
    if let PspiceLogicexpExpr::Binary {
        op: expr_op,
        left,
        right,
    } = expr
        && *expr_op == op
    {
        collect_pspice_logicexp_operands(left, op, operands);
        collect_pspice_logicexp_operands(right, op, operands);
        return;
    }
    operands.push(expr);
}

fn pspice_logicexp_gate_model(op: PspiceLogicexpOp, inverted: bool) -> &'static str {
    match (op, inverted) {
        (PspiceLogicexpOp::And, false) => "d_and",
        (PspiceLogicexpOp::And, true) => "d_nand",
        (PspiceLogicexpOp::Or, false) => "d_or",
        (PspiceLogicexpOp::Or, true) => "d_nor",
        (PspiceLogicexpOp::Xor, false) => "d_xor",
        (PspiceLogicexpOp::Xor, true) => "d_xnor",
    }
}

fn parse_pspice_u_tristate_vector_gate_array(
    name: &str,
    fields: &[String],
    shape: Option<(usize, usize)>,
    primary_model: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let Some((input_count, gate_count)) = shape else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice tri-state vector U-device '{}' requires valid type dimensions",
                name
            ),
        });
    };
    if input_count < 2 || gate_count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice tri-state vector U-device '{}' requires at least two inputs and one gate",
                name
            ),
        });
    }

    let input_total = input_count
        .checked_mul(gate_count)
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice tri-state vector U-device '{}' is too large", name),
        })?;
    let required = input_total
        .checked_add(1)
        .and_then(|count| count.checked_add(gate_count))
        .and_then(|count| count.checked_add(1))
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice tri-state vector U-device '{}' is too large", name),
        })?;

    let pins = &fields[4..];
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice tri-state vector U-device '{}' requires {} input pin(s), one enable pin, {} output pin(s), and a timing model",
                name, input_total, gate_count
            ),
        });
    }

    let enable =
        pspice_u_required_digital_port(&pins[input_total], "enable", fields, line_num, elements)?;
    let output_offset = input_total + 1;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);

    for gate_index in 0..gate_count {
        let input_start = gate_index * input_count;
        let inputs = pins[input_start..input_start + input_count]
            .iter()
            .map(|pin| {
                pspice_u_required_digital_node(pin, "gate input", fields, line_num, elements)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let output = pspice_u_required_digital_port(
            &pins[output_offset + gate_index],
            "tri-state output",
            fields,
            line_num,
            elements,
        )?;
        let instance_name = pspice_u_lowered_instance_name(name, gate_count, gate_index);
        push_pspice_u_tristate_vector_gate(
            elements,
            &instance_name,
            primary_model,
            inputs,
            enable.clone(),
            output,
            pspice_u_timing.clone(),
        );
    }

    Ok(())
}

fn parse_pspice_u_pindly(
    name: &str,
    fields: &[String],
    shape: Option<(usize, usize, usize)>,
    line: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let Some((io_count, enable_count, reference_count)) = shape else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice PINDLY U-device '{}' requires valid dimensions",
                name
            ),
        });
    };
    if io_count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice PINDLY U-device '{}' requires at least one delayed output",
                name
            ),
        });
    }

    let section_index = pspice_u_first_behavior_section_field(fields).unwrap_or(fields.len());
    let pins = &fields[4..section_index];
    let required = io_count
        .checked_add(enable_count)
        .and_then(|count| count.checked_add(reference_count))
        .and_then(|count| count.checked_add(io_count))
        .and_then(|count| count.checked_add(1))
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice PINDLY U-device '{}' is too large", name),
        })?;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice PINDLY U-device '{}' requires {} input pin(s), {} enable pin(s), {} reference pin(s), {} output pin(s), and an I/O model",
                name, io_count, enable_count, reference_count, io_count
            ),
        });
    }

    let enable_offset = io_count;
    let reference_offset = enable_offset + enable_count;
    let output_offset = reference_offset + reference_count;
    let mut nodes = Vec::with_capacity(output_offset + io_count);
    for (index, pin) in pins[..output_offset + io_count].iter().enumerate() {
        let role = if index < enable_offset {
            "PINDLY input"
        } else if index < reference_offset {
            "PINDLY enable"
        } else if index < output_offset {
            "PINDLY reference"
        } else {
            "PINDLY output"
        };
        nodes.push(pspice_u_required_digital_node(
            pin, role, fields, line_num, elements,
        )?);
    }
    let (inputs, rest) = nodes.split_at(io_count);
    let (enables, rest) = rest.split_at(enable_count);
    let (references, outputs) = rest.split_at(reference_count);
    // PINDLY names no timing model: the field before its sections is its I/O
    // model.
    let timing = pspice_u_device_record(
        pspice_u_timing_model_token(&pins[required - 1]),
        &fields[..section_index],
        params,
        line_num,
    );
    let device = pspice_u_generated_hdl(
        name,
        "PINDLY",
        pspice_hdl::Pins::Pindly {
            inputs,
            enables,
            references,
            outputs,
        },
        line,
        line_num,
        timing,
        params,
    )?;
    elements.extend(device);
    Ok(())
}

fn pspice_u_first_behavior_section_field(fields: &[String]) -> Option<usize> {
    fields.iter().position(|field| {
        matches!(
            field.to_ascii_uppercase().as_str(),
            "BOOLEAN:" | "FREQ:" | "GENERAL:" | "PINDLY:" | "SETUP_HOLD:" | "TRISTATE:" | "WIDTH:"
        )
    })
}

fn pspice_u_delay_select(
    fields: &[String],
    section_index: usize,
    params: &ParamContext,
    line_num: usize,
) -> PspiceDelaySelect {
    let Some(raw_value) = pspice_u_assignment_value(fields, section_index, "MNTYMXDLY") else {
        return PspiceDelaySelect::Circuit;
    };
    let Ok(value) = parse_numeric_field_value(raw_value, params, line_num) else {
        return PspiceDelaySelect::Circuit;
    };

    // PSpice's delay selector: 1 minimum, 2 typical, 3 maximum, 4 worst case
    // and 0 the circuit's `DIGMNTYMX`. A value PSpice does not define reads
    // as 0.
    match value.round() as i64 {
        1 => PspiceDelaySelect::Delay(PspiceUTimingMode::Min),
        2 => PspiceDelaySelect::Delay(PspiceUTimingMode::Typ),
        3 => PspiceDelaySelect::Delay(PspiceUTimingMode::Max),
        4 => PspiceDelaySelect::WorstCase,
        _ => PspiceDelaySelect::Circuit,
    }
}

/// Shared by the `DIGMNTYMX` and `MNTYMXDLY` warnings.
pub(in crate::netlist::parser) const PSPICE_WORST_CASE_TIMING_CODE: &str =
    "pspice-worst-case-timing";

/// Whether the elements one U line lowered to ask for PSpice's worst-case
/// timing.
pub(super) fn pspice_u_asks_worst_case(elements: &[Element]) -> bool {
    elements.iter().any(|element| {
        let timing = match (&element.kind, &element.provenance) {
            (
                ElementKind::Xspice {
                    pspice_u_timing: Some(timing),
                    ..
                },
                _,
            ) => timing,
            // A module without delays has no timing to select.
            (_, ElementProvenance::GeneratedPspiceHdl(device)) if device.takes_delay_mode => {
                &device.timing
            }
            _ => return false,
        };
        timing.delay_select == PspiceDelaySelect::WorstCase
    })
}

fn pspice_u_assignment_value<'a>(
    fields: &'a [String],
    section_index: usize,
    name: &str,
) -> Option<&'a str> {
    let limit = section_index.min(fields.len());
    let mut index = 0usize;
    while index < limit {
        let field = fields[index].trim();
        if let Some((lhs, rhs)) = field.split_once('=') {
            if lhs.trim().eq_ignore_ascii_case(name) && !rhs.trim().is_empty() {
                return Some(rhs.trim());
            }
        } else if field.eq_ignore_ascii_case(name) {
            let mut value_index = index + 1;
            if value_index < limit && fields[value_index].trim() == "=" {
                value_index += 1;
            }
            if value_index < limit {
                return Some(fields[value_index].trim());
            }
        }
        index += 1;
    }
    None
}

fn parse_pspice_u_compound_gate(
    name: &str,
    fields: &[String],
    shape: Option<(usize, usize)>,
    models: PspiceUGateModels<'_>,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let PspiceUGateModels {
        term_model,
        output_model,
        ignored_constant,
    } = models;
    let Some((input_count, term_count)) = shape else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice compound U-device '{}' requires valid type dimensions",
                name
            ),
        });
    };
    if input_count < 2 || term_count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice compound U-device '{}' requires at least two inputs per term and one term",
                name
            ),
        });
    }

    let input_total = input_count
        .checked_mul(term_count)
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice compound U-device '{}' is too large", name),
        })?;
    let required = input_total
        .checked_add(2)
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("PSpice compound U-device '{}' is too large", name),
        })?;

    let pins = &fields[4..];
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice compound U-device '{}' requires {} input pin(s), one output pin, and a timing model",
                name, input_total
            ),
        });
    }

    let output = pspice_u_required_digital_port(
        &pins[input_total],
        "compound output",
        fields,
        line_num,
        elements,
    )?;
    let pspice_u_timing =
        pspice_u_timing_from_token(&pins[input_total + 1], fields, params, line_num);
    let mut term_outputs = Vec::with_capacity(term_count);

    for term_index in 0..term_count {
        let input_start = term_index * input_count;
        let mut kept_inputs = Vec::new();
        for pin in &pins[input_start..input_start + input_count] {
            if pin.trim().eq_ignore_ascii_case(ignored_constant) {
                continue;
            }
            kept_inputs.push(pspice_u_required_digital_node(
                pin,
                "compound input",
                fields,
                line_num,
                elements,
            )?);
        }

        let term_output = match kept_inputs.len() {
            0 => {
                let folded = pspice_u_compound_folded_constant(term_model);
                ensure_pspice_u_constant_driver(folded, elements);
                normalize_pspice_u_node(folded)
            }
            1 => kept_inputs.remove(0),
            _ => {
                let instance_name = pspice_u_lowered_instance_name(name, term_count, term_index);
                let connector = pspice_u_internal_compound_connector_name(&instance_name);
                push_pspice_u_xspice_element_with_params(
                    elements,
                    format!("{instance_name}__GATE"),
                    term_model,
                    vec![
                        XspicePort::DigitalVector(kept_inputs),
                        XspicePort::Digital(connector.clone()),
                    ],
                    pspice_u_zero_gate_delay_params(),
                    None,
                );
                connector
            }
        };
        term_outputs.push(term_output);
    }

    let (final_model, input_port) =
        pspice_u_compound_output_model_and_port(output_model, term_outputs);
    push_pspice_u_xspice_element_with_timing(
        elements,
        name.to_string(),
        final_model,
        vec![input_port, output],
        pspice_u_timing,
    );

    Ok(())
}

fn pspice_u_compound_folded_constant(term_model: &str) -> &'static str {
    if term_model.eq_ignore_ascii_case("d_or") {
        "$D_LO"
    } else {
        "$D_HI"
    }
}

fn pspice_u_compound_output_model_and_port(
    output_model: &str,
    term_outputs: Vec<String>,
) -> (&'static str, XspicePort) {
    if term_outputs.len() == 1 {
        let model = if matches!(
            output_model.to_ascii_lowercase().as_str(),
            "d_nand" | "d_nor"
        ) {
            "d_inverter"
        } else {
            "d_buffer"
        };
        return (model, XspicePort::Digital(term_outputs[0].clone()));
    }

    let model = match output_model.to_ascii_lowercase().as_str() {
        "d_and" => "d_and",
        "d_nand" => "d_nand",
        "d_nor" => "d_nor",
        "d_or" => "d_or",
        _ => "d_or",
    };
    (model, XspicePort::DigitalVector(term_outputs))
}

fn push_pspice_u_tristate_vector_gate(
    elements: &mut Vec<Element>,
    instance_name: &str,
    primary_model: &str,
    inputs: Vec<String>,
    enable: XspicePort,
    output: XspicePort,
    pspice_u_timing: Option<PspiceUTiming>,
) {
    let connector = pspice_u_internal_connector_name(instance_name);
    let primary_name = format!("{instance_name}__GATE");
    push_pspice_u_xspice_element_with_params(
        elements,
        primary_name,
        primary_model,
        vec![
            XspicePort::DigitalVector(inputs),
            XspicePort::Digital(connector.clone()),
        ],
        pspice_u_zero_gate_delay_params(),
        None,
    );
    push_pspice_u_xspice_element_with_timing(
        elements,
        instance_name.to_string(),
        "d_tristate",
        vec![XspicePort::Digital(connector), enable, output],
        pspice_u_timing,
    );
}

fn parse_pspice_u_pull(
    name: &str,
    fields: &[String],
    count: usize,
    model: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<(), ParseError> {
    if count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' requires at least one pull device",
                name, fields[1]
            ),
        });
    }

    let pins = &fields[4..];
    if pins.len() < count {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice pull U-device '{}' requires {} output pin(s)",
                name, count
            ),
        });
    }

    for (index, pin) in pins.iter().take(count).enumerate() {
        let output =
            pspice_u_required_digital_port(pin, "pull output", fields, line_num, elements)?;
        let instance_name = pspice_u_lowered_instance_name(name, count, index);
        push_pspice_u_xspice_element(elements, instance_name, model, vec![output]);
    }

    Ok(())
}

fn parse_pspice_u_dlyline(
    name: &str,
    fields: &[String],
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let pins = &fields[4..];
    if pins.len() < 3 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice DLYLINE U-device '{}' requires input, output, and a timing model",
                name
            ),
        });
    }

    let input =
        pspice_u_required_digital_port(&pins[0], "delay-line input", fields, line_num, elements)?;
    let output =
        pspice_u_required_digital_port(&pins[1], "delay-line output", fields, line_num, elements)?;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[2], fields, params, line_num);
    push_pspice_u_xspice_element_with_timing(
        elements,
        name.to_string(),
        "d_buffer",
        vec![input, output],
        pspice_u_timing,
    );

    Ok(())
}

fn parse_pspice_u_jkff(
    name: &str,
    fields: &[String],
    count: usize,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    if count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' requires at least one JKFF",
                name, fields[1]
            ),
        });
    }

    let pins = &fields[4..];
    let required = 3 + count * 4 + 1;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice JKFF U-device '{}' requires PREBAR, CLRBAR, CLKBAR, {} J input(s), {} K input(s), {} Q output(s), {} QBAR output(s), and a timing model",
                name, count, count, count, count
            ),
        });
    }

    let prebar = pspice_u_active_low_control_port(&pins[0], elements);
    let clrbar = pspice_u_active_low_control_port(&pins[1], elements);
    let clkbar =
        pspice_u_required_inverted_digital_port(&pins[2], "clock", fields, line_num, elements)?;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);
    let instance_params =
        parse_pspice_u_sequential_ic_params(&pins[required..], name, line_num, params)?;
    let j_offset = 3;
    let k_offset = j_offset + count;
    let q_offset = k_offset + count;
    let qb_offset = q_offset + count;

    for index in 0..count {
        let j = pspice_u_required_digital_port(
            &pins[j_offset + index],
            "J input",
            fields,
            line_num,
            elements,
        )?;
        let k = pspice_u_required_digital_port(
            &pins[k_offset + index],
            "K input",
            fields,
            line_num,
            elements,
        )?;
        let q = pspice_u_nullable_output_port(&pins[q_offset + index]);
        let qb = pspice_u_nullable_output_port(&pins[qb_offset + index]);
        let instance_name = pspice_u_lowered_instance_name(name, count, index);
        let ports = vec![j, k, clkbar.clone(), prebar.clone(), clrbar.clone(), q, qb];
        push_pspice_u_xspice_element_with_params(
            elements,
            instance_name,
            "d_jkff",
            ports,
            instance_params.clone(),
            pspice_u_timing.clone(),
        );
    }

    Ok(())
}

fn parse_pspice_u_dlatch(
    name: &str,
    fields: &[String],
    count: usize,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    if count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' requires at least one D latch",
                name, fields[1]
            ),
        });
    }

    let pins = &fields[4..];
    let required = 3 + count * 3 + 1;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice DLTCH U-device '{}' requires PREBAR, CLRBAR, GATE, {} D input(s), {} Q output(s), {} QBAR output(s), and a timing model",
                name, count, count, count
            ),
        });
    }

    let prebar = pspice_u_active_low_control_port(&pins[0], elements);
    let clrbar = pspice_u_active_low_control_port(&pins[1], elements);
    let enable = pspice_u_required_digital_port(&pins[2], "enable", fields, line_num, elements)?;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);
    let instance_params =
        parse_pspice_u_sequential_ic_params(&pins[required..], name, line_num, params)?;
    let d_offset = 3;
    let q_offset = d_offset + count;
    let qb_offset = q_offset + count;

    for index in 0..count {
        let data = pspice_u_required_digital_port(
            &pins[d_offset + index],
            "D input",
            fields,
            line_num,
            elements,
        )?;
        let q = pspice_u_nullable_output_port(&pins[q_offset + index]);
        let qb = pspice_u_nullable_output_port(&pins[qb_offset + index]);
        let instance_name = pspice_u_lowered_instance_name(name, count, index);
        let ports = vec![data, enable.clone(), prebar.clone(), clrbar.clone(), q, qb];
        push_pspice_u_xspice_element_with_params(
            elements,
            instance_name,
            "d_dlatch",
            ports,
            instance_params.clone(),
            pspice_u_timing.clone(),
        );
    }

    Ok(())
}

fn parse_pspice_u_srlatch(
    name: &str,
    fields: &[String],
    count: usize,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    if count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' requires at least one SR latch",
                name, fields[1]
            ),
        });
    }

    let pins = &fields[4..];
    let required = 3 + count * 4 + 1;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice SRFF U-device '{}' requires PREBAR, CLRBAR, GATE, {} S input(s), {} R input(s), {} Q output(s), {} QBAR output(s), and a timing model",
                name, count, count, count, count
            ),
        });
    }

    let prebar = pspice_u_active_low_control_port(&pins[0], elements);
    let clrbar = pspice_u_active_low_control_port(&pins[1], elements);
    let enable = pspice_u_required_digital_port(&pins[2], "enable", fields, line_num, elements)?;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);
    let s_offset = 3;
    let r_offset = s_offset + count;
    let q_offset = r_offset + count;
    let qb_offset = q_offset + count;

    for index in 0..count {
        let set = pspice_u_required_digital_port(
            &pins[s_offset + index],
            "S input",
            fields,
            line_num,
            elements,
        )?;
        let reset = pspice_u_required_digital_port(
            &pins[r_offset + index],
            "R input",
            fields,
            line_num,
            elements,
        )?;
        let q = pspice_u_nullable_output_port(&pins[q_offset + index]);
        let qb = pspice_u_nullable_output_port(&pins[qb_offset + index]);
        let instance_name = pspice_u_lowered_instance_name(name, count, index);
        let ports = vec![
            set,
            reset,
            enable.clone(),
            prebar.clone(),
            clrbar.clone(),
            q,
            qb,
        ];
        push_pspice_u_xspice_element_with_timing(
            elements,
            instance_name,
            "d_srlatch",
            ports,
            pspice_u_timing.clone(),
        );
    }

    Ok(())
}

fn parse_pspice_u_tristate(
    name: &str,
    fields: &[String],
    count: usize,
    invert_input: bool,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    if count == 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' requires at least one tri-state buffer",
                name, fields[1]
            ),
        });
    }

    let pins = &fields[4..];
    let required = count + 1 + count + 1;
    if pins.len() < required {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice tri-state U-device '{}' requires {} input pin(s), one enable pin, {} output pin(s), and a timing model",
                name, count, count
            ),
        });
    }

    let enable =
        pspice_u_required_digital_port(&pins[count], "enable", fields, line_num, elements)?;
    let output_offset = count + 1;
    let pspice_u_timing = pspice_u_timing_from_token(&pins[required - 1], fields, params, line_num);

    for index in 0..count {
        let input = if invert_input {
            pspice_u_required_inverted_digital_port(
                &pins[index],
                "tri-state input",
                fields,
                line_num,
                elements,
            )?
        } else {
            pspice_u_required_digital_port(
                &pins[index],
                "tri-state input",
                fields,
                line_num,
                elements,
            )?
        };
        let output = pspice_u_required_digital_port(
            &pins[output_offset + index],
            "tri-state output",
            fields,
            line_num,
            elements,
        )?;
        let instance_name = pspice_u_lowered_instance_name(name, count, index);
        let ports = vec![input, enable.clone(), output];
        push_pspice_u_xspice_element_with_timing(
            elements,
            instance_name,
            "d_tristate",
            ports,
            pspice_u_timing.clone(),
        );
    }

    Ok(())
}

fn push_pspice_u_xspice_element(
    elements: &mut Vec<Element>,
    name: String,
    model: &str,
    ports: Vec<XspicePort>,
) {
    push_pspice_u_xspice_element_with_timing(elements, name, model, ports, None);
}

/// PSpice's `ROM(<address bits>, <outputs>)` and `RAM(<address bits>,
/// <outputs>)` as `d_ram` in its PSpice mode.
///
/// `ROM dpwr dgnd enable address... data... timing io` and `RAM dpwr dgnd
/// read_enable write_enable address... write_data... read_data... timing io`,
/// each group msb first, then `FILE=`, `DATA=`, `MNTYMXDLY=` and `IO_LEVEL=`
/// in any order. The enable is d_ram's select; d_ram's address runs lsb
/// first, so the address pins go in reversed. A ROM's write enable and write
/// data are tied low, so it never writes. `DATA=<B|O|X>$<data>$` becomes
/// `init_data` and `FILE=` becomes `init_file`, which wins over it, as in
/// PSpice. An output left `$D_NC` still holds its bit.
#[allow(clippy::too_many_arguments)]
fn parse_pspice_u_memory(
    name: &str,
    fields: &[String],
    shape: Option<(usize, usize)>,
    writable: bool,
    line: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let kind = if writable { "RAM" } else { "ROM" };
    let error = |message: String| ParseError::Syntax {
        line: line_num,
        message: format!("PSpice {kind} U-device '{name}' {message}"),
    };
    let (address_width, word_width) = shape
        .filter(|(address, word)| *address > 0 && *word > 0)
        .ok_or_else(|| {
            error(format!(
                "needs {kind}(<address bits>, <outputs>) with at least one of each"
            ))
        })?;
    let controls = if writable { 2 } else { 1 };
    let data_pins = if writable { 2 * word_width } else { word_width };
    let timing_index = controls + address_width + data_pins;
    let pins = &fields[4.min(fields.len())..];
    if pins.len() < timing_index + 2 {
        return Err(error(format!(
            "needs {controls} enable pin(s), {address_width} address pin(s), {data_pins} data \
             pin(s), a timing model and an I/O model"
        )));
    }

    let select = pspice_u_required_digital_node(&pins[0], "enable", fields, line_num, elements)?;
    let write_en = if writable {
        pspice_u_required_digital_node(&pins[1], "write enable", fields, line_num, elements)?
    } else {
        ensure_pspice_u_constant_driver("$D_LO", elements);
        normalize_pspice_u_node("$D_LO")
    };
    let address = pins[controls..controls + address_width]
        .iter()
        .rev()
        .map(|pin| pspice_u_required_digital_node(pin, "address", fields, line_num, elements))
        .collect::<Result<Vec<_>, _>>()?;
    let data_start = controls + address_width;
    let data_in = if writable {
        pins[data_start..data_start + word_width]
            .iter()
            .map(|pin| {
                pspice_u_required_digital_node(pin, "write data", fields, line_num, elements)
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        vec![normalize_pspice_u_node("$D_LO"); word_width]
    };
    let data_out = pins[timing_index - word_width..timing_index]
        .iter()
        .enumerate()
        .map(|(index, pin)| {
            if pspice_u_is_no_connect(pin) {
                format!("{name}#{index}")
            } else {
                normalize_pspice_u_node(pin)
            }
        })
        .collect();

    let mut string_params = Vec::new();
    if let Some(file) = pspice_u_assignment_value(fields, fields.len(), "FILE") {
        if file.starts_with('|') {
            return Err(error(
                "names its file with a text expression, which RSpice does not evaluate; write \
                 the file name in quotes"
                    .to_string(),
            ));
        }
        string_params.push(("init_file".to_string(), file.trim_matches('"').to_string()));
    }
    if let Some(bits) = pspice_u_memory_data(line).map_err(error)? {
        string_params.push(("init_data".to_string(), bits));
    }

    elements.push(Element {
        name: name.to_string(),
        kind: ElementKind::Xspice {
            model: "d_ram".to_string(),
            pspice_u_timing: pspice_u_timing_from_token(
                &pins[timing_index],
                fields,
                params,
                line_num,
            ),
            ports: vec![
                XspicePort::DigitalVector(data_in),
                XspicePort::DigitalVector(data_out),
                XspicePort::DigitalVector(address),
                XspicePort::Digital(write_en),
                XspicePort::DigitalVector(vec![select]),
            ],
            params: vec![("pspice".to_string(), 1.0)],
            expr_params: Vec::new(),
            string_params,
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: Vec::new(),
        provenance: crate::netlist::ElementProvenance::Authored,
    });
    if writable {
        // The write checks of the RAM's timing card: setup and hold of the
        // data and the address about the write enable's edges, and its
        // widths. The card may follow the line, so the module is written
        // once every card is read.
        let timing = pspice_u_timing_from_token(&pins[timing_index], fields, params, line_num);
        if let Some(timing) = timing.filter(|timing| timing.timing_model.is_some()) {
            let data = match &elements.last().map(|ram| &ram.kind) {
                Some(ElementKind::Xspice { ports, .. }) => match ports.as_slice() {
                    [
                        XspicePort::DigitalVector(data),
                        _,
                        XspicePort::DigitalVector(address),
                        XspicePort::Digital(enable),
                        ..,
                    ] => Some((enable.clone(), data.clone(), address.clone())),
                    _ => None,
                },
                _ => None,
            };
            if let Some((enable, data, address)) = data {
                let count = data.len();
                let nodes: Vec<String> =
                    std::iter::once(enable).chain(data).chain(address).collect();
                elements.push(Element {
                    name: format!("{name}{PSPICE_RAM_WRITE_CHECKS}"),
                    kind: ElementKind::Subcircuit {
                        subckt_name: String::new(),
                        params: Vec::new(),
                    },
                    provenance: ElementProvenance::GeneratedPspiceHdl(Box::new(PspiceHdlDevice {
                        module: String::new(),
                        source: "".into(),
                        card: NetlistSourceLocation::in_memory(line_num),
                        nodes: nodes.clone(),
                        takes_delay_mode: false,
                        timing,
                        ports: vec![crate::netlist::PspiceHdlPort::Input; nodes.len()],
                        ram_write_checks: Some(count),
                    })),
                    nodes,
                });
            }
        }
    }
    Ok(())
}

/// What the instance of a PSpice RAM's write checks adds to the RAM's name.
/// Its reports name the RAM.
pub(crate) const PSPICE_RAM_WRITE_CHECKS: &str = "#write";

/// The bits a memory line's `DATA=<radix>$<data>$` gives, from address
/// zero's first output bit on: a binary digit is one bit, an octal digit
/// three and a hexadecimal digit four, msb first. A closing `$` the comment
/// rules took off the line closes the data at its end.
fn pspice_u_memory_data(line: &str) -> Result<Option<String>, String> {
    let upper = line.to_ascii_uppercase();
    let Some(start) = upper
        .match_indices("DATA")
        .map(|(index, _)| index)
        .find(|&index| {
            upper[..index].ends_with(char::is_whitespace)
                && upper[index + 4..].trim_start().starts_with('=')
        })
    else {
        return Ok(None);
    };
    let rest = upper[start + 4..].trim_start()[1..].trim_start();
    let mut chars = rest.chars();
    let radix_bits = match chars.next() {
        Some('B') => 1,
        Some('O') => 3,
        Some('X') => 4,
        other => {
            return Err(format!(
                "has DATA with the radix flag '{}'; it takes B, O or X",
                other.map_or_else(String::new, String::from)
            ));
        }
    };
    if chars.next() != Some('$') {
        return Err("has DATA without the '$' that opens its data".to_string());
    }
    let mut bits = String::new();
    for ch in chars {
        if ch == '$' {
            break;
        }
        if ch.is_whitespace() || ch == '+' {
            continue;
        }
        let digit = ch
            .to_digit(16)
            .filter(|digit| *digit < 1 << radix_bits)
            .ok_or_else(|| {
                format!("has DATA holding '{ch}', which is no {radix_bits}-bit digit")
            })?;
        for shift in (0..radix_bits).rev() {
            bits.push(if (digit >> shift) & 1 == 1 { '1' } else { '0' });
        }
    }
    Ok(Some(bits))
}

fn push_pspice_u_xspice_element_with_timing(
    elements: &mut Vec<Element>,
    name: String,
    model: &str,
    ports: Vec<XspicePort>,
    pspice_u_timing: Option<PspiceUTiming>,
) {
    push_pspice_u_xspice_element_with_params(
        elements,
        name,
        model,
        ports,
        Vec::new(),
        pspice_u_timing,
    );
}

fn push_pspice_u_xspice_element_with_params(
    elements: &mut Vec<Element>,
    name: String,
    model: &str,
    ports: Vec<XspicePort>,
    params: Vec<(String, Value)>,
    pspice_u_timing: Option<PspiceUTiming>,
) {
    elements.push(Element {
        name,
        kind: ElementKind::Xspice {
            model: model.to_string(),
            pspice_u_timing,
            ports,
            params,
            expr_params: Vec::new(),
            string_params: Vec::new(),
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: Vec::new(),
        provenance: crate::netlist::ElementProvenance::Authored,
    });
}

fn pspice_u_zero_gate_delay_params() -> Vec<(String, Value)> {
    vec![
        ("inertial_delay".to_string(), 1.0),
        ("rise_delay".to_string(), 1.0e-12),
        ("fall_delay".to_string(), 1.0e-12),
    ]
}

fn pspice_u_internal_connector_name(instance_name: &str) -> String {
    pspice_u_internal_connector_name_with_suffix(instance_name, "TRI")
}

fn pspice_u_internal_compound_connector_name(instance_name: &str) -> String {
    pspice_u_internal_connector_name_with_suffix(instance_name, "CMP")
}

fn pspice_u_internal_connector_name_with_suffix(instance_name: &str, suffix: &str) -> String {
    let mut name = String::from("__PSPICE_");
    for ch in instance_name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            name.push(ch.to_ascii_uppercase());
        } else {
            name.push('_');
        }
    }
    name.push('_');
    name.push_str(suffix);
    name
}

fn pspice_u_lowered_instance_name(name: &str, count: usize, index: usize) -> String {
    if count == 1 {
        name.to_string()
    } else {
        format!("{name}_{index}")
    }
}

fn pspice_u_required_digital_port(
    raw: &str,
    role: &str,
    fields: &[String],
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<XspicePort, ParseError> {
    Ok(XspicePort::Digital(pspice_u_required_digital_node(
        raw, role, fields, line_num, elements,
    )?))
}

fn pspice_u_required_digital_node(
    raw: &str,
    role: &str,
    fields: &[String],
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<String, ParseError> {
    if pspice_u_is_no_connect(raw) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "PSpice U-device '{}' type '{}' cannot use {} as a required {}",
                fields[0], fields[1], raw, role
            ),
        });
    }

    ensure_pspice_u_constant_driver(raw, elements);
    Ok(normalize_pspice_u_node(raw))
}

fn pspice_u_required_inverted_digital_port(
    raw: &str,
    role: &str,
    fields: &[String],
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<XspicePort, ParseError> {
    Ok(XspicePort::DigitalInverted(pspice_u_required_digital_node(
        raw, role, fields, line_num, elements,
    )?))
}

fn pspice_u_active_low_control_port(raw: &str, elements: &mut Vec<Element>) -> XspicePort {
    if pspice_u_is_inactive_control(raw) {
        XspicePort::Null
    } else {
        ensure_pspice_u_constant_driver(raw, elements);
        XspicePort::DigitalInverted(normalize_pspice_u_node(raw))
    }
}

fn pspice_u_nullable_output_port(raw: &str) -> XspicePort {
    if pspice_u_is_no_connect(raw) {
        XspicePort::Null
    } else {
        XspicePort::Digital(normalize_pspice_u_node(raw))
    }
}

fn pspice_u_nullable_conductance_output_port(raw: &str) -> XspicePort {
    if pspice_u_is_no_connect(raw) {
        XspicePort::Null
    } else {
        XspicePort::Conductance(normalize_pspice_u_node(raw))
    }
}

struct PspiceSimpleUGate {
    xspice_model: &'static str,
    input_count: usize,
}

/// An Xyce digital U-device names its two power pins, its inputs and its
/// outputs, then one model, and any parameters after that as name=value.
/// Xyce refuses a line with the wrong number of nodes ("Incorrect number of
/// nodes in digital device", N_DEV_Digital.C); reading on would take a node
/// for the model or the model for a node.
fn check_xyce_u_node_count(
    name: &str,
    fields: &[String],
    line_num: usize,
) -> Result<(), ParseError> {
    let (kind, count) = parse_pspice_u_kind_and_count(&fields[1]);
    let (inputs, outputs) = match (kind.as_str(), count) {
        ("INV" | "BUF" | "NOT", None) => (1, 1),
        ("AND" | "NAND" | "OR" | "NOR", count) => (count.unwrap_or(2), 1),
        ("XOR" | "NXOR" | "XNOR", None) => (2, 1),
        ("ADD", None) => (3, 2),
        ("DFF" | "DLTCH", None) => (4, 2),
        ("JKFF", None) => (5, 2),
        ("TFF", None) => (2, 2),
        _ => return Ok(()),
    };
    let rest = &fields[2..];
    let before_parameters = match rest.iter().position(|field| field.contains('=')) {
        // `IC1 = 1` puts the name before a lone `=`.
        Some(at) if rest[at].starts_with('=') => at.saturating_sub(1),
        Some(at) => at,
        None => rest.len(),
    };
    let nodes = before_parameters.saturating_sub(1);
    let needed = 2 + inputs + outputs;
    if nodes == needed {
        return Ok(());
    }
    let device = fields[1].to_ascii_uppercase();
    let plural = |count: usize, noun: &str| {
        if count == 1 {
            format!("1 {noun}")
        } else {
            format!("{count} {noun}s")
        }
    };
    Err(ParseError::Syntax {
        line: line_num,
        message: format!(
            "Xyce {device} U-device '{name}' has {} before its model, but {device} \
             needs {needed}: digital power, digital ground, {} and {}",
            plural(nodes, "node"),
            plural(inputs, "input"),
            plural(outputs, "output")
        ),
    })
}

fn parse_pspice_simple_u_gate(raw: &str) -> Option<PspiceSimpleUGate> {
    let (kind, count) = parse_pspice_u_kind_and_count(raw);
    let kind = kind.as_str();
    let default_count = match kind {
        "BUF" => 1,
        "INV" | "NOT" => 1,
        "AND" | "NAND" | "OR" | "NOR" | "XOR" | "XNOR" | "NXOR" => 2,
        _ => return None,
    };
    let input_count = count.unwrap_or(default_count);
    if input_count == 0 {
        return None;
    }
    if matches!(kind, "BUF" | "INV") && input_count != 1 {
        return None;
    }

    let xspice_model = match kind {
        "AND" => "d_and",
        "NAND" => "d_nand",
        "OR" => "d_or",
        "NOR" => "d_nor",
        "XOR" => "d_xor",
        "XNOR" | "NXOR" => "d_xnor",
        "BUF" => "d_buffer",
        "INV" | "NOT" => "d_inverter",
        _ => return None,
    };

    Some(PspiceSimpleUGate {
        xspice_model,
        input_count,
    })
}

fn parse_pspice_u_kind_and_count(raw: &str) -> (String, Option<usize>) {
    let trimmed = raw.trim();
    if let Some((kind, tail)) = trimmed.split_once('(')
        && let Some(count) = tail.strip_suffix(')')
    {
        return (
            kind.to_ascii_uppercase(),
            count.trim().parse::<usize>().ok(),
        );
    }
    (trimmed.to_ascii_uppercase(), None)
}

fn pspice_u_count_pair(raw: &str) -> Option<(usize, usize)> {
    let (_, tail) = raw.trim().split_once('(')?;
    let counts = tail.strip_suffix(')')?;
    let mut parts = counts.split(',');
    let first = parts.next()?.trim().parse::<usize>().ok()?;
    let second = parts.next()?.trim().parse::<usize>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((first, second))
}

fn pspice_u_count_triple(raw: &str) -> Option<(usize, usize, usize)> {
    let (_, tail) = raw.trim().split_once('(')?;
    let counts = tail.strip_suffix(')')?;
    let mut parts = counts.split(',');
    let first = parts.next()?.trim().parse::<usize>().ok()?;
    let second = parts.next()?.trim().parse::<usize>().ok()?;
    let third = parts.next()?.trim().parse::<usize>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((first, second, third))
}

pub(super) fn normalize_pspice_u_node(raw: &str) -> String {
    raw.trim().to_ascii_uppercase()
}

fn pspice_u_timing_model_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('=') {
        return None;
    }
    Some(trimmed.to_ascii_uppercase())
}

/// The record of a U line whose timing model is `raw`, one of its `fields`.
/// Its I/O model is the field after.
fn pspice_u_timing_from_token(
    raw: &str,
    fields: &[String],
    params: &ParamContext,
    line_num: usize,
) -> Option<PspiceUTiming> {
    let timing_model = pspice_u_timing_model_token(raw)?;
    // `raw` is one of `fields`, so the field after it is found by address.
    let io_model = fields
        .iter()
        .position(|field| std::ptr::eq(field.as_str(), raw))
        .and_then(|index| fields.get(index + 1))
        .and_then(|field| pspice_u_timing_model_token(field));
    Some(PspiceUTiming {
        timing_model: Some(timing_model),
        ..pspice_u_device_record(io_model, fields, params, line_num)
    })
}

/// The record of a U line that names no timing model, or one RSpice does
/// not apply, with the I/O model `io_model`.
pub(super) fn pspice_u_device_record(
    io_model: Option<String>,
    fields: &[String],
    params: &ParamContext,
    line_num: usize,
) -> PspiceUTiming {
    // Every U line names its DPWR and DGND nodes right after the primitive.
    let power_pins = fields.get(2..4).map(|pins| {
        (
            normalize_pspice_u_node(&pins[0]),
            normalize_pspice_u_node(&pins[1]),
        )
    });
    let io_level = pspice_u_assignment_value(fields, fields.len(), "IO_LEVEL")
        .and_then(|value| parse_numeric_field_value(value, params, line_num).ok())
        .map(|value| value.round())
        .filter(|value| (1.0..=4.0).contains(value))
        .map(|value| value as u8);
    PspiceUTiming {
        timing_model: None,
        delay_select: pspice_u_delay_select(fields, fields.len(), params, line_num),
        io_model,
        io_level,
        power_pins,
        xyce_y_rail_nodes: None,
    }
}

pub(super) fn pspice_u_is_no_connect(raw: &str) -> bool {
    let normalized = raw.trim().to_ascii_uppercase();
    matches!(normalized.as_str(), "$D_NC" | "NULL")
}

fn pspice_u_is_inactive_control(raw: &str) -> bool {
    let normalized = raw.trim().to_ascii_uppercase();
    matches!(normalized.as_str(), "$D_HI" | "$D_NC" | "NULL")
}

fn ensure_pspice_u_constant_driver(raw: &str, elements: &mut Vec<Element>) {
    let normalized = raw.trim().to_ascii_uppercase();
    let Some((node, model, base_name)) = (match normalized.as_str() {
        "$D_HI" => Some(("$D_HI", "d_pullup", "A__PSPICE_D_HI")),
        "$D_LO" => Some(("$D_LO", "d_pulldown", "A__PSPICE_D_LO")),
        _ => None,
    }) else {
        return;
    };

    if elements.iter().any(|element| {
        matches!(
            &element.kind,
            ElementKind::Xspice { model: existing_model, ports, .. }
                if existing_model.eq_ignore_ascii_case(model)
                    && ports == &[XspicePort::Digital(node.to_string())]
        )
    }) {
        return;
    }

    let name = unique_pspice_u_generated_name(elements, base_name);
    push_pspice_u_xspice_element(
        elements,
        name,
        model,
        vec![XspicePort::Digital(node.to_string())],
    );
}

fn unique_pspice_u_generated_name(elements: &[Element], base_name: &str) -> String {
    if !elements
        .iter()
        .any(|element| element.name.eq_ignore_ascii_case(base_name))
    {
        return base_name.to_string();
    }

    let mut suffix = 1usize;
    loop {
        let candidate = format!("{base_name}_{suffix}");
        if !elements
            .iter()
            .any(|element| element.name.eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
        suffix += 1;
    }
}

pub(super) fn parse_diode(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let anode = expect_node(stream, line_num)?;
    let cathode = expect_node(stream, line_num)?;
    let model = expect_model_name(stream, line_num).map_err(|_| {
        ParseError::MissingDeviceModel(Box::new(super::super::MissingDeviceModelError {
            line: line_num,
            device_name: name.clone(),
            canonical_device_name: name.to_ascii_uppercase(),
            device_type: "DIODE".to_string(),
        }))
    })?;

    // Instance tail: positional AREA, bare OFF keyword, and PARAM=value
    // assignments (AREA/M/PJ/TEMP/DTEMP/IC...), mirroring ngspice's D-line
    // grammar.
    let (instance_params, deferred_params) = parse_area_device_instance_params(
        stream,
        line_num,
        params,
        defer_simple_param_refs,
        "diode",
        &[],
    )?;

    elements.push(Element {
        name,
        kind: ElementKind::Diode {
            model,
            instance_params,
            deferred_params,
        },
        nodes: vec![anode, cathode],
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

pub(super) fn parse_bjt(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let collector = expect_node(stream, line_num)?;
    let base = expect_node(stream, line_num)?;
    let emitter = expect_node(stream, line_num)?;

    // Q cards may expose model-specific internal nodes after C, B, E.
    // Preserve every connection here; the selected model validates its count.
    let mut nodes = vec![collector, base, emitter];
    if stream.consume(&TokenKind::LBracket) {
        nodes.push(expect_node_before_rbracket(stream, line_num)?);
        if !stream.consume(&TokenKind::RBracket) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: "Expected closing ']' after BJT substrate node".to_string(),
            });
        }
    }
    while matches!(stream.peek().kind, TokenKind::Number(_)) {
        nodes.push(expect_node(stream, line_num)?);
    }
    let mut model = expect_model_name(stream, line_num)?;
    loop {
        if initial_condition_assignment(stream, BJT_IC_VECTOR).is_some() {
            break;
        }
        match &stream.peek().kind {
            TokenKind::Ident(next) if !bjt_token_starts_numeric_field(&stream.peek().kind) => {
                let next_upper = next.to_ascii_uppercase();
                if matches!(stream.peek_n(1).kind, TokenKind::Equals) || next_upper == "OFF" {
                    break;
                }
                if is_bjt_assignment_name(&next_upper)
                    && token_starts_unassigned_value(&stream.peek_n(1).kind, params)
                {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!("BJT parameter '{}' expected '=' before value", next),
                    });
                }
            }
            TokenKind::Number(_) | TokenKind::Ident(_) => {
                // A number after the model is positional AREA. It is a node
                // only if a further bare model label follows the numeric run.
                let mut offset = 0;
                while bjt_token_starts_numeric_field(&stream.peek_n(offset).kind) {
                    // A numeric-leading label may span touching tokens,
                    // e.g. 0:1 or 1-2. Look past the same complete label that
                    // expect_node consumes, while respecting field boundaries.
                    let mut end = stream.peek_n(offset).span.end;
                    offset += 1;
                    while stream.peek_n(offset).span.start == end
                        && !matches!(
                            stream.peek_n(offset).kind,
                            TokenKind::Newline
                                | TokenKind::Eof
                                | TokenKind::Equals
                                | TokenKind::Comma
                                | TokenKind::LParen
                                | TokenKind::RParen
                                | TokenKind::Expression(_)
                                | TokenKind::StringLit(_)
                        )
                    {
                        end = stream.peek_n(offset).span.end;
                        offset += 1;
                    }
                }
                let TokenKind::Ident(next) = &stream.peek_n(offset).kind else {
                    break;
                };
                let next_upper = next.to_ascii_uppercase();
                if matches!(stream.peek_n(offset + 1).kind, TokenKind::Equals)
                    || next_upper == "OFF"
                    || (is_bjt_assignment_name(&next_upper)
                        && token_starts_unassigned_value(&stream.peek_n(offset + 1).kind, params))
                {
                    break;
                }
                nodes.push(model);
                while bjt_token_starts_numeric_field(&stream.peek().kind) {
                    nodes.push(expect_node(stream, line_num)?);
                }
                model = expect_model_name(stream, line_num)?;
                continue;
            }
            _ => break,
        }
        nodes.push(model);
        // Reassemble punctuation-rich labels at every optional position,
        // including model names such as BC337-25 after a substrate node.
        model = expect_model_name(stream, line_num)?;
    }

    let (instance_params, deferred_params) = parse_area_device_instance_params(
        stream,
        line_num,
        params,
        defer_simple_param_refs,
        "BJT",
        BJT_IC_VECTOR,
    )?;

    elements.push(Element {
        name,
        kind: ElementKind::Bjt {
            model,
            bjt_type: super::BjtType::Npn, // Will be set from model
            instance_params,
            deferred_params,
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

pub(super) fn parse_mosfet(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    _diagnostics: &mut Vec<ParseDiagnostic>,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let drain = expect_node(stream, line_num)?;
    let gate = expect_node(stream, line_num)?;
    let source = expect_node(stream, line_num)?;
    let bulk_or_model = expect_node(stream, line_num)?;

    // SPICE MOS syntax variants:
    // - 4-node bulk MOS: Mname D G S B model ...
    // - BSIMSOI special form: Mname D G S E [P] [B] [T] model ...
    // Collect all bare tail tokens until explicit instance parameters begin.
    // The final bare token is always the model name; preceding tokens are
    // optional SOI nodes that must be preserved by the parser.
    let mut tail_tokens = Vec::new();
    loop {
        skip_commas(stream);
        if stream.is_eof() || matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }
        if initial_condition_assignment(stream, MOSFET_IC_VECTOR).is_some() {
            break;
        }
        if matches!(&stream.peek().kind, TokenKind::Ident(_))
            && !matches!(stream.peek_n(1).kind, TokenKind::Equals)
        {
            if let TokenKind::Ident(raw_name) = &stream.peek().kind {
                let name_upper = raw_name.to_ascii_uppercase();
                if !tail_tokens.is_empty()
                    && is_mosfet_assignment_name(&name_upper)
                    && mosfet_token_starts_unassigned_value(&stream.peek_n(1).kind, params)
                {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "MOSFET parameter '{}' expected '=' before value",
                            raw_name
                        ),
                    });
                }
            }
            tail_tokens.push(expect_node(stream, line_num)?);
            continue;
        }
        // Numeric tail tokens are grounded/numeric extra node references
        // (e.g. the SOI body contact in `M1 d g s e 0 model`) — MOS
        // instance values are always NAME=value, never positional.
        if matches!(&stream.peek().kind, TokenKind::Number(_)) {
            tail_tokens.push(expect_node(stream, line_num)?);
            continue;
        }
        break;
    }

    let mut tail_off_flag = false;
    if tail_tokens.len() >= 2
        && tail_tokens
            .last()
            .is_some_and(|token| token.eq_ignore_ascii_case("OFF"))
    {
        tail_tokens.pop();
        tail_off_flag = true;
    }

    // The model name is the last bare token and must be an identifier; a
    // trailing numeric token would silently become the "model" otherwise.
    if let Some(last) = tail_tokens.last()
        && last.parse::<f64>().is_ok()
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Unsupported MOSFET instance token '{}'; expected NAME=value or OFF",
                last
            ),
        });
    }

    let (bulk, model, compact_syntax) = if let Some(model) = tail_tokens.pop() {
        (bulk_or_model, model, false)
    } else {
        // ngspice VDMOS uses the compact three-terminal MOS form
        // `Mname D G S model`; source is the implicit body reference.
        (source.clone(), bulk_or_model, true)
    };

    let mut nodes = vec![drain, gate, source, bulk];
    nodes.extend(tail_tokens);

    let mut instance_params = Vec::new();
    let mut deferred_params = Vec::new();
    if tail_off_flag {
        upsert_instance_param(
            ElementParamSink {
                instance_params: &mut instance_params,
                deferred_params: &mut deferred_params,
            },
            "OFF",
            DeferrableValue::Resolved(1.0),
        );
    }
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        if parse_initial_condition_assignment(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            MOSFET_IC_VECTOR,
            "MOSFET",
            ElementParamSink {
                instance_params: &mut instance_params,
                deferred_params: &mut deferred_params,
            },
        )? {
            continue;
        }

        match &stream.peek().kind {
            TokenKind::Ident(raw_name) => {
                let raw_name = raw_name.clone();
                let name_upper = raw_name.to_ascii_uppercase();
                stream.advance();

                if name_upper == "OFF" && !matches!(stream.peek().kind, TokenKind::Equals) {
                    upsert_instance_param(
                        ElementParamSink {
                            instance_params: &mut instance_params,
                            deferred_params: &mut deferred_params,
                        },
                        "OFF",
                        DeferrableValue::Resolved(1.0),
                    );
                    continue;
                }

                if stream.consume(&TokenKind::Equals) {
                    match take_deferrable_value(stream, params, defer_simple_param_refs) {
                        Some(value) => upsert_instance_param(
                            ElementParamSink {
                                instance_params: &mut instance_params,
                                deferred_params: &mut deferred_params,
                            },
                            name_upper,
                            value,
                        ),
                        None => {
                            return Err(ParseError::Syntax {
                                line: line_num,
                                message: format!(
                                    "Expected value for MOSFET parameter '{}'",
                                    raw_name
                                ),
                            });
                        }
                    }
                } else {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "Unsupported MOSFET instance token '{}'; expected NAME=value or OFF",
                            raw_name
                        ),
                    });
                }
            }
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "Unsupported MOSFET instance token '{}'; expected NAME=value or OFF",
                        stream.peek().kind
                    ),
                });
            }
        }
    }

    elements.push(Element {
        name,
        kind: ElementKind::Mosfet {
            model,
            mos_type: super::MosType::Nmos, // Will be set from model
            compact_syntax,
            instance_params,
            deferred_params,
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

// Component names of the instance `IC=` vector, per device family.
//
// Every reference that accepts an instance `IC=` declares it as a vector, not
// a scalar: ngspice writes `IP("ic", MOS1_IC, IF_REALVEC, "Vector of D-S, G-S,
// B-S voltages")` (`mos1/mos1.c:29`), `IP("ic", BJT_IC, IF_REALVEC, "Initial
// condition vector")` (`bjt/bjt.c:24`) and `IOPAU("ic", JFET_IC, IF_REALVEC,
// "Initial VDS,VGS vector")` (`jfet/jfet.c:17`, and identically
// `mes/mes.c:16`), while Xyce declares `p.makeVector("IC", 3)` for the MOSFET
// (`N_DEV_MOSFET1.C:139`) and `p.makeVector("IC", 2)` for the BJT
// (`N_DEV_BJT.C:114`).  The one scalar is the diode, `IOPAU("ic", DIO_IC,
// IF_REAL, ...)` (`dio/dio.c:16`) and `p.addPar("IC", 0.0, &InitCond)`
// (`N_DEV_Diode.C:79`), which needs no splitting.
//
// Reading only the leading component leaves the rest of the vector in the
// token stream, where the positional-AREA arm of the same tail swallows it and
// silently builds a different device.

/// `IC=VDS,VGS,VBS`, plus BSIMSOI's substrate and body-contact drops.
const MOSFET_IC_VECTOR: &[&str] = &["IC_VDS", "IC_VGS", "IC_VBS", "IC_VES", "IC_VPS"];
/// `IC=VBE,VCE`.
const BJT_IC_VECTOR: &[&str] = &["IC_VBE", "IC_VCE"];
/// `IC=VDS,VGS`, shared by every J- and Z-line family.
const FET_IC_VECTOR: &[&str] = &["IC_VDS", "IC_VGS"];

// Scalar IC names write the same physical fields as their vector components:
// Xyce IC1..IC5, ngspice ICVDS/ICVBE, and JFET IC-VDS/IC-VGS. Keep this
// lookup free of evaluation so optional-node parsing cannot consume a draw.
fn initial_condition_assignment<'a>(
    stream: &TokenStream,
    labels: &'a [&'a str],
) -> Option<(&'a [&'a str], usize)> {
    if labels.is_empty() {
        return None;
    }
    let TokenKind::Ident(name) = &stream.peek().kind else {
        return None;
    };
    let (suffix, equals_offset) = if name == "IC"
        && matches!(stream.peek_n(1).kind, TokenKind::Minus)
        && stream.peek().span.end == stream.peek_n(1).span.start
        && stream.peek_n(1).span.end == stream.peek_n(2).span.start
    {
        let TokenKind::Ident(suffix) = &stream.peek_n(2).kind else {
            return None;
        };
        (suffix.as_str(), 3)
    } else {
        let suffix = name.strip_prefix("IC")?;
        (suffix.strip_prefix('_').unwrap_or(suffix), 1)
    };
    if !matches!(stream.peek_n(equals_offset).kind, TokenKind::Equals) {
        return None;
    }
    if suffix.is_empty() && name == "IC" {
        return Some((labels, equals_offset + 1));
    }
    let index = if suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit() {
        usize::from(suffix.as_bytes()[0] - b'0').checked_sub(1)?
    } else {
        labels
            .iter()
            .position(|label| label.strip_prefix("IC_") == Some(suffix))?
    };
    Some((labels.get(index..index + 1)?, equals_offset + 1))
}

fn parse_initial_condition_assignment(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    labels: &[&str],
    element_label: &str,
    sink: ElementParamSink<'_>,
) -> Result<bool, ParseError> {
    let Some((labels, consumed)) = initial_condition_assignment(stream, labels) else {
        return Ok(false);
    };
    for _ in 0..consumed {
        stream.advance();
    }
    if let [label] = labels {
        // A scalar component leaves commas for the ordinary tail separator;
        // only IC= itself owns a vector of comma-separated values.
        let value = take_ic_value(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            element_label,
        )?;
        upsert_instance_param(sink, *label, value);
    } else {
        parse_ic_vector(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            labels,
            element_label,
            sink,
        )?;
    }
    Ok(true)
}

/// Consume the comma-separated components of an instance `IC=` vector.
///
/// The whole vector belongs to `IC`, so no component can reach a positional
/// arm.  A vector longer than the family accepts is refused rather than left
/// in the stream: ngspice's own setters return `E_BADPARM` past their arity
/// (`bjt/bjtparam.c:68-81`, and the matching `case *_IC` in `jfet/jfetpar.c`
/// and `mos1/mos1par.c`).
fn parse_ic_vector(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    labels: &[&str],
    element_label: &str,
    sink: ElementParamSink<'_>,
) -> Result<(), ParseError> {
    let ElementParamSink {
        instance_params,
        deferred_params,
    } = sink;
    for (idx, label) in labels.iter().enumerate() {
        let value = take_ic_value(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            element_label,
        )?;
        upsert_instance_param(
            ElementParamSink {
                instance_params: &mut *instance_params,
                deferred_params: &mut *deferred_params,
            },
            *label,
            value,
        );

        if !stream.consume(&TokenKind::Comma) {
            return Ok(());
        }

        if idx + 1 == labels.len() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "{} IC vector accepts at most {} values",
                    element_label,
                    labels.len()
                ),
            });
        }
    }

    Ok(())
}

/// A number a card gives, kept as it is written where the instances of the
/// subcircuit the card stands in each give it a value of their own.
fn take_instance_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    in_subcircuit: bool,
) -> Result<ParametricValue, ParseError> {
    match in_subcircuit
        .then(|| take_deferrable_value(stream, params, true))
        .flatten()
    {
        Some(DeferrableValue::Resolved(value)) => Ok(ParametricValue::Resolved(value)),
        Some(DeferrableValue::Deferred(text)) => Ok(ParametricValue::Expression(text)),
        None => expect_value(stream, line_num, params).map(ParametricValue::Resolved),
    }
}

fn take_ic_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    element_label: &str,
) -> Result<DeferrableValue, ParseError> {
    let parsed = take_deferrable_value(stream, params, true).ok_or_else(|| ParseError::Syntax {
        line: line_num,
        message: format!(
            "Expected value for {} IC, found {}",
            element_label,
            stream.peek().kind
        ),
    })?;
    let parsed = match parsed {
        DeferrableValue::Deferred(expression)
            if !defer_simple_param_refs
                && !params.expression_references_spectre_statistics(&expression) =>
        {
            match stream.evaluate_expression(&expression, params) {
                Ok(value) => DeferrableValue::Resolved(value),
                Err(_) => DeferrableValue::Deferred(expression),
            }
        }
        parsed => parsed,
    };
    if let DeferrableValue::Resolved(value) = &parsed
        && !value.is_finite()
    {
        return Err(ParseError::InvalidValue(format!(
            "{element_label} IC requires a finite value, got {value}"
        )));
    }
    Ok(parsed)
}

fn is_mosfet_assignment_name(name_upper: &str) -> bool {
    matches!(
        name_upper,
        "L" | "W"
            | "M"
            | "NF"
            | "AD"
            | "AS"
            | "PD"
            | "PS"
            | "NRD"
            | "NRS"
            | "SA"
            | "SB"
            | "SD"
            | "SCA"
            | "SCB"
            | "SCC"
            | "SC"
            | "TEMP"
            | "DTEMP"
            | "IC"
            | "VDS"
            | "VGS"
            | "VBS"
            | "DELVTO"
            | "GEOMOD"
    )
}

fn is_diode_assignment_name(name_upper: &str) -> bool {
    matches!(
        name_upper,
        "AREA" | "M" | "MULT" | "PJ" | "OFF" | "TEMP" | "DTEMP" | "IC" | "NOISY" | "NOISE"
    )
}

// The lexer preserves ambiguous engineering-suffixed tokens as identifiers.
// Recognize the complete numeric field here without mistaking numeric-leading
// model labels such as 2N2222 for their numeric prefix.
fn bjt_token_starts_numeric_field(kind: &TokenKind) -> bool {
    match kind {
        TokenKind::Number(_) => true,
        TokenKind::Ident(name) => crate::netlist::lexer::parse_spice_value_complete(name).is_ok(),
        _ => false,
    }
}

fn is_bjt_assignment_name(name_upper: &str) -> bool {
    matches!(
        name_upper,
        "AREA" | "AREAB" | "AREAC" | "M" | "MULT" | "OFF" | "TEMP" | "DTEMP" | "IC"
    )
}

fn token_starts_unassigned_value(kind: &TokenKind, params: &ParamContext) -> bool {
    match kind {
        TokenKind::Number(_) | TokenKind::Expression(_) | TokenKind::Plus | TokenKind::Minus => {
            true
        }
        TokenKind::Ident(name) => {
            params.get(name).is_some() || crate::netlist::lexer::parse_spice_value(name).is_ok()
        }
        _ => false,
    }
}

fn mosfet_token_starts_unassigned_value(kind: &TokenKind, params: &ParamContext) -> bool {
    token_starts_unassigned_value(kind, params)
}

pub(super) fn parse_jfet(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let drain = expect_node(stream, line_num)?;
    let gate = expect_node(stream, line_num)?;
    let source = expect_node(stream, line_num)?;
    let model = expect_model_name(stream, line_num)?;
    let (instance_params, deferred_params) = parse_area_device_instance_params(
        stream,
        line_num,
        params,
        defer_simple_param_refs,
        "JFET",
        FET_IC_VECTOR,
    )?;

    elements.push(Element {
        name,
        kind: ElementKind::Jfet {
            model,
            jfet_type: super::JfetType::Njf, // Will be set from model
            instance_params,
            deferred_params,
        },
        nodes: vec![drain, gate, source],
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

/// Parse MESFET (Z element) - GaAs MESFET transistors
pub(super) fn parse_mesfet(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let drain = expect_node(stream, line_num)?;
    let gate = expect_node(stream, line_num)?;
    let source = expect_node(stream, line_num)?;
    let model = expect_model_name(stream, line_num)?;
    let (instance_params, deferred_params) = parse_area_device_instance_params(
        stream,
        line_num,
        params,
        defer_simple_param_refs,
        "MESFET",
        FET_IC_VECTOR,
    )?;

    elements.push(Element {
        name,
        kind: ElementKind::Mesfet {
            model,
            mesfet_type: super::MesfetType::Nmf, // Will be set from model
            instance_params,
            deferred_params,
        },
        nodes: vec![drain, gate, source],
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

type ParsedInstanceParams = (Vec<(String, Value)>, Vec<(String, String)>);

// D/Q/J/Z share the same AREA, OFF and named-parameter grammar. Read AREA
// through the named-value reader too, retaining complete expressions until
// the actual subcircuit instance owns their evaluation.
fn parse_area_device_instance_params(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    element_label: &str,
    ic_vector: &[&str],
) -> Result<ParsedInstanceParams, ParseError> {
    let mut instance_params = Vec::new();
    let mut deferred_params = Vec::new();
    let mut area_positional_seen = false;

    while !stream.is_eof() {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        if parse_initial_condition_assignment(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            ic_vector,
            element_label,
            ElementParamSink {
                instance_params: &mut instance_params,
                deferred_params: &mut deferred_params,
            },
        )? {
            continue;
        }

        if let TokenKind::Ident(raw_name) = &stream.peek().kind {
            let raw_name = raw_name.clone();
            let name_upper = raw_name.to_ascii_uppercase();
            if matches!(stream.peek_n(1).kind, TokenKind::Equals) {
                stream.advance();
                stream.advance();
                let value = take_deferrable_value(stream, params, defer_simple_param_refs)
                    .ok_or_else(|| ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "Expected value for {} parameter '{}'",
                            element_label, raw_name
                        ),
                    })?;
                upsert_instance_param(
                    ElementParamSink {
                        instance_params: &mut instance_params,
                        deferred_params: &mut deferred_params,
                    },
                    name_upper,
                    value,
                );
                continue;
            }
            if name_upper == "OFF" {
                stream.advance();
                upsert_instance_param(
                    ElementParamSink {
                        instance_params: &mut instance_params,
                        deferred_params: &mut deferred_params,
                    },
                    "OFF",
                    DeferrableValue::Resolved(1.0),
                );
                continue;
            }
            // QSPICE's bare `noiseless` flag, the same as `noiseless=1`.
            if name_upper == "NOISELESS" {
                stream.advance();
                upsert_instance_param(
                    ElementParamSink {
                        instance_params: &mut instance_params,
                        deferred_params: &mut deferred_params,
                    },
                    "NOISELESS",
                    DeferrableValue::Resolved(1.0),
                );
                continue;
            }
            if (is_diode_assignment_name(&name_upper) || is_bjt_assignment_name(&name_upper))
                && token_starts_unassigned_value(&stream.peek_n(1).kind, params)
            {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "{} parameter '{}' expected '=' before value",
                        element_label, raw_name
                    ),
                });
            }
        }

        if !area_positional_seen
            && let Some(value) = take_deferrable_value(stream, params, defer_simple_param_refs)
        {
            upsert_instance_param(
                ElementParamSink {
                    instance_params: &mut instance_params,
                    deferred_params: &mut deferred_params,
                },
                "AREA",
                value,
            );
            area_positional_seen = true;
            continue;
        }

        return Err(ParseError::Syntax {
            line: line_num,
            message: if area_positional_seen
                && token_starts_unassigned_value(&stream.peek().kind, params)
            {
                format!("Duplicate positional AREA for {} instance", element_label)
            } else {
                format!(
                    "Unsupported {} instance token '{}'; expected NAME=value, positional AREA, or OFF",
                    element_label,
                    stream.peek().kind
                )
            },
        });
    }

    Ok((instance_params, deferred_params))
}

/// Parse lossless transmission line (O element). Its named fields defer in a
/// subcircuit body, as a T line's do, so each instance reads its own scope.
pub(super) fn parse_lossless_tline(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let port1_pos = expect_node(stream, line_num)?;
    let port1_neg = expect_node(stream, line_num)?;
    let port2_pos = expect_node(stream, line_num)?;
    let port2_neg = expect_node(stream, line_num)?;

    let parsed = parse_tline_params(stream, line_num, params, true, defer_simple_param_refs)?;
    if parsed.model.is_none() && parsed.z0.is_none() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "O-line transmission line requires MODEL name or Z0".to_string(),
        });
    }

    elements.push(Element {
        name,
        kind: ElementKind::TransmissionLine {
            z0: parsed.z0,
            td: parsed.td,
            freq: parsed.freq,
            nl: parsed.nl,
            model: parsed.model,
            deferred_params: parsed.deferred,
        },
        nodes: vec![port1_pos, port1_neg, port2_pos, port2_neg],
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

/// Parse a `Y` line: either a keyword-style Xyce Y-device or the historical
/// SPICE lossy transmission line whose instance name simply starts with `Y`.
///
/// Xyce resolves `Y<type> <name> ...` by looking `<type>` up in its device
/// registry, so the keyword set is closed and known. Classifying the leading
/// token first means an authored Y-device can never be silently re-read as a
/// four-terminal transmission line with shifted nodes.
pub(super) fn parse_lossy_tline(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    if let Some(family) = XyceYDeviceFamily::classify(&name) {
        return lower_xyce_ydevice(
            family,
            &name,
            stream,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        );
    }
    parse_yline_transmission_line(
        name,
        stream,
        line_num,
        elements,
        params,
        defer_simple_param_refs,
    )
}

/// Parse the historical `Y<name> p1+ p1- p2+ p2- ...` lossy transmission line.
///
/// The leading token has already been rejected as a Xyce Y-device keyword, so
/// any failure here is reported with that fact attached: without it the reader
/// sees a transmission-line diagnostic for a line that was never one.
fn parse_yline_transmission_line(
    name: String,
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let mut parse = || -> Result<(), ParseError> {
        let port1_pos = expect_node(stream, line_num)?;
        let port1_neg = expect_node(stream, line_num)?;
        let port2_pos = expect_node(stream, line_num)?;
        let port2_neg = expect_node(stream, line_num)?;

        let parsed = parse_tline_params(stream, line_num, params, true, defer_simple_param_refs)?;
        if parsed.model.is_none() && parsed.z0.is_none() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: "Y-line transmission line requires MODEL name or Z0".to_string(),
            });
        }

        elements.push(Element {
            name: name.clone(),
            kind: ElementKind::TransmissionLine {
                z0: parsed.z0,
                td: parsed.td,
                freq: parsed.freq,
                nl: parsed.nl,
                model: parsed.model,
                deferred_params: parsed.deferred,
            },
            nodes: vec![port1_pos, port1_neg, port2_pos, port2_neg],
            provenance: crate::netlist::ElementProvenance::Authored,
        });
        Ok(())
    };

    parse().map_err(|error| match error {
        ParseError::Syntax { line, message } => ParseError::Syntax {
            line,
            message: format!(
                "'{name}' is not a recognized Xyce Y-device keyword, so this line must be a \
                 legacy Y-line lossy transmission line, and it is not: {message}"
            ),
        },
        other => other,
    })
}

/// Every device type name Xyce's registry answers to in the `Y` namespace.
///
/// `N_IO_DeviceBlock::extractYDeviceData` strips the leading `Y` and resolves
/// the remainder against the names passed to `registerDevice`, so this table
/// is that name set: one variant per device, listing every spelling Xyce
/// accepts for it. Keeping it exhaustive is what makes the `Y` router total —
/// each variant must declare an owner below, so a new device cannot be added
/// without deciding whether this plan lowers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum XyceYDeviceFamily {
    AcceleratedMass,
    AnalogToDigitalConverter,
    AntiWindupLimiter,
    Battery,
    Buffer,
    DigitalAdder,
    DigitalToAnalogConverter,
    DLatch,
    Delay,
    ExternalSimulator,
    FlipFlopD,
    FlipFlopJk,
    FlipFlopT,
    GeneralExternal,
    Ibis,
    Inverter,
    LinearNPort,
    Memristor,
    MutualInductorLinear,
    MutualInductorNonlinear,
    Neuron,
    NeuronPopulation,
    OpAmp,
    Pde,
    PowerGrid,
    PowerGridBranch,
    PowerGridBusShunt,
    PowerGridGenBus,
    PowerGridTransformer,
    ReactionSet,
    ReducedOrderModel,
    Synapse,
    TransmissionLineLumped,
    GateAnd,
    GateNand,
    GateNor,
    GateOr,
    GateXnor,
    GateXor,
    PluginRlc2,
    PluginVoltageSource,
}

/// Who owns a Y-device family, and how a line naming it is lowered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum XyceYDeviceOwnership {
    /// Analog device lowered natively by this parser.
    AnalogNative(XyceYDeviceLowering),
    /// Analog device whose model program RSpice does not implement. The line
    /// is rejected by family rather than guessed at.
    AnalogModelProgramMissing,
    /// Digital family already delivered through the XSPICE digital bridge.
    DigitalXspiceBridge(XyceYDeviceLowering),
    /// Device whose values an outside program sets while Xyce runs, through
    /// Xyce's simulator interface. RSpice runs no outside program.
    ExternallyDriven,
    /// Device whose behavior lives outside the analog kernel — a Verilog-A
    /// plugin or a coupled external simulator — and belongs to the separate
    /// Verilog/AMS effort.
    ExternalCouplingSeparateEffort,
    /// Not an authored card. Xyce synthesizes it internally from a native
    /// element that authored decks spell `canonical`.
    InternalRewriteOfNativeElement { canonical: &'static str },
}

/// The concrete lowering a supported Y-device keyword runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum XyceYDeviceLowering {
    Memristor,
    /// `YLIN`, the linear N-port read from a Touchstone file.
    LinearNPort,
    /// A DIG device: the U-device it is the deprecated form of, with its
    /// rails from the line's rail nodes or its card's VLO and VHI.
    Digital,
    /// `YADC`, the multi-bit `adc` code model once its card is read.
    AnalogToDigital,
}

impl XyceYDeviceFamily {
    /// Every family, in declaration order.
    pub(super) const ALL: [Self; 41] = [
        Self::AcceleratedMass,
        Self::AnalogToDigitalConverter,
        Self::AntiWindupLimiter,
        Self::Battery,
        Self::Buffer,
        Self::DigitalAdder,
        Self::DigitalToAnalogConverter,
        Self::DLatch,
        Self::Delay,
        Self::ExternalSimulator,
        Self::FlipFlopD,
        Self::FlipFlopJk,
        Self::FlipFlopT,
        Self::GeneralExternal,
        Self::Ibis,
        Self::Inverter,
        Self::LinearNPort,
        Self::Memristor,
        Self::MutualInductorLinear,
        Self::MutualInductorNonlinear,
        Self::Neuron,
        Self::NeuronPopulation,
        Self::OpAmp,
        Self::Pde,
        Self::PowerGrid,
        Self::PowerGridBranch,
        Self::PowerGridBusShunt,
        Self::PowerGridGenBus,
        Self::PowerGridTransformer,
        Self::ReactionSet,
        Self::ReducedOrderModel,
        Self::Synapse,
        Self::TransmissionLineLumped,
        Self::GateAnd,
        Self::GateNand,
        Self::GateNor,
        Self::GateOr,
        Self::GateXnor,
        Self::GateXor,
        Self::PluginRlc2,
        Self::PluginVoltageSource,
    ];

    /// Position in [`Self::ALL`]. The exhaustive match is what proves the
    /// table lists every variant exactly once.
    #[cfg(test)]
    pub(super) const fn ordinal(self) -> usize {
        match self {
            Self::AcceleratedMass => 0,
            Self::AnalogToDigitalConverter => 1,
            Self::AntiWindupLimiter => 2,
            Self::Battery => 3,
            Self::Buffer => 4,
            Self::DigitalAdder => 5,
            Self::DigitalToAnalogConverter => 6,
            Self::DLatch => 7,
            Self::Delay => 8,
            Self::ExternalSimulator => 9,
            Self::FlipFlopD => 10,
            Self::FlipFlopJk => 11,
            Self::FlipFlopT => 12,
            Self::GeneralExternal => 13,
            Self::Ibis => 14,
            Self::Inverter => 15,
            Self::LinearNPort => 16,
            Self::Memristor => 17,
            Self::MutualInductorLinear => 18,
            Self::MutualInductorNonlinear => 19,
            Self::Neuron => 20,
            Self::NeuronPopulation => 21,
            Self::OpAmp => 22,
            Self::Pde => 23,
            Self::PowerGrid => 24,
            Self::PowerGridBranch => 25,
            Self::PowerGridBusShunt => 26,
            Self::PowerGridGenBus => 27,
            Self::PowerGridTransformer => 28,
            Self::ReactionSet => 29,
            Self::ReducedOrderModel => 30,
            Self::Synapse => 31,
            Self::TransmissionLineLumped => 32,
            Self::GateAnd => 33,
            Self::GateNand => 34,
            Self::GateNor => 35,
            Self::GateOr => 36,
            Self::GateXnor => 37,
            Self::GateXor => 38,
            Self::PluginRlc2 => 39,
            Self::PluginVoltageSource => 40,
        }
    }

    /// Uppercase `Y`-prefixed spellings Xyce accepts for this family. The
    /// first entry is the canonical one used in diagnostics.
    pub(super) const fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::AcceleratedMass => &["YACC"],
            Self::AnalogToDigitalConverter => &["YADC"],
            Self::AntiWindupLimiter => &["YAWL", "YANTIWINDUPLIMITER"],
            Self::Battery => &["YBATTERY"],
            Self::Buffer => &["YBUF"],
            Self::DigitalAdder => &["YADD"],
            Self::DigitalToAnalogConverter => &["YDAC"],
            Self::DLatch => &["YDLTCH"],
            Self::Delay => &["YDELAY"],
            Self::ExternalSimulator => &["YEXT"],
            Self::FlipFlopD => &["YDFF"],
            Self::FlipFlopJk => &["YJKFF"],
            Self::FlipFlopT => &["YTFF"],
            Self::GeneralExternal => &["YGENEXT"],
            Self::Ibis => &["YIBIS"],
            Self::Inverter => &["YNOT", "YINV"],
            Self::LinearNPort => &["YLIN"],
            Self::Memristor => &["YMEMRISTOR"],
            Self::MutualInductorLinear => &["YMIL"],
            Self::MutualInductorNonlinear => &["YMIN"],
            Self::Neuron => &["YNEURON"],
            Self::NeuronPopulation => &["YNEURONPOP"],
            Self::OpAmp => &["YOPAMP"],
            Self::Pde => &["YPDE"],
            Self::PowerGrid => &["YPOWERGRID"],
            Self::PowerGridBranch => &["YPGBR", "YPOWERGRIDBRANCH"],
            Self::PowerGridBusShunt => &["YPGBS", "YPOWERGRIDBUSSHUNT"],
            Self::PowerGridGenBus => &["YPGGB", "YPOWERGRIDGENBUS"],
            Self::PowerGridTransformer => &["YPGTR", "YPOWERGRIDTRANSFORMER"],
            Self::ReactionSet => &["YRXN"],
            Self::ReducedOrderModel => &["YROM"],
            Self::Synapse => &["YSYNAPSE"],
            Self::TransmissionLineLumped => &["YTRANSLINE"],
            Self::GateAnd => &["YAND"],
            Self::GateNand => &["YNAND"],
            Self::GateNor => &["YNOR"],
            Self::GateOr => &["YOR"],
            Self::GateXnor => &["YNXOR", "YXNOR"],
            Self::GateXor => &["YXOR"],
            Self::PluginRlc2 => &["YRLC2"],
            Self::PluginVoltageSource => &["YVSRC"],
        }
    }

    /// Human-readable device name used in refusals.
    pub(super) const fn description(self) -> &'static str {
        match self {
            Self::AcceleratedMass => "accelerated-mass integrator",
            Self::AnalogToDigitalConverter => "analog-to-digital converter",
            Self::AntiWindupLimiter => "anti-windup limiter",
            Self::Battery => "battery macromodel",
            Self::Buffer => "digital buffer",
            Self::DigitalAdder => "digital adder",
            Self::DigitalToAnalogConverter => "digital-to-analog converter",
            Self::DLatch => "digital D latch",
            Self::Delay => "ideal delay line",
            Self::ExternalSimulator => "coupled external-simulator instance",
            Self::FlipFlopD => "digital D flip-flop",
            Self::FlipFlopJk => "digital JK flip-flop",
            Self::FlipFlopT => "digital T flip-flop",
            Self::GeneralExternal => "general external-code coupling instance",
            Self::Ibis => "IBIS buffer",
            Self::Inverter => "digital inverter",
            Self::LinearNPort => "linear N-port from tabulated S/Y/Z data",
            Self::Memristor => "memristor",
            Self::MutualInductorLinear => "linear mutual inductor",
            Self::MutualInductorNonlinear => "nonlinear mutual inductor",
            Self::Neuron => "neuron membrane model",
            Self::NeuronPopulation => "neuron population model",
            Self::OpAmp => "operational-amplifier macromodel",
            Self::Pde => "TCAD device-equation (PDE) device",
            Self::PowerGrid => "power-grid aggregate",
            Self::PowerGridBranch => "power-grid branch",
            Self::PowerGridBusShunt => "power-grid bus shunt",
            Self::PowerGridGenBus => "power-grid generator bus",
            Self::PowerGridTransformer => "power-grid transformer",
            Self::ReactionSet => "chemical reaction network",
            Self::ReducedOrderModel => "reduced-order model",
            Self::Synapse => "neuron synapse model",
            Self::TransmissionLineLumped => "lumped transmission line",
            Self::GateAnd => "digital AND gate",
            Self::GateNand => "digital NAND gate",
            Self::GateNor => "digital NOR gate",
            Self::GateOr => "digital OR gate",
            Self::GateXnor => "digital XNOR gate",
            Self::GateXor => "digital XOR gate",
            Self::PluginRlc2 => "Verilog-A plugin series RLC",
            Self::PluginVoltageSource => "Verilog-A plugin voltage source",
        }
    }

    pub(super) const fn ownership(self) -> XyceYDeviceOwnership {
        use XyceYDeviceLowering as Lowering;
        use XyceYDeviceOwnership as Ownership;
        match self {
            Self::Memristor => Ownership::AnalogNative(Lowering::Memristor),
            Self::LinearNPort => Ownership::AnalogNative(Lowering::LinearNPort),

            Self::GateAnd
            | Self::GateNand
            | Self::GateNor
            | Self::GateOr
            | Self::GateXnor
            | Self::GateXor
            | Self::Inverter
            | Self::Buffer
            | Self::DigitalAdder
            | Self::DLatch
            | Self::FlipFlopD
            | Self::FlipFlopJk
            | Self::FlipFlopT => Ownership::DigitalXspiceBridge(Lowering::Digital),
            Self::AnalogToDigitalConverter => {
                Ownership::DigitalXspiceBridge(Lowering::AnalogToDigital)
            }

            // Xyce's YDAC holds the time-voltage pairs an outside program
            // hands it through Simulator::updateTimeVoltagePairs
            // (N_CIR_Xyce.C); a netlist alone gives it no waveform.
            Self::DigitalToAnalogConverter => Ownership::ExternallyDriven,

            Self::ExternalSimulator
            | Self::GeneralExternal
            | Self::PluginRlc2
            | Self::PluginVoltageSource => Ownership::ExternalCouplingSeparateEffort,

            Self::MutualInductorLinear | Self::MutualInductorNonlinear => {
                Ownership::InternalRewriteOfNativeElement { canonical: "K" }
            }

            Self::AcceleratedMass
            | Self::AntiWindupLimiter
            | Self::Battery
            | Self::Delay
            | Self::Ibis
            | Self::Neuron
            | Self::NeuronPopulation
            | Self::OpAmp
            | Self::Pde
            | Self::PowerGrid
            | Self::PowerGridBranch
            | Self::PowerGridBusShunt
            | Self::PowerGridGenBus
            | Self::PowerGridTransformer
            | Self::ReactionSet
            | Self::ReducedOrderModel
            | Self::Synapse
            | Self::TransmissionLineLumped => Ownership::AnalogModelProgramMissing,
        }
    }

    /// Resolve a leading `Y` token to its family, or `None` when the token is
    /// an ordinary transmission-line instance name.
    pub(super) fn classify(token: &str) -> Option<Self> {
        let upper = token.to_ascii_uppercase();
        Self::ALL
            .into_iter()
            .find(|family| family.keywords().contains(&upper.as_str()))
    }
}

fn lower_xyce_ydevice(
    family: XyceYDeviceFamily,
    keyword: &str,
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let canonical = family.keywords()[0];
    let description = family.description();
    match family.ownership() {
        XyceYDeviceOwnership::AnalogNative(lowering)
        | XyceYDeviceOwnership::DigitalXspiceBridge(lowering) => match lowering {
            XyceYDeviceLowering::Memristor => {
                parse_xyce_memristor(stream, line_num, elements, params, defer_simple_param_refs)
            }
            XyceYDeviceLowering::LinearNPort => {
                super::nport::parse_ylin(stream, line_num, elements)
            }
            XyceYDeviceLowering::Digital => parse_xyce_y_digital(
                stream,
                line_num,
                elements,
                params,
                defer_simple_param_refs,
                family,
            ),
            XyceYDeviceLowering::AnalogToDigital => {
                parse_xyce_yadc(stream, line_num, elements, params, defer_simple_param_refs)
            }
        },
        XyceYDeviceOwnership::AnalogModelProgramMissing => Err(ParseError::UnsupportedCapability {
            origin: NetlistSourceLocation::in_memory(line_num),
            capability: "netlist.xyce.ydevice.no_model_program",
            instance: None,
            detail: format!(
                "the Xyce Y-device keyword '{keyword}' names the \
                 {description} family ({canonical}), which has no native RSpice model program; \
                 refusing to parse it as a Y-line transmission line"
            ),
        }),
        XyceYDeviceOwnership::ExternallyDriven => Err(ParseError::UnsupportedCapability {
            origin: NetlistSourceLocation::in_memory(line_num),
            capability: "netlist.xyce.ydevice.externally_driven",
            instance: None,
            detail: format!(
                "the Xyce Y-device keyword '{keyword}' names the {description} family \
                 ({canonical}). In Xyce this device takes its output voltages from an outside \
                 program while the simulation runs. RSpice runs no outside program, so nothing \
                 would drive it. A PWL voltage source can play a fixed waveform instead"
            ),
        }),
        XyceYDeviceOwnership::ExternalCouplingSeparateEffort => {
            Err(ParseError::UnsupportedCapability {
                origin: NetlistSourceLocation::in_memory(line_num),
                capability: "netlist.xyce.ydevice.external_coupling_separate_effort",
                instance: None,
                detail: format!(
                    "the Xyce Y-device keyword '{keyword}' names the \
                 {description} family ({canonical}), which is owned by the separate \
                 Verilog-A/external-coupling effort and is not parsed by the analog netlist \
                 grammar"
                ),
            })
        }
        XyceYDeviceOwnership::InternalRewriteOfNativeElement { canonical: element } => {
            Err(ParseError::UnsupportedCapability {
                origin: NetlistSourceLocation::in_memory(line_num),
                capability: "netlist.xyce.ydevice.internal_rewrite_of_native_element",
                instance: None,
                detail: format!(
                    "the Xyce Y-device keyword '{keyword}' names the \
                     {description} family ({canonical}), which Xyce synthesizes internally from \
                     a '{element}' card; write the canonical '{element}' element instead"
                ),
            })
        }
    }
}

/// How many fields a Y-device line gives before its first `NAME=value`
/// parameter: its instance name, its nodes and its model.
fn xyce_ydevice_positional_fields(stream: &TokenStream) -> usize {
    let mut probe = stream.clone();
    let tokens: Vec<Token> = probe
        .collect_line()
        .into_iter()
        .filter(|token| !matches!(token.kind, TokenKind::Comma))
        .collect();
    tokens
        .windows(2)
        .position(|pair| matches!(pair[1].kind, TokenKind::Equals))
        .unwrap_or(tokens.len())
}

/// The U-device a Y-device DIG keyword is the deprecated form of: its XSPICE
/// model and its pin counts.
#[derive(Debug, Clone, Copy)]
struct XyceYDigitalSpec {
    model: &'static str,
    inputs: usize,
    outputs: usize,
}

const fn xyce_y_digital_spec(family: XyceYDeviceFamily) -> Option<XyceYDigitalSpec> {
    let (model, inputs, outputs) = match family {
        XyceYDeviceFamily::GateAnd => ("d_and", 2, 1),
        XyceYDeviceFamily::GateNand => ("d_nand", 2, 1),
        XyceYDeviceFamily::GateNor => ("d_nor", 2, 1),
        XyceYDeviceFamily::GateOr => ("d_or", 2, 1),
        XyceYDeviceFamily::GateXnor => ("d_xnor", 2, 1),
        XyceYDeviceFamily::GateXor => ("d_xor", 2, 1),
        XyceYDeviceFamily::Inverter => ("d_inverter", 1, 1),
        XyceYDeviceFamily::Buffer => ("d_buffer", 1, 1),
        XyceYDeviceFamily::DigitalAdder => ("d_add", 3, 2),
        XyceYDeviceFamily::DLatch => ("d_dlatch", 4, 2),
        XyceYDeviceFamily::FlipFlopD => ("d_dff", 4, 2),
        XyceYDeviceFamily::FlipFlopJk => ("d_jkff", 5, 2),
        // The T flip-flop's U lowering names its code model and rail ports
        // itself.
        XyceYDeviceFamily::FlipFlopT => ("xyce_d_tff", 2, 2),
        _ => return None,
    };
    Some(XyceYDigitalSpec {
        model,
        inputs,
        outputs,
    })
}

/// Parse one of Xyce's deprecated Y-device DIG lines,
/// `Y<TYPE> name [low high] pins... model [IC=...]`, onto the U-device it is
/// the deprecated form of.
///
/// Xyce gives a Y-device a node for each of VLO, VHI and VREF its DIG card
/// leaves out, in that order and ahead of its pins (`N_DEV_Digital.C`). The
/// card may come later in the deck, so the line's rail nodes are kept in
/// order and the builder matches them to the card.
fn parse_xyce_y_digital(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    family: XyceYDeviceFamily,
) -> Result<(), ParseError> {
    let keyword = family.keywords()[0];
    let Some(spec) = xyce_y_digital_spec(family) else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("the Xyce Y-device family '{keyword}' has no digital lowering"),
        });
    };
    let pins = spec.inputs + spec.outputs;
    // The fields around the nodes are the instance name and the model.
    let fields = xyce_ydevice_positional_fields(stream);
    let Some(rail_nodes) = fields.checked_sub(pins + 2) else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Xyce {keyword} device needs {pins} pins and a model, but the line gives {} \
                 fields after its name",
                fields.saturating_sub(1)
            ),
        });
    };
    let instance_name = expect_element_name(stream, line_num)?;
    if rail_nodes > 3 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Xyce {keyword} device {instance_name} names {} nodes; it takes {pins} pins \
                 and at most three rail nodes, for VLO, VHI and VREF",
                rail_nodes + pins
            ),
        });
    }
    let mut rail_node_names = Vec::with_capacity(rail_nodes);
    for _ in 0..rail_nodes {
        rail_node_names.push(expect_node(stream, line_num)?);
    }
    let mut nodes = Vec::with_capacity(pins);
    for _ in 0..pins {
        nodes.push(expect_node(stream, line_num)?);
    }
    let timing_model = expect_model_name(stream, line_num)?;
    let (instance_params, expr_params) = match family {
        XyceYDeviceFamily::FlipFlopD
        | XyceYDeviceFamily::FlipFlopJk
        | XyceYDeviceFamily::FlipFlopT
        | XyceYDeviceFamily::DLatch => (
            parse_xyce_y_flip_flop_params(stream, line_num, params, keyword)?,
            Vec::new(),
        ),
        // The adder's two outputs take IC1 and IC2 as the sum and carry.
        XyceYDeviceFamily::DigitalAdder => (
            parse_xyce_y_flip_flop_params(stream, line_num, params, keyword)?
                .into_iter()
                .map(|(name, value)| {
                    let output = if name == "ic1" { "ic_sum" } else { "ic_carry" };
                    (output.to_string(), value)
                })
                .collect(),
            Vec::new(),
        ),
        _ => parse_xyce_y_gate_params(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            keyword,
            &instance_name,
        )?,
    };

    let (inputs, outputs) = nodes.split_at(spec.inputs);
    // Xyce orders a flip-flop's or latch's inputs PREB, CLRB, then the
    // clock or enable and the data (N_DEV_Digital.C); the U-device lowering
    // takes the data first and PREB and CLRB last.
    let reordered = |order: &[usize]| -> Vec<XspicePort> {
        order
            .iter()
            .map(|&index| XspicePort::Digital(inputs[index].clone()))
            .collect()
    };
    let mut ports = match family {
        XyceYDeviceFamily::FlipFlopD | XyceYDeviceFamily::DLatch => reordered(&[3, 2, 0, 1]),
        XyceYDeviceFamily::FlipFlopJk => reordered(&[3, 4, 2, 0, 1]),
        // The T flip-flop's code model takes DPWR and DGND as its first
        // ports, which the builder fills from the card.
        XyceYDeviceFamily::FlipFlopT => vec![
            XspicePort::Null,
            XspicePort::Null,
            XspicePort::Digital(inputs[0].clone()),
            XspicePort::Digital(inputs[1].clone()),
        ],
        _ if spec.inputs == 1 => vec![XspicePort::Digital(inputs[0].clone())],
        _ => vec![XspicePort::DigitalVector(inputs.to_vec())],
    };
    let output_port = |node: &String| match family {
        XyceYDeviceFamily::FlipFlopT => XspicePort::Conductance(node.clone()),
        _ => XspicePort::Digital(node.clone()),
    };
    ports.extend(outputs.iter().map(output_port));

    elements.push(Element {
        name: instance_name,
        kind: ElementKind::Xspice {
            model: spec.model.to_string(),
            pspice_u_timing: Some(PspiceUTiming {
                timing_model: Some(timing_model),
                delay_select: PspiceDelaySelect::Delay(PspiceUTimingMode::Typ),
                io_model: None,
                io_level: None,
                power_pins: None,
                xyce_y_rail_nodes: Some(rail_node_names),
            }),
            ports,
            params: instance_params,
            expr_params,
            string_params: Vec::new(),
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: Vec::new(),
        provenance: crate::netlist::ElementProvenance::Authored,
    });
    Ok(())
}

/// A Y-device gate's parameters: its `IC`, which may name a subcircuit
/// parameter resolved when the deck is flattened. Others are skipped.
fn parse_xyce_y_gate_params(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    keyword: &str,
    instance_name: &str,
) -> Result<ParsedInstanceParams, ParseError> {
    let mut instance_params = Vec::new();
    let mut expr_params = Vec::new();
    while !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }
        let parameter = expect_ident(stream, line_num)?.to_ascii_uppercase();
        if !stream.consume(&TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Xyce {keyword} device parameter '{parameter}' requires '='"),
            });
        }
        let value_token = stream.peek().clone();
        stream.advance();
        if parameter.eq_ignore_ascii_case("IC") {
            let raw_value = value_token.kind.to_string();
            let (resolved, deferred) = parse_digital_gate_ic_value(
                &raw_value,
                params,
                defer_simple_param_refs,
                "Xyce Y-device",
                instance_name,
                line_num,
            )?;
            if let Some(value) = resolved {
                instance_params.push(("ic".to_string(), value));
            }
            if let Some(expression) = deferred {
                expr_params.push(("ic".to_string(), expression));
            }
        }
    }
    Ok((instance_params, expr_params))
}

/// A Y-device flip-flop's `IC1` and `IC2`, or `IC=<Q>,<QBAR>`.
fn parse_xyce_y_flip_flop_params(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    keyword: &str,
) -> Result<Vec<(String, Value)>, ParseError> {
    let mut instance_params = Vec::new();
    while !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }
        let parameter = expect_ident(stream, line_num)?.to_ascii_uppercase();
        if !stream.consume(&TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Xyce {keyword} parameter '{parameter}' requires '='"),
            });
        }
        let value_token = stream.peek().clone();
        stream.advance();
        let canonical = match parameter.as_str() {
            "IC" | "IC1" => "ic1",
            "IC2" => "ic2",
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Unsupported Xyce {keyword} parameter '{parameter}'"),
                });
            }
        };
        let Some(value) = parse_xyce_y_ic_value(&value_token, params) else {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Invalid value for Xyce {keyword} parameter '{parameter}'"),
            });
        };
        instance_params.push((canonical.to_string(), value));
        // IC is Xyce's two-element vector: IC=<Q>,<QBAR>.
        if parameter == "IC" && stream.consume(&TokenKind::Comma) {
            let value_token = stream.peek().clone();
            stream.advance();
            let Some(value) = parse_xyce_y_ic_value(&value_token, params) else {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Invalid QBAR value in Xyce {keyword} parameter 'IC'"),
                });
            };
            instance_params.push(("ic2".to_string(), value));
        }
    }
    Ok(instance_params)
}

fn parse_xyce_y_ic_value(token: &Token, params: &ParamContext) -> Option<Value> {
    match &token.kind {
        TokenKind::Ident(raw) => {
            let raw = raw.as_str();
            match raw.to_ascii_uppercase().as_str() {
                "FALSE" | "LOW" => Some(0.0),
                "TRUE" | "HIGH" => Some(1.0),
                _ => params.get(raw),
            }
        }
        TokenKind::Number(value) => Some(*value),
        _ => None,
    }
}

/// Warn, as Xyce does, that each Y-device DIG line is the deprecated form of
/// a U-device.
pub(super) fn warn_deprecated_xyce_y_devices(netlist: &mut Netlist) {
    fn walk(
        elements: &[Element],
        subcircuits: &[SubcircuitDef],
        scope: Option<&str>,
        bodies: &InstanceBodies<'_>,
        warnings: &mut Vec<ParseDiagnostic>,
    ) {
        let origins = &bodies.netlist().element_origins;
        for element in elements {
            let ElementKind::Xspice {
                pspice_u_timing: Some(timing),
                ..
            } = &element.kind
            else {
                continue;
            };
            if timing.xyce_y_rail_nodes.is_none() || scope.is_some_and(|scope| !bodies.reads(scope))
            {
                continue;
            }
            let message = format!(
                "Device instance {}: Y-type digital device is deprecated. Consider using \
                 U-type digital device instead.",
                element.name
            );
            let code = "xyce-y-device-deprecated";
            warnings.push(
                match origins.get(&crate::netlist::element_origin_key(scope, &element.name)) {
                    Some(origin) => ParseDiagnostic::warning_at(origin.clone(), code, message),
                    None => ParseDiagnostic::warning(0, code, message),
                },
            );
        }
        for subcircuit in subcircuits {
            for (scope, cards) in subcircuit.scoped_cards() {
                walk(&cards.elements, &[], Some(scope), bodies, warnings);
            }
            walk(&[], &subcircuit.nested_subcircuits, None, bodies, warnings);
        }
    }
    let mut warnings = Vec::new();
    walk(
        &netlist.elements,
        &netlist.subcircuits,
        None,
        &InstanceBodies::new(netlist),
        &mut warnings,
    );
    netlist.diagnostics.extend(warnings);
}

/// The prefix Xyce qualifies a `YADC` instance's name with, as it prints the
/// converter's state: `N(YADC!ADC1_STATE)`.
pub(super) const YADC_PREFIX: &str = "YADC!";

/// Xyce's `YADC` defaults (Xyce Mixed-Signal app note, tables 5-1 and 5-2).
const YADC_DEFAULT_R: Value = 1.0e12;
const YADC_DEFAULT_UPPER: Value = 5.0;
const YADC_DEFAULT_LOWER: Value = 0.0;
const YADC_DEFAULT_WIDTH: Value = 1.0;

/// The widest word the `adc` code model takes.
const YADC_WIDTH_MAX: Value = 52.0;

/// Parse Xyce's `YADC name n+ n- [model] [R=value] [WIDTH=value]`.
///
/// Its word width and span come from the model card, which the deck may
/// write after the instance, so this records the instance against its card
/// and [`lower_xyce_adcs`] finishes it once every card is read. Until then it
/// is an `adc` element with the input port alone.
fn parse_xyce_yadc(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let instance_name = expect_element_name(stream, line_num)?;
    let pos = expect_node(stream, line_num)?;
    let neg = expect_node(stream, line_num)?;
    skip_commas(stream);
    let names_model = matches!(stream.peek().kind, TokenKind::Ident(_)) && {
        let mut ahead = stream.clone();
        ahead.advance();
        !matches!(ahead.peek().kind, TokenKind::Equals)
    };
    let model = if names_model {
        expect_model_name(stream, line_num)?
    } else {
        String::new()
    };
    let mut instance_params: Vec<(String, Value)> = Vec::new();
    let mut expr_params: Vec<(String, String)> = Vec::new();
    while !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }
        let raw_name = expect_ident(stream, line_num)?;
        let name = raw_name.to_ascii_lowercase();
        if name != "r" && name != "width" {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "YADC {instance_name} takes the instance parameters R and WIDTH, not \
                     {raw_name}"
                ),
            });
        }
        if !stream.consume(&TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("YADC {instance_name} parameter {raw_name} needs a value"),
            });
        }
        instance_params.retain(|(known, _)| *known != name);
        expr_params.retain(|(known, _)| *known != name);
        match take_deferrable_value(stream, params, defer_simple_param_refs) {
            Some(DeferrableValue::Resolved(value)) => instance_params.push((name, value)),
            Some(DeferrableValue::Deferred(expression)) => expr_params.push((name, expression)),
            None => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("YADC {instance_name} parameter {raw_name} needs a value"),
                });
            }
        }
    }
    elements.push(Element {
        name: format!("{YADC_PREFIX}{instance_name}"),
        kind: ElementKind::Xspice {
            model,
            pspice_u_timing: None,
            ports: vec![XspicePort::DifferentialVoltage { pos, neg }],
            params: instance_params,
            expr_params,
            string_params: Vec::new(),
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: Vec::new(),
        provenance: crate::netlist::ElementProvenance::Authored,
    });
    Ok(())
}

/// Finish every `YADC` instance [`parse_xyce_yadc`] recorded, now that every
/// model card is read: an `adc` converting the difference of its two nodes
/// continuously, truncating, over `0` to `UPPERVOLTAGELIMIT -
/// LOWERVOLTAGELIMIT` (Xyce's `vFrac`, N_DEV_ADC.C), into `WIDTH` bits on
/// internal nodes `YADC!name#0` (least significant) upward, with `R` a
/// resistor across the input. `SETTLINGTIME` only paces the breakpoints Xyce
/// hands an external simulator, so it changes nothing here.
///
/// Xyce's `ADC` card type is the `adc` code model's name, so each card a
/// `YADC` names is rewritten in place into that model's parameters.
pub(super) fn lower_xyce_adcs(netlist: &mut Netlist) -> Result<(), ParseError> {
    let mut every = netlist
        .elements
        .iter()
        .map(|element| (None, element))
        .collect();
    subcircuit_elements(&netlist.subcircuits, &mut every);
    let mut refusals = Vec::new();
    let mut cards: Vec<(String, usize)> = Vec::new();
    for (scope, element) in every
        .into_iter()
        .filter(|(_, element)| is_recorded_yadc(element))
    {
        let ElementKind::Xspice { model, .. } = &element.kind else {
            continue;
        };
        if model.is_empty()
            || cards
                .iter()
                .any(|(card, _)| card.eq_ignore_ascii_case(model))
        {
            continue;
        }
        let instance = &element.name[YADC_PREFIX.len()..];
        let index = netlist
            .models
            .iter()
            .position(|card| card.name.eq_ignore_ascii_case(model));
        match (index, scope) {
            (Some(index), _) => cards.push((model.clone(), index)),
            (None, scope) => {
                let error = yadc_refusal(instance, format!("the deck defines no model {model}"));
                let Some(scope) = scope else {
                    return Err(error);
                };
                let origins = &netlist.element_origins;
                refusals.push(LateRefusal::of_element(error, scope, element, origins));
            }
        }
    }
    leave_late_refusals(&mut netlist.subcircuits, refusals)?;
    let mut widths: Vec<(String, Value)> = Vec::new();
    for (name, index) in cards {
        let card = &mut netlist.models[index];
        let width = xyce_adc_card_value(card, "width").unwrap_or(YADC_DEFAULT_WIDTH);
        widths.push((name, width));
        rewrite_xyce_adc_card(card)?;
    }
    lower_xyce_adcs_in(&mut netlist.elements, &widths)?;
    lower_xyce_adcs_in_subcircuits(&mut netlist.subcircuits, &widths)
}

/// Every element of `subcircuits`, nested ones included, onto `every`.
fn subcircuit_elements<'a>(
    subcircuits: &'a [SubcircuitDef],
    every: &mut Vec<(Option<&'a str>, &'a Element)>,
) {
    for subcircuit in subcircuits {
        for (scope, cards) in subcircuit.scoped_cards() {
            every.extend(cards.elements.iter().map(|element| (Some(scope), element)));
        }
        subcircuit_elements(&subcircuit.nested_subcircuits, every);
    }
}

fn lower_xyce_adcs_in_subcircuits(
    subcircuits: &mut [SubcircuitDef],
    widths: &[(String, Value)],
) -> Result<(), ParseError> {
    for subcircuit in subcircuits {
        for cards in subcircuit.body.cards_mut() {
            lower_xyce_adcs_in(&mut cards.elements, widths)?;
        }
        lower_xyce_adcs_in_subcircuits(&mut subcircuit.nested_subcircuits, widths)?;
    }
    Ok(())
}

fn yadc_refusal(instance: &str, message: String) -> ParseError {
    ParseError::InvalidValue(format!("YADC {instance}: {message}"))
}

pub(super) fn is_recorded_yadc(element: &Element) -> bool {
    element.name.starts_with(YADC_PREFIX)
        && matches!(&element.kind, ElementKind::Xspice { ports, .. } if ports.len() == 1)
}

/// The card's own value of `parameter`, if it states one.
fn xyce_adc_card_value(card: &ModelDef, parameter: &str) -> Option<Value> {
    card.params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(parameter))
        .map(|(_, value)| *value)
}

/// Rewrite an Xyce `ADC` card into the `adc` code model's parameters.
fn rewrite_xyce_adc_card(card: &mut ModelDef) -> Result<(), ParseError> {
    let refuse =
        |message: String| ParseError::InvalidValue(format!("model {}: {message}", card.name));
    if !card.model_type.eq_ignore_ascii_case("adc") {
        return Err(refuse(format!(
            "a YADC names it, but it is a {} card, not an ADC card",
            card.model_type
        )));
    }
    if let Some((parameter, _)) = card.expr_params.first() {
        return Err(refuse(format!("parameter {parameter} must be a number")));
    }
    if let Some((parameter, _)) = card.params.iter().find(|(parameter, _)| {
        ![
            "uppervoltagelimit",
            "lowervoltagelimit",
            "settlingtime",
            "width",
        ]
        .iter()
        .any(|known| parameter.eq_ignore_ascii_case(known))
    }) {
        return Err(refuse(format!(
            "an ADC card takes UPPERVOLTAGELIMIT, LOWERVOLTAGELIMIT, SETTLINGTIME and WIDTH, \
             not {parameter}"
        )));
    }
    let span = xyce_adc_span(
        xyce_adc_card_value(card, "uppervoltagelimit").unwrap_or(YADC_DEFAULT_UPPER),
        xyce_adc_card_value(card, "lowervoltagelimit").unwrap_or(YADC_DEFAULT_LOWER),
    )
    .map_err(refuse)?;
    card.params = vec![("vmin".to_owned(), 0.0), ("vmax".to_owned(), span)];
    card.string_params = vec![("quantize".to_owned(), "floor".to_owned())];
    Ok(())
}

fn xyce_adc_span(upper: Value, lower: Value) -> Result<Value, String> {
    let span = upper - lower;
    if span > 0.0 {
        Ok(span)
    } else {
        Err(format!(
            "UPPERVOLTAGELIMIT must be above LOWERVOLTAGELIMIT, a span of {span} V"
        ))
    }
}

/// `widths` holds the `WIDTH` of every card a `YADC` names, by card name.
fn lower_xyce_adcs_in(
    elements: &mut Vec<Element>,
    widths: &[(String, Value)],
) -> Result<(), ParseError> {
    if !elements.iter().any(is_recorded_yadc) {
        return Ok(());
    }
    let mut lowered = Vec::with_capacity(elements.len() + 1);
    for element in std::mem::take(elements) {
        if !is_recorded_yadc(&element) {
            lowered.push(element);
            continue;
        }
        let (converter, load) = lower_xyce_adc(element, widths)?;
        lowered.push(converter);
        lowered.push(load);
    }
    *elements = lowered;
    Ok(())
}

fn lower_xyce_adc(
    element: Element,
    widths: &[(String, Value)],
) -> Result<(Element, Element), ParseError> {
    let Element {
        name,
        kind:
            ElementKind::Xspice {
                model,
                ports,
                params,
                expr_params,
                ..
            },
        provenance,
        ..
    } = element
    else {
        unreachable!("only a recorded YADC is lowered");
    };
    let instance = name[YADC_PREFIX.len()..].to_owned();
    let refuse = |message: String| yadc_refusal(&instance, message);
    let instance_value = |parameter: &str| {
        params
            .iter()
            .find(|(name, _)| name == parameter)
            .map(|(_, value)| *value)
    };
    if expr_params
        .iter()
        .any(|(parameter, _)| parameter == "width")
    {
        return Err(refuse("WIDTH must be a number".to_owned()));
    }
    let card_width = widths
        .iter()
        .find(|(card, _)| card.eq_ignore_ascii_case(&model))
        .map_or(YADC_DEFAULT_WIDTH, |(_, width)| *width);
    let width = instance_value("width").unwrap_or(card_width);
    if !(width.fract() == 0.0 && (1.0..=YADC_WIDTH_MAX).contains(&width)) {
        return Err(refuse(format!(
            "WIDTH takes a whole number of bits from 1 to {YADC_WIDTH_MAX}, got {width}"
        )));
    }
    let Some(XspicePort::DifferentialVoltage { pos, neg }) = ports.into_iter().next() else {
        unreachable!("a recorded YADC holds its input pair");
    };
    let bits = (0..width as usize)
        .map(|bit| format!("{name}#{bit}"))
        .collect();
    let load = Element {
        name: format!("{name}!R"),
        kind: ElementKind::Resistor {
            value: instance_value("r").unwrap_or(YADC_DEFAULT_R),
            value_expr: expr_params
                .iter()
                .find(|(parameter, _)| parameter == "r")
                .map(|(_, expression)| expression.clone()),
            model: None,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
        },
        nodes: vec![pos.clone(), neg.clone()],
        provenance: provenance.clone(),
    };
    // With no card, the code model itself at Xyce's default span.
    let (model, params, string_params) = if model.is_empty() {
        let span = xyce_adc_span(YADC_DEFAULT_UPPER, YADC_DEFAULT_LOWER).map_err(refuse)?;
        (
            "adc".to_owned(),
            vec![("vmin".to_owned(), 0.0), ("vmax".to_owned(), span)],
            vec![("quantize".to_owned(), "floor".to_owned())],
        )
    } else {
        (model, Vec::new(), Vec::new())
    };
    let converter = Element {
        name,
        kind: ElementKind::Xspice {
            model,
            pspice_u_timing: None,
            ports: vec![
                XspicePort::DifferentialVoltage { pos, neg },
                XspicePort::Null,
                XspicePort::Null,
                XspicePort::Null,
                XspicePort::DigitalVector(bits),
                XspicePort::Null,
                XspicePort::Null,
            ],
            params,
            expr_params: Vec::new(),
            string_params,
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: Vec::new(),
        },
        nodes: Vec::new(),
        provenance,
    };
    Ok((converter, load))
}

/// Parse Xyce's keyword-style memristor instance.
///
/// Syntax: `YMEMRISTOR name n+ n- model [NAME=value ...]`. The keyword and
/// instance name are distinct tokens, unlike an ordinary SPICE Y-line whose
/// first token is the instance name itself. The referenced model's `LEVEL`
/// selects TEAM, PEM, or another Xyce family later during model resolution.
fn parse_xyce_memristor(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let instance_name = expect_element_name(stream, line_num)?;
    // Xyce exposes keyword-style devices through a type-qualified namespace
    // (`I(YMEMRISTOR!MR1)`, `N(YMEMRISTOR!MR1_X)`). Store that canonical
    // identity directly so every downstream symbol consumer sees one name.
    let name = format!("YMEMRISTOR!{instance_name}");
    let pos = expect_node(stream, line_num)?;
    let neg = expect_node(stream, line_num)?;
    let model = expect_model_name(stream, line_num)?;
    let mut instance_params: Vec<(String, Value)> = Vec::new();
    let mut deferred_params: Vec<(String, String)> = Vec::new();

    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        let raw_name = expect_ident(stream, line_num)?;
        if !stream.consume(&TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "YMEMRISTOR instance parameter '{}' requires NAME=value syntax",
                    raw_name
                ),
            });
        }
        let param_name = raw_name.to_ascii_uppercase();
        match take_deferrable_value(stream, params, defer_simple_param_refs) {
            Some(DeferrableValue::Resolved(value)) => {
                instance_params.retain(|(name, _)| !name.eq_ignore_ascii_case(&param_name));
                deferred_params.retain(|(name, _)| !name.eq_ignore_ascii_case(&param_name));
                instance_params.push((param_name, value));
            }
            Some(DeferrableValue::Deferred(expression)) => {
                instance_params.retain(|(name, _)| !name.eq_ignore_ascii_case(&param_name));
                deferred_params.retain(|(name, _)| !name.eq_ignore_ascii_case(&param_name));
                deferred_params.push((param_name, expression));
            }
            None => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "Expected value for YMEMRISTOR instance parameter '{}'",
                        raw_name
                    ),
                });
            }
        }
    }

    elements.push(Element {
        name,
        kind: ElementKind::XyceMemristor {
            model,
            instance_params,
            deferred_params,
        },
        nodes: vec![pos, neg],
        provenance: crate::netlist::ElementProvenance::Authored,
    });
    Ok(())
}

/// Parse Xyce RF ports or coupled transmission lines (P element).
pub(super) fn parse_coupled_tlines(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_source_spec: bool,
) -> Result<(), ParseError> {
    if xyce_port_tail_is_present(stream, line_num) {
        let mut deferred = stream.clone();
        let name = expect_element_name(&mut deferred, line_num)?;
        let positive = expect_node(&mut deferred, line_num)?;
        let negative = expect_node(&mut deferred, line_num)?;
        let source = collect_deferred_source_spec(&mut deferred);
        if !defer_source_spec {
            let mut parsed = stream.clone();
            match parse_xyce_port(&mut parsed, line_num, elements, params) {
                Ok(()) => {
                    *stream = parsed;
                    return Ok(());
                }
                Err(error) if source_spec_error_can_defer(&error, &source, params, stream) => {}
                Err(error) => return Err(error),
            }
        }
        *stream = deferred;
        elements.push(Element {
            name,
            nodes: vec![positive, negative],
            kind: ElementKind::RfPortDeferred {
                source,
                line: line_num,
                multiplicity: 1.0,
            },
            provenance: ElementProvenance::Authored,
        });
        return Ok(());
    }

    let name = expect_element_name(stream, line_num)?;

    // Coupled lines have more nodes - collect them all
    let mut nodes = Vec::new();
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if let Ok(node) = expect_node(stream, line_num) {
            nodes.push(node);
        } else {
            break;
        }
    }

    // In P-line syntax the final token is typically the model name.
    let model = if let Some(last) = nodes.last() {
        if nodes.len() >= 3 && last.parse::<f64>().is_err() {
            nodes.pop()
        } else {
            None
        }
    } else {
        None
    };

    elements.push(Element {
        name,
        kind: ElementKind::TransmissionLine {
            z0: None,
            td: None,
            freq: None,
            nl: None,
            model,
            deferred_params: Vec::new(),
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

fn xyce_port_tail_is_present(stream: &TokenStream, line_num: usize) -> bool {
    let mut probe = stream.clone();
    if expect_ident(&mut probe, line_num).is_err()
        || expect_node(&mut probe, line_num).is_err()
        || expect_node(&mut probe, line_num).is_err()
    {
        return false;
    }

    while !probe.is_eof() && !matches!(probe.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(&mut probe);
        let TokenKind::Ident(raw) = &probe.peek().kind else {
            probe.advance();
            continue;
        };
        if is_xyce_port_assignment(raw) || is_xyce_port_source_keyword(raw) {
            return true;
        }
        probe.advance();
    }

    false
}

pub(in crate::netlist) fn lower_deferred_rf_port(
    element: &Element,
    source: &str,
    line: usize,
    params: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<Vec<Element>, ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    let abort = NumericParseAbort::new(abort);
    let mut stream = TokenStream::new(tokenize(source).map_err(|error| ParseError::Syntax {
        line,
        message: error.message(),
    })?)
    .with_abort(&abort);
    let mut elements = Vec::with_capacity(2);
    let [positive, negative] = element.nodes.as_slice() else {
        return Err(ParseError::Syntax {
            line,
            message: format!("RF port '{}' requires two terminals", element.name),
        }
        .into());
    };
    abort.finish(parse_xyce_port_tail(
        &mut stream,
        line,
        &mut elements,
        params,
        element.name.clone(),
        [positive.clone(), negative.clone()],
    ))?;
    Ok(elements)
}

fn parse_xyce_port(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;

    parse_xyce_port_tail(
        stream,
        line_num,
        elements,
        params,
        name,
        [node_pos, node_neg],
    )
}

fn parse_xyce_port_tail(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    name: String,
    [node_pos, node_neg]: [String; 2],
) -> Result<(), ParseError> {
    let mut z0 = 50.0;
    let mut portnum = None;
    let mut power = None;
    let mut noise_temperature = None;
    let mut frequency = None;
    let mut phase = None;
    let mut source_tokens = Vec::new();
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        if let TokenKind::Ident(raw) = &stream.peek().kind {
            let upper = raw.to_ascii_uppercase();
            if is_xyce_port_assignment(&upper) {
                stream.advance();
                skip_commas(stream);
                stream.consume(&TokenKind::Equals);
                let value = expect_value(stream, line_num, params)?;
                let reject = |requirement: &str| {
                    Err(ParseError::Syntax {
                        line: line_num,
                        message: format!("Xyce port '{name}' requires {requirement} {upper} value"),
                    })
                };
                match upper.as_str() {
                    "Z0" => {
                        if !value.is_finite() || value <= 0.0 {
                            return reject("a positive finite");
                        }
                        z0 = value;
                    }
                    // Large-signal drive. Xyce's own P element stops at PORT
                    // and Z0; these are ngspice's port parameters, accepted
                    // here so a schematic RF Port can author a drive without
                    // changing its available-power convention to ngspice's.
                    "PWR" | "POWER" => {
                        if !value.is_finite() || value < 0.0 {
                            return reject("a non-negative finite");
                        }
                        power = Some(value);
                    }
                    "FREQ" | "FREQUENCY" => {
                        if !value.is_finite() || value <= 0.0 {
                            return reject("a positive finite");
                        }
                        frequency = Some(value);
                    }
                    "PHASE" => {
                        if !value.is_finite() {
                            return reject("a finite");
                        }
                        phase = Some(value);
                    }
                    // The temperature, in kelvin, the reference resistance
                    // makes its noise at; the circuit's when unsaid.
                    "NOISETEMP" => {
                        if !value.is_finite() || value < 0.0 {
                            return reject("a non-negative finite");
                        }
                        noise_temperature = Some(value);
                    }
                    _ => {
                        if !value.is_finite() || value < 1.0 || value.fract().abs() > 1e-12 {
                            return reject("a positive integer");
                        }
                        portnum = Some(value as usize);
                    }
                }
                continue;
            }
        }

        let lexeme = stream.peek().lexeme.clone();
        if !lexeme.is_empty() {
            source_tokens.push(lexeme);
        }
        stream.advance();
    }

    // A port with no source tokens still gets a generator, just a silent one.
    // An ideal 0 V source is a short, so the circuit is the bare Z0 it was
    // before; what it buys is a branch S-parameter analysis can drive, which a
    // plain resistor could never offer.
    let source_spec = if source_tokens.is_empty() {
        SourceSpec::Dc(0.0)
    } else {
        parse_source_spec_text(&source_tokens.join(" "), line_num, params)?
    };
    let internal_node = format!("__RSPICE_{}_PORT", name.to_ascii_uppercase());
    let resistor_name = format!("__RSPICE_{}_Z0", name.to_ascii_uppercase());

    // The generator sits behind the reference impedance, so its own terminal is
    // one resistor short of the plane an S-parameter is measured at. Recording
    // the true plane here is what lets port discovery measure the right node.
    let source_spec = match portnum {
        Some(portnum) => SourceSpec::RfPort {
            inner: Box::new(source_spec),
            port: crate::netlist::SourceRfPort {
                portnum,
                z0,
                power,
                frequency,
                phase,
                reference_plane: Some(node_pos.clone()),
            },
        },
        None => source_spec,
    };

    elements.push(Element {
        name: name.clone(),
        kind: ElementKind::VoltageSource(source_spec),
        nodes: vec![internal_node.clone(), node_neg],
        provenance: crate::netlist::ElementProvenance::Authored,
    });
    elements.push(Element {
        name: resistor_name,
        kind: ElementKind::Resistor {
            value: z0,
            value_expr: None,
            model: None,
            // At absolute zero the reference resistance is noiseless.
            instance_params: match noise_temperature {
                Some(kelvin) if kelvin > 0.0 => vec![("NOISETEMP".to_owned(), kelvin)],
                Some(_) => vec![("NOISY".to_owned(), 0.0)],
                None => Vec::new(),
            },
            deferred_params: Vec::new(),
        },
        nodes: vec![node_pos, internal_node],
        provenance: ElementProvenance::GeneratedPassiveHelper {
            owner: name,
            role: GeneratedPassiveHelperRole::SeriesResistance,
        },
    });

    Ok(())
}

fn is_xyce_port_assignment(raw: &str) -> bool {
    matches!(
        raw.to_ascii_uppercase().as_str(),
        "PORT" | "PORTNUM" | "Z0" | "PWR" | "POWER" | "FREQ" | "FREQUENCY" | "PHASE" | "NOISETEMP"
    )
}

fn is_xyce_port_source_keyword(raw: &str) -> bool {
    matches!(
        raw.to_ascii_uppercase().as_str(),
        "DC" | "AC" | "PULSE" | "SIN" | "SINE" | "PWL" | "PAT" | "EXP" | "SFFM" | "AM" | "TRNOISE"
    )
}

/// Parse subcircuit instance: X1 node1 node2... SUBCKTNAME [PARAM=val ...]
pub(super) fn parse_subcircuit_instance(
    line: &str,
    line_num: usize,
    elements: &mut Vec<Element>,
    params_ctx: &ParamContext,
) -> Result<(), ParseError> {
    // `W = 10u` must become one field before the scan below looks for the
    // first field containing `=`; otherwise the bare `=` is that field and
    // the subcircuit name is read off the parameter name preceding it.
    let (fields, parenthesized_node_count) = split_subcircuit_instance_fields(
        line,
        line_num,
        params_ctx.expression_dialect() == ExpressionDialect::Xyce,
    )?;
    let fields = rejoin_bracketed_array_fields(fields);
    if fields.len() < 2 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Subcircuit instance requires name and subcircuit reference".to_string(),
        });
    }

    let name = fields[0].clone();
    let param_start = if let Some(node_count) = parenthesized_node_count {
        2usize
            .checked_add(node_count)
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: "parenthesized subcircuit-instance actual-node count overflowed"
                    .to_string(),
            })?
    } else {
        let mut param_start = fields.len();
        for (idx, field) in fields.iter().enumerate().skip(1) {
            if field.eq_ignore_ascii_case("PARAMS")
                || field.eq_ignore_ascii_case("PARAMS:")
                || field.contains('=')
            {
                param_start = idx;
                break;
            }
        }
        param_start
    };

    if param_start < 2 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Subcircuit instance requires name and subcircuit reference".to_string(),
        });
    }

    let subckt_name = fields[param_start - 1].clone();
    if parenthesized_node_count.is_none()
        && fields[1..param_start - 1]
            .iter()
            .any(|field| field.contains(['(', ')']))
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "a parenthesized subcircuit-instance actual-node list must be one balanced outer list immediately after the instance name".to_string(),
        });
    }
    let nodes = fields[1..param_start - 1]
        .iter()
        .map(|field| field.to_ascii_uppercase())
        .collect::<Vec<_>>();

    // Parse instance parameters: PARAM=value pairs
    let mut params = Vec::new();
    for field in fields.iter().skip(param_start) {
        if field.eq_ignore_ascii_case("PARAMS") || field.eq_ignore_ascii_case("PARAMS:") {
            continue;
        }
        // `params:amp=3` sets `amp`, as it does on the `.SUBCKT` line.
        let field = match field.get(.."PARAMS:".len()) {
            Some(marker) if marker.eq_ignore_ascii_case("PARAMS:") => &field[marker.len()..],
            _ => field.as_str(),
        };
        if let Some((param_name, raw_value)) = field.split_once('=') {
            params.push((
                param_name.to_string(),
                parse_parametric_array_value(raw_value, params_ctx)
                    .unwrap_or_else(|| parse_parametric_field_value(raw_value, params_ctx)),
            ));
        }
    }

    elements.push(Element {
        name,
        kind: ElementKind::Subcircuit {
            subckt_name,
            params,
        },
        nodes,
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

/// How one structural parenthesized name group is spelled and diagnosed.
///
/// `.SUBCKT CELL (a b)` and `X1 (a b) CELL` are the same lexical construct
/// around different heads, so both go through
/// [`scan_parenthesized_name_group`]; only the nouns in the diagnostics and
/// the comma rule differ.
#[derive(Debug, Clone, Copy)]
struct ParenthesizedGroupSyntax {
    /// Noun for the group itself, e.g. `subcircuit-instance actual-node list`.
    list: &'static str,
    /// Noun for what the group must follow, e.g. `the instance name`.
    head: &'static str,
    /// Noun for what may follow the closing `)`, e.g. `the subcircuit name`.
    tail: &'static str,
    /// Xyce forbids a comma as a separator inside the group; the ngspice
    /// front-end splits on commas everywhere and keeps that leniency.
    reject_commas: bool,
}

/// One structural parenthesized name group, or its absence.
#[derive(Debug)]
enum ParenthesizedNameGroup<'a> {
    /// No `(` followed the head. The caller keeps its ordinary field split.
    Absent,
    Present {
        names: Vec<String>,
        /// Everything after the closing `)`, still unsplit.
        tail: &'a str,
    },
}

/// Scan the structural parenthesized name group that may follow `head_end`.
///
/// `source` must already be left-trimmed and `head_end` must be the byte
/// offset just past the head token. Only one balanced outer pair is
/// structural: parentheses inside the tail belong to parameter expressions
/// such as `P=pow(2, 3)` and are never consumed here.
fn scan_parenthesized_name_group<'a>(
    source: &'a str,
    head_end: usize,
    line_num: usize,
    syntax: ParenthesizedGroupSyntax,
) -> Result<ParenthesizedNameGroup<'a>, ParseError> {
    let ParenthesizedGroupSyntax {
        list,
        head,
        tail: tail_noun,
        reject_commas,
    } = syntax;
    let separator_is_whitespace = source[head_end..]
        .chars()
        .next()
        .is_some_and(char::is_whitespace);
    let group_start = skip_subckt_header_separators(source, head_end);
    let Some(first_after_head) = source[group_start..].chars().next() else {
        return Ok(ParenthesizedNameGroup::Absent);
    };
    if first_after_head == ')' {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("closing ')' has no matching parenthesized {list}"),
        });
    }
    if first_after_head != '(' {
        return Ok(ParenthesizedNameGroup::Absent);
    }
    if !separator_is_whitespace || source[head_end..group_start].contains(',') {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "a parenthesized {list} must be separated from {head} by whitespace only"
            ),
        });
    }

    let mut cursor = group_start + '('.len_utf8();
    let mut close = None;
    while cursor < source.len() {
        let character = source[cursor..]
            .chars()
            .next()
            .expect("cursor remains on a character boundary");
        match character {
            '(' => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("nested parentheses are not allowed in a {list}"),
                });
            }
            ')' => {
                close = Some(cursor);
                break;
            }
            _ => cursor += character.len_utf8(),
        }
    }
    let Some(close) = close else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("unterminated parenthesized {list}"),
        });
    };

    let group_source = &source[group_start + '('.len_utf8()..close];
    if reject_commas && group_source.contains(',') {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("commas are not separators in a Xyce parenthesized {list}"),
        });
    }
    let names = split_spice_fields(group_source);
    if names.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("parenthesized {list} cannot be empty"),
        });
    }

    let after_close = close + ')'.len_utf8();
    if let Some(character) = source[after_close..].chars().next()
        && !character.is_whitespace()
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "{tail_noun} after a parenthesized {list} must be separated by whitespace"
            ),
        });
    }
    Ok(ParenthesizedNameGroup::Present {
        names,
        tail: &source[after_close..],
    })
}

/// Byte offset just past the first token of `source`, which must already be
/// left-trimmed. Whitespace and commas both end a token.
fn subckt_header_token_end(source: &str) -> usize {
    let mut cursor = 0usize;
    while cursor < source.len() {
        let character = source[cursor..]
            .chars()
            .next()
            .expect("cursor remains on a character boundary");
        if character.is_whitespace() || character == ',' {
            break;
        }
        cursor += character.len_utf8();
    }
    cursor
}

/// Split an X-instance while recognizing the `Xname (actual ...) subckt` form
/// as a structural actual-node list.
///
/// Both reference front-ends accept it: Xyce parses it directly, and
/// ngspice's `inp_subcktexpand` blanks the first balanced outer pair on every
/// non-directive card before its own tokenizer runs. Reading it as two node
/// names spelled `(IN` and `0)` is therefore a misparse in every dialect, not
/// a dialect difference. Parentheses in the parameter tail are deliberately
/// handled only after the subcircuit name so that an expression such as
/// `P=pow(2, 3)` is never mistaken for node-list syntax.
fn split_subcircuit_instance_fields(
    line: &str,
    line_num: usize,
    xyce_syntax: bool,
) -> Result<(Vec<String>, Option<usize>), ParseError> {
    let trimmed = line.trim_start();
    let name_end = subckt_header_token_end(trimmed);
    let instance_name = &trimmed[..name_end];
    if instance_name.contains(['(', ')']) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "a parenthesized subcircuit-instance actual-node list must be separated from the instance name by whitespace".to_string(),
        });
    }

    let group = scan_parenthesized_name_group(
        trimmed,
        name_end,
        line_num,
        ParenthesizedGroupSyntax {
            list: "subcircuit-instance actual-node list",
            head: "the instance name",
            tail: "the subcircuit name",
            reject_commas: xyce_syntax,
        },
    )?;
    let ParenthesizedNameGroup::Present {
        names: actual_nodes,
        tail: tail_source,
    } = group
    else {
        return Ok((coalesce_assignment_fields(split_spice_fields(line)), None));
    };

    if let Some(ambiguous) = actual_nodes.iter().find(|node| {
        node.contains('=')
            || node.contains(['{', '}', '\'', '"'])
            || node.eq_ignore_ascii_case("PARAMS")
            || node.eq_ignore_ascii_case("PARAMS:")
    }) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "ambiguous token '{ambiguous}' in parenthesized subcircuit-instance actual-node list; parameter markers, assignments, expressions, and quoted names belong after the subcircuit reference"
            ),
        });
    }

    validate_parenthesized_subcircuit_instance_tail(tail_source, line_num)?;
    let tail = coalesce_assignment_fields(split_subckt_header_tail_fields(tail_source));
    let Some(subckt_name) = tail.first() else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "parenthesized subcircuit instance requires a subcircuit reference after ')'"
                .to_string(),
        });
    };
    if subckt_name.eq_ignore_ascii_case("PARAMS")
        || subckt_name.eq_ignore_ascii_case("PARAMS:")
        || subckt_name.contains('=')
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "parenthesized subcircuit instance requires a subcircuit reference before its parameter list"
                .to_string(),
        });
    }
    if let Some(unexpected) = tail.iter().skip(1).find(|field| {
        !field.eq_ignore_ascii_case("PARAMS")
            && !field.eq_ignore_ascii_case("PARAMS:")
            && !field.contains('=')
    }) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "unexpected trailing token '{unexpected}' after parenthesized subcircuit-instance reference '{subckt_name}'; expected a parameter assignment"
            ),
        });
    }

    let actual_node_count = actual_nodes.len();
    let mut fields = Vec::with_capacity(2 + actual_node_count + tail.len());
    fields.push(instance_name.to_string());
    fields.extend(actual_nodes);
    fields.extend(tail);
    Ok((fields, Some(actual_node_count)))
}

/// Validate the non-structural X-instance tail before its whitespace is
/// normalized. This keeps malformed parameter expressions from being
/// mistaken for opaque strings when the referenced subcircuit does not happen
/// to consume the parameter.
fn validate_parenthesized_subcircuit_instance_tail(
    source: &str,
    line_num: usize,
) -> Result<(), ParseError> {
    let mut single_quote = false;
    let mut double_quote = false;
    let mut brace_depth = 0usize;
    let mut parenthesis_depth = 0usize;
    for character in source.chars() {
        match character {
            '\'' if !double_quote => single_quote = !single_quote,
            '"' if !single_quote => double_quote = !double_quote,
            '{' if !single_quote && !double_quote => brace_depth += 1,
            '}' if !single_quote && !double_quote => {
                brace_depth = brace_depth
                    .checked_sub(1)
                    .ok_or_else(|| ParseError::Syntax {
                        line: line_num,
                        message:
                            "unexpected '}' in parenthesized subcircuit-instance parameter tail"
                                .to_string(),
                    })?;
            }
            '(' if !single_quote && !double_quote && brace_depth == 0 => {
                parenthesis_depth += 1;
            }
            ')' if !single_quote && !double_quote && brace_depth == 0 => {
                parenthesis_depth =
                    parenthesis_depth
                        .checked_sub(1)
                        .ok_or_else(|| ParseError::Syntax {
                            line: line_num,
                            message:
                                "unexpected ')' in parenthesized subcircuit-instance parameter tail"
                                    .to_string(),
                        })?;
            }
            _ => {}
        }
    }
    let unclosed = if single_quote {
        Some("single-quoted string")
    } else if double_quote {
        Some("double-quoted string")
    } else if brace_depth != 0 {
        Some("braced expression")
    } else if parenthesis_depth != 0 {
        Some("parenthesized parameter expression")
    } else {
        None
    };
    if let Some(unclosed) = unclosed {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "unterminated {unclosed} in parenthesized subcircuit-instance parameter tail"
            ),
        });
    }

    let raw_fields = split_subckt_header_tail_fields(source);
    for (index, field) in raw_fields.iter().enumerate().skip(1) {
        let separated_equals = field == "=";
        let assignment_awaits_value = field.len() > 1 && field.ends_with('=');
        if separated_equals || assignment_awaits_value {
            let next_is_value = raw_fields.get(index + 1).is_some_and(|next| {
                !looks_like_top_level_parameter_assignment(next)
                    && !next.eq_ignore_ascii_case("PARAMS")
                    && !next.eq_ignore_ascii_case("PARAMS:")
            });
            let has_separated_name = !separated_equals
                || index > 1
                    && !raw_fields[index - 1].contains('=')
                    && !raw_fields[index - 1].eq_ignore_ascii_case("PARAMS")
                    && !raw_fields[index - 1].eq_ignore_ascii_case("PARAMS:");
            if !next_is_value || !has_separated_name {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "malformed parenthesized subcircuit-instance parameter assignment near '{field}'; expected NAME=value"
                    ),
                });
            }
        }
    }
    let fields = coalesce_assignment_fields(raw_fields);
    let mut saw_params_marker = false;
    let mut saw_assignment = false;
    for field in fields.iter().skip(1) {
        if field.eq_ignore_ascii_case("PARAMS") || field.eq_ignore_ascii_case("PARAMS:") {
            if saw_params_marker || saw_assignment {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "parenthesized subcircuit instance permits at most one PARAMS marker, before all parameter assignments"
                        .to_string(),
                });
            }
            saw_params_marker = true;
            continue;
        }
        saw_assignment = true;
        let Some((name, value)) = field.split_once('=') else {
            // The caller emits the more specific unexpected-trailing-token
            // diagnostic after it has identified the subcircuit reference.
            continue;
        };
        if name.is_empty() || value.is_empty() || value.starts_with('=') {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "malformed parenthesized subcircuit-instance parameter assignment '{field}'; expected NAME=value"
                ),
            });
        }
    }
    Ok(())
}

/// Distinguish a following `Q=2` assignment from a legitimate value such as
/// `if(a==b, 1, 0)`. The tail splitter keeps quoted, braced, and parenthesized
/// expressions in one field, so only a top-level `=` can begin another
/// assignment.
fn looks_like_top_level_parameter_assignment(field: &str) -> bool {
    let mut single_quote = false;
    let mut double_quote = false;
    let mut brace_depth = 0usize;
    let mut parenthesis_depth = 0usize;
    for (index, character) in field.char_indices() {
        match character {
            '\'' if !double_quote => single_quote = !single_quote,
            '"' if !single_quote => double_quote = !double_quote,
            '{' if !single_quote && !double_quote => brace_depth += 1,
            '}' if !single_quote && !double_quote => {
                brace_depth = brace_depth.saturating_sub(1);
            }
            '(' if !single_quote && !double_quote && brace_depth == 0 => {
                parenthesis_depth += 1;
            }
            ')' if !single_quote && !double_quote && brace_depth == 0 => {
                parenthesis_depth = parenthesis_depth.saturating_sub(1);
            }
            '=' if !single_quote && !double_quote && brace_depth == 0 && parenthesis_depth == 0 => {
                let name = &field[..index];
                let value = &field[index + '='.len_utf8()..];
                return !name.is_empty()
                    && name.chars().all(|character| {
                        character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '$')
                    })
                    && !value.is_empty()
                    && !value.starts_with('=');
            }
            _ => {}
        }
    }
    false
}

//=============================================================================
// Extended controlled-source forms (POLY / VALUE / TABLE)
//=============================================================================

/// Which extended controlled-source keyword starts at the stream cursor.
enum ControlledSourceForm {
    Poly(usize),
    Value,
    Table,
    Laplace,
    Chebyshev,
    Freq,
}

/// Semantic result of parsing an E/G source. The caller uses this to retain
/// authored-card metadata independently from parse-time synthesis artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VoltageControlledSourceParseKind {
    Ordinary,
    PspiceChebyshev,
}

/// Detect (and consume) an extended controlled-source keyword.
///
/// Handles both token shapes the lexer can produce: `POLY ( 2 )` as separate
/// tokens and `POLY(2)` glued into one identifier.
fn try_controlled_source_form(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<Option<ControlledSourceForm>, ParseError> {
    let TokenKind::Ident(raw) = &stream.peek().kind else {
        return Ok(None);
    };
    let upper = raw.to_ascii_uppercase();

    if let Some(rest) = upper.strip_prefix("POLY") {
        let rest = rest.trim();
        // Glued form: POLY(2)
        if let Some(dims) = rest
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .and_then(|s| s.trim().parse::<usize>().ok())
        {
            stream.advance();
            return checked_poly_form(stream, line_num, dims).map(Some);
        }
        // Split form: POLY ( 2 )
        if rest.is_empty() && matches!(stream.peek_n(1).kind, TokenKind::LParen) {
            stream.advance(); // POLY
            stream.advance(); // (
            let dims = match &stream.peek().kind {
                TokenKind::Number(n) if *n >= 1.0 && n.fract() == 0.0 => *n as usize,
                other => {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "POLY dimension must be a positive integer, found {:?}",
                            other
                        ),
                    });
                }
            };
            stream.advance(); // dimension
            if !stream.consume(&TokenKind::RParen) {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "Expected ')' after POLY dimension".to_string(),
                });
            }
            return checked_poly_form(stream, line_num, dims).map(Some);
        }
        return Ok(None);
    }

    let form = match upper.as_str() {
        "VALUE" => Some(ControlledSourceForm::Value),
        "TABLE" => Some(ControlledSourceForm::Table),
        "LAPLACE" => Some(ControlledSourceForm::Laplace),
        "CHEBYSHEV" => Some(ControlledSourceForm::Chebyshev),
        "FREQ" => Some(ControlledSourceForm::Freq),
        _ => None,
    };
    if let Some(form) = &form {
        stream.advance();
        if !matches!(form, ControlledSourceForm::Chebyshev) {
            stream.consume(&TokenKind::Equals);
        }
    }
    Ok(form)
}

// Validate before allocating `dims` controlling operands. A malicious dimension
// can exceed address space even when only a handful of source tokens exist.
fn checked_poly_form(
    stream: &TokenStream,
    line: usize,
    dims: usize,
) -> Result<ControlledSourceForm, ParseError> {
    if dims == 0 || dims >= stream.remaining_line_tokens().len() {
        return Err(ParseError::Syntax {
            line,
            message: format!(
                "POLY({dims}) requires a positive dimension, controlling operands, and at least one coefficient"
            ),
        });
    }
    Ok(ControlledSourceForm::Poly(dims))
}

/// One POLY coefficient or TABLE entry of a controlled source.
///
/// A number folds into the behavioral expression the card lowers to. An
/// expression that cites parameters this pass cannot resolve (a subcircuit's
/// instance parameters, a root `.PARAM` declared later) stays text inside
/// that expression, which is evaluated in the right scope: each instance's
/// during flattening, the complete root scope at build.
#[derive(Debug, Clone)]
enum NumericTerm {
    Value(Value),
    Expression(String),
}

impl NumericTerm {
    fn negated(self) -> Self {
        match self {
            Self::Value(value) => Self::Value(-value),
            Self::Expression(expression) => Self::Expression(format!("-({expression})")),
        }
    }

    fn spelling(&self) -> String {
        match self {
            Self::Value(value) => value.to_string(),
            Self::Expression(expression) => format!("({expression})"),
        }
    }
}

/// Read one numeric-tail entry. Inside a subcircuit a braced expression is
/// always kept for the instance scope; at the root it resolves now unless it
/// cites a parameter declared later.
fn take_numeric_term(
    stream: &mut TokenStream,
    params: &ParamContext,
    defer: bool,
) -> Option<NumericTerm> {
    if let TokenKind::Expression(expression) = &stream.peek().kind {
        let expression = expression.clone();
        let resolved = if defer {
            None
        } else {
            stream.evaluate_expression(&expression, params).ok()
        };
        stream.advance();
        return Some(resolved.map_or(NumericTerm::Expression(expression), NumericTerm::Value));
    }
    try_value(stream, params).map(NumericTerm::Value)
}

/// Collect a signed numeric list (POLY coefficients, TABLE pairs) to end of
/// line, tolerating commas and parentheses as pair decoration.
fn collect_numeric_tail(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    element_label: &str,
    stop_at_multiplicity: bool,
    defer: bool,
) -> Result<Vec<NumericTerm>, ParseError> {
    let mut values = Vec::new();
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        if stop_at_multiplicity && source_multiplicity_assignment(stream) {
            break;
        }
        match &stream.peek().kind {
            TokenKind::Comma | TokenKind::LParen | TokenKind::RParen => {
                stream.advance();
            }
            TokenKind::Minus => {
                stream.advance();
                if let Some(term) = take_numeric_term(stream, params, defer) {
                    values.push(term.negated());
                } else {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "{} numeric tail expected value after '-', found {}",
                            element_label,
                            stream.peek().kind
                        ),
                    });
                }
            }
            TokenKind::Plus => {
                stream.advance();
                if !matches!(
                    stream.peek().kind,
                    TokenKind::Number(_) | TokenKind::Expression(_) | TokenKind::Ident(_)
                ) {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "{} numeric tail expected value after '+', found {}",
                            element_label,
                            stream.peek().kind
                        ),
                    });
                }
            }
            _ => {
                if let Some(term) = take_numeric_term(stream, params, defer) {
                    values.push(term);
                } else {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!(
                            "{} numeric tail contains non-numeric token '{}'",
                            element_label,
                            stream.peek().kind
                        ),
                    });
                }
            }
        }
    }
    Ok(values)
}

/// Reconstruct a brace expression argument (`VALUE={...}` / `TABLE {...}`),
/// accepting either a single Expression token or a bare token run.
fn collect_expression_argument(
    stream: &mut TokenStream,
    line_num: usize,
    terminator: Option<&TokenKind>,
) -> Result<String, ParseError> {
    if let TokenKind::Expression(inner) = &stream.peek().kind {
        let inner = inner.clone();
        stream.advance();
        return Ok(inner);
    }

    let mut expression = String::new();
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        if let Some(term) = terminator
            && std::mem::discriminant(&stream.peek().kind) == std::mem::discriminant(term)
        {
            break;
        }
        take_behavioral_expr_token(&mut expression, stream);
    }

    let expression = expression.trim().to_string();
    if expression.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Controlled source requires a non-empty expression".to_string(),
        });
    }
    Ok(expression)
}

/// Collect a CHEBYSHEV input expression. Cadence PSpice accepts both
/// `CHEBYSHEV {input} = LP ...` and the canonical no-equals form
/// `CHEBYSHEV {input} LP ...`. For an unbraced expression, the filter-family
/// keyword is the unambiguous top-level terminator.
fn collect_chebyshev_input_expression(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<String, ParseError> {
    if let TokenKind::Expression(inner) = &stream.peek().kind {
        let inner = inner.clone();
        stream.advance();
        return Ok(inner);
    }

    let mut expression = String::new();
    let mut parenthesis_depth = 0usize;
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        let at_filter_kind = parenthesis_depth == 0
            && matches!(
                &stream.peek().kind,
                TokenKind::Ident(kind)
                    if ["LP", "HP", "BP", "BR"]
                        .iter()
                        .any(|candidate| kind.eq_ignore_ascii_case(candidate))
            );
        if parenthesis_depth == 0 && (stream.check(&TokenKind::Equals) || at_filter_kind) {
            break;
        }
        match stream.peek().kind {
            TokenKind::LParen => parenthesis_depth += 1,
            TokenKind::RParen => parenthesis_depth = parenthesis_depth.saturating_sub(1),
            _ => {}
        }
        take_behavioral_expr_token(&mut expression, stream);
    }

    let expression = expression.trim().to_string();
    if expression.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "CHEBYSHEV source requires a non-empty input expression".to_string(),
        });
    }
    Ok(expression)
}

/// LTspice's lookup-table controlled source, `Exxx|Gxxx n+ n- nc+ nc-
/// table|tbl[=](v1,o1 v2,o2 ...)`: the output follows the control voltage
/// through the pairs, linear between them, and holds the end values beyond.
fn take_ltspice_control_table(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer: bool,
    element_label: &str,
) -> Result<Option<Vec<(NumericTerm, NumericTerm)>>, ParseError> {
    let TokenKind::Ident(keyword) = &stream.peek().kind else {
        return Ok(None);
    };
    if !(keyword.eq_ignore_ascii_case("TABLE") || keyword.eq_ignore_ascii_case("TBL"))
        || !matches!(stream.peek_n(1).kind, TokenKind::Equals | TokenKind::LParen)
    {
        return Ok(None);
    }
    stream.advance();
    stream.consume(&TokenKind::Equals);
    if !matches!(stream.peek().kind, TokenKind::LParen) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "{element_label} lookup table must list its (control, output) pairs in parentheses"
            ),
        });
    }
    let flat = collect_numeric_tail(stream, line_num, params, element_label, true, defer)?;
    if flat.len() < 4 || !flat.len().is_multiple_of(2) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("{element_label} lookup table requires at least two (x,y) pairs"),
        });
    }
    Ok(Some(
        flat.chunks_exact(2)
            .map(|pair| (pair[0].clone(), pair[1].clone()))
            .collect(),
    ))
}

/// LTspice's `E/G n+ n- nc+ nc- Laplace=<H(s)>`: the transfer of
/// `V(nc+,nc-)`, read up to LTspice's own `window=`/`nfft=`/`mtol=` options.
/// Those tune LTspice's FFT evaluation of `H(s)`; the transfer is realized
/// exactly here, so they are read and dropped.
fn take_ltspice_laplace(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<Option<String>, ParseError> {
    let is_option = |stream: &TokenStream| {
        matches!(&stream.peek().kind, TokenKind::Ident(word) if ["WINDOW", "NFFT", "MTOL"]
            .iter()
            .any(|option| word.eq_ignore_ascii_case(option)))
            && matches!(stream.peek_n(1).kind, TokenKind::Equals)
    };
    if !matches!(&stream.peek().kind, TokenKind::Ident(word) if word.eq_ignore_ascii_case("LAPLACE"))
        || !matches!(stream.peek_n(1).kind, TokenKind::Equals)
    {
        return Ok(None);
    }
    stream.advance();
    stream.advance();
    let mut expression = String::new();
    while !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) && !is_option(stream) {
        match &stream.peek().kind {
            // The transfer's reader takes a braced constant for its value.
            TokenKind::Expression(inner) => expression.push_str(&format!("{{{inner}}}")),
            kind => append_behavioral_expr_token(&mut expression, kind),
        }
        stream.advance();
    }
    while is_option(stream) {
        stream.advance();
        stream.advance();
        if !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            stream.advance();
        }
    }
    let expression = expression.trim().to_string();
    if expression.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Laplace= requires a transfer function of s".to_string(),
        });
    }
    Ok(Some(expression))
}

/// The elements of a LAPLACE source, or its card kept for its scope when the
/// transfer names something with no value yet.
///
/// `parameter` gives the values known where the card is read. A subcircuit's
/// body knows none, since each instance sets its own, and the deck may declare
/// a parameter after the card. A braced part may be a constant written with
/// more than a transfer can hold, so an expression with one is judged where
/// its parameters have values.
#[allow(clippy::too_many_arguments)]
fn laplace_source(
    parameter: &dyn Fn(&str) -> Option<Value>,
    name: String,
    (node_pos, node_neg): (String, String),
    input_expression: String,
    expression: String,
    multiplicity: SourceMultiplicity,
    voltage_output: bool,
    line_num: usize,
) -> Result<Vec<Element>, ParseError> {
    let transfer = parse_laplace(parameter, &expression);
    let deferred = match &transfer {
        Ok(LaplaceTransfer::Unknown(_)) => true,
        Ok(_) => false,
        Err(_) => expression.contains('{'),
    };
    if deferred {
        return Ok(vec![Element {
            name,
            kind: ElementKind::DeferredTransfer {
                source_line: line_num,
                input_expression,
                transfer: TransferSpec::Laplace { expression },
                voltage_output,
                multiplicity,
            },
            nodes: vec![node_pos, node_neg],
            provenance: crate::netlist::ElementProvenance::Authored,
        }]);
    }
    let mut realized = realize_laplace(
        transfer,
        &name,
        &node_pos,
        &node_neg,
        &input_expression,
        voltage_output,
        line_num,
    )?;
    set_owner_multiplicity(&mut realized, &name, &multiplicity);
    Ok(realized)
}

/// Reconstruct a controlled-source expression while leaving a trailing
/// current-source `M=` assignment for the typed instance-parameter parser.
fn collect_source_expression_argument(
    stream: &mut TokenStream,
    line_num: usize,
    terminator: Option<&TokenKind>,
    stop_at_multiplicity: bool,
) -> Result<String, ParseError> {
    // A lone braced field is the expression. One that only starts it is read
    // with the rest of the line, as a behavioral source reads it.
    if let TokenKind::Expression(inner) = &stream.peek().kind {
        let lone = match &stream.peek_n(1).kind {
            TokenKind::Newline | TokenKind::Eof => true,
            TokenKind::Ident(name) => {
                stop_at_multiplicity
                    && name.eq_ignore_ascii_case("M")
                    && matches!(stream.peek_n(2).kind, TokenKind::Equals)
            }
            next => terminator
                .is_some_and(|term| std::mem::discriminant(next) == std::mem::discriminant(term)),
        };
        if lone {
            let inner = inner.clone();
            stream.advance();
            return Ok(inner);
        }
    }

    let mut expression = String::new();
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        if stop_at_multiplicity && source_multiplicity_assignment(stream) {
            break;
        }
        if let Some(term) = terminator
            && std::mem::discriminant(&stream.peek().kind) == std::mem::discriminant(term)
        {
            break;
        }
        take_behavioral_expr_token(&mut expression, stream);
    }

    let expression = expression.trim().to_string();
    if expression.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Controlled source requires a non-empty expression".to_string(),
        });
    }
    Ok(expression)
}

fn source_multiplicity_assignment(stream: &TokenStream) -> bool {
    matches!(
        &stream.peek().kind,
        TokenKind::Ident(name)
            if name.eq_ignore_ascii_case("M")
                && matches!(stream.peek_n(1).kind, TokenKind::Equals)
    )
}

fn try_controlled_source_behavioral_assignment(
    stream: &mut TokenStream,
    line_num: usize,
    is_voltage_output: bool,
    stop_at_multiplicity: bool,
) -> Result<Option<String>, ParseError> {
    let TokenKind::Ident(raw) = &stream.peek().kind else {
        return Ok(None);
    };
    let (designator, inline_expr) = if let Some((lhs, rhs)) = raw.split_once('=') {
        (lhs.trim().to_ascii_uppercase(), rhs.trim().to_string())
    } else {
        if !matches!(stream.peek_n(1).kind, TokenKind::Equals) {
            return Ok(None);
        }
        (raw.trim().to_ascii_uppercase(), String::new())
    };

    let is_supported = match designator.as_str() {
        "VALUE" => true,
        "V" | "VOL" | "VOLTAGE" => is_voltage_output,
        "I" | "CUR" | "CURRENT" => !is_voltage_output,
        _ => false,
    };
    if !is_supported {
        return Ok(None);
    }

    stream.advance();
    let expression = if inline_expr.is_empty() {
        stream.consume(&TokenKind::Equals);
        collect_source_expression_argument(stream, line_num, None, stop_at_multiplicity)?
    } else {
        let tail = collect_source_expression_argument(stream, line_num, None, stop_at_multiplicity)
            .unwrap_or_default();
        if tail.is_empty() {
            inline_expr
        } else {
            let mut expression = inline_expr;
            append_behavioral_expr_fragment(&mut expression, &tail);
            expression
        }
    };
    Ok(Some(expression))
}

/// Consume one node pair of a voltage-controlled source or switch: its output
/// pair or a controlling pair.
///
/// SPICE2 writes a pair bare (`3 0`). PSpice also permits it parenthesised and
/// comma- or space-separated (`(3,0)`, `(3 0)`), which is the form the
/// PARTS-generated op-amp macromodels use: TL072, TL082 and OP07 all open with
/// `EGND 99 0 POLY(2) (3,0) (4,0) 0 .5 .5`, and vendor macromodels write
/// linear sources and switches the same way (`GSY 99 50 (99,50) 48E-6`,
/// `EZ (145 0) (45 0) 1`, `S1 90 91 (50,99) VSY_SWITCH`). ngspice accepts
/// both.
pub(super) fn expect_node_pair(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<(String, String), ParseError> {
    skip_commas(stream);
    if !stream.consume(&TokenKind::LParen) {
        let positive = expect_node(stream, line_num)?;
        let negative = expect_node(stream, line_num)?;
        return Ok((positive, negative));
    }

    let positive = expect_node(stream, line_num)?;
    skip_commas(stream);
    let negative = expect_node(stream, line_num)?;
    if !stream.consume(&TokenKind::RParen) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("Expected ')' closing node pair ({positive},{negative})"),
        });
    }
    Ok((positive, negative))
}

/// Build the polynomial expression for SPICE2-style `POLY(n)` sources.
///
/// Monomials follow the graded ordering every PSpice-derived deck assumes:
/// degree 0 (`p0`), then linear terms `v1..vn`, then within each higher
/// degree the exponent tuples in lexicographically descending order —
/// for `POLY(2)`: `p3*v1^2 + p4*v1*v2 + p5*v2^2`, etc.
///
/// SPICE2 special case: a single coefficient is `p1` (a pure linear gain on
/// the first controlling variable), not a constant.
fn poly_expression(
    vars: &[String],
    coeffs: &[NumericTerm],
    line: usize,
) -> Result<String, ParseError> {
    use crate::netlist::polynomial::{PolynomialOrdering, expand_polynomial};
    let mut coefficients = Vec::with_capacity(coeffs.len().saturating_add(1));
    if coeffs.len() == 1 {
        // SPICE2's lone coefficient is a linear gain, not the constant term.
        coefficients.push("0".to_owned());
    }
    coefficients.extend(coeffs.iter().map(NumericTerm::spelling));
    expand_polynomial(
        vars,
        &coefficients,
        PolynomialOrdering::Symmetric,
        &crate::abort_signal::NoAbort,
    )
    .map_err(|error| ParseError::Syntax {
        line,
        message: error.to_string(),
    })
}

/// Build the clamped TABLE transfer expression.
///
/// PSpice TABLE sources clamp to the endpoint outputs outside the listed
/// range; clamping the *input* into `[x_first, x_last]` reproduces that
/// exactly with the runtime's interpolating `table()` function.
///
/// Numeric pairs are sorted by x. An entry kept as an expression cannot be
/// ordered here, so such a table keeps the authored order, which SPICE
/// already requires to be ascending.
fn table_transfer_expression(input_expr: &str, pairs: &[(NumericTerm, NumericTerm)]) -> String {
    let input_expr = input_expr.trim();
    let numeric = pairs
        .iter()
        .map(|pair| match pair {
            (NumericTerm::Value(x), NumericTerm::Value(y)) => Some((*x, *y)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>();
    let Some(mut sorted) = numeric else {
        let x_first = pairs
            .first()
            .map_or_else(|| "0".to_owned(), |(x, _)| x.spelling());
        let x_last = pairs
            .last()
            .map_or_else(|| "0".to_owned(), |(x, _)| x.spelling());
        let mut args = Vec::with_capacity(1 + pairs.len() * 2);
        args.push(format!("limit(({input_expr}), {x_first}, {x_last})"));
        for (x, y) in pairs {
            args.push(x.spelling());
            args.push(y.spelling());
        }
        return format!("table({})", args.join(", "));
    };
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let x_min = sorted.first().map(|(x, _)| *x).unwrap_or(0.0);
    let x_max = sorted.last().map(|(x, _)| *x).unwrap_or(0.0);

    let mut args = Vec::with_capacity(1 + sorted.len() * 2);
    args.push(format!("limit(({}), {}, {})", input_expr, x_min, x_max));
    for (x, y) in &sorted {
        args.push(format!("{}", x));
        args.push(format!("{}", y));
    }
    format!("table({})", args.join(", "))
}

fn unsupported_form_error(line_num: usize, element: &str, form: &str) -> ParseError {
    ParseError::Syntax {
        line: line_num,
        message: format!(
            "{} {} sources are not supported yet; supported extended forms are \
             POLY(n), VALUE={{expr}}, and TABLE {{expr}} = (x,y) pairs",
            element, form
        ),
    }
}

fn reject_unexpected_controlled_source_tail(
    stream: &mut TokenStream,
    line_num: usize,
    element: &str,
) -> Result<(), ParseError> {
    skip_commas(stream);
    if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        return Ok(());
    }

    Err(ParseError::Syntax {
        line: line_num,
        message: format!(
            "Unexpected trailing token in {element} source specification: {}",
            stream.peek().kind
        ),
    })
}

fn parse_source_multiplicity_tail(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    element_label: &str,
    supported: bool,
) -> Result<SourceMultiplicity, ParseError> {
    parse_source_multiplicity_tail_with_direction(
        stream,
        line_num,
        params,
        defer_simple_param_refs,
        element_label,
        supported,
        None,
    )
}

fn parse_source_multiplicity_tail_with_direction(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    element_label: &str,
    supported: bool,
    mut direction: Option<&mut Result<Derivative, crate::netlist::expr::ExprError>>,
) -> Result<SourceMultiplicity, ParseError> {
    let mut multiplicity = SourceMultiplicity::default();
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        let parameter = expect_ident(stream, line_num)?;
        if !stream.consume(&TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "Unexpected trailing token in {element_label} source specification: {parameter}"
                ),
            });
        }
        if !supported || !parameter.eq_ignore_ascii_case("M") {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Unsupported {element_label} instance parameter '{parameter}'"),
            });
        }

        let parsed = take_deferrable_value_with_direction(
            stream,
            params,
            defer_simple_param_refs,
            direction.as_deref_mut(),
        )
        .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: format!("{element_label} M requires a numeric value or expression"),
        })?;
        multiplicity = match parsed {
            DeferrableValue::Resolved(value) => SourceMultiplicity {
                value,
                value_expr: None,
                given: true,
            },
            DeferrableValue::Deferred(expression) => SourceMultiplicity {
                value: 1.0,
                value_expr: Some(expression),
                given: true,
            },
        };
        validate_resolved_source_multiplicity(
            &multiplicity,
            params.expression_dialect(),
            line_num,
            element_label,
        )?;
    }
    Ok(multiplicity)
}

#[derive(Debug, Clone, Copy)]
enum ChebyshevValueDimension {
    FrequencyHz,
    Decibels,
}

impl ChebyshevValueDimension {
    const fn suffix(self) -> &'static str {
        match self {
            Self::FrequencyHz => "HZ",
            Self::Decibels => "DB",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::FrequencyHz => "frequency in Hz",
            Self::Decibels => "level in dB",
        }
    }
}

/// Parse one CHEBYSHEV dimensioned scalar without accepting a numeric prefix
/// followed by arbitrary text. General SPICE value parsing is intentionally
/// permissive in several legacy contexts, while the PSpice filter grammar has
/// exact `Hz` and `dB` unit tokens and must reject misspellings.
fn expect_chebyshev_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    dimension: ChebyshevValueDimension,
    defer_scoped_values: bool,
) -> Result<ParametricValue, ParseError> {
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

    let invalid_literal = |raw: &str| ParseError::Syntax {
        line: line_num,
        message: format!("CHEBYSHEV expected {}, found '{raw}'", dimension.label()),
    };
    let parse_literal = |raw: &str| -> Result<Value, ParseError> {
        let upper = raw.to_ascii_uppercase();
        let (numeric, explicit_dimension_unit) = upper
            .strip_suffix(dimension.suffix())
            .map_or((upper.as_str(), false), |numeric| (numeric, true));
        let scales = [
            ("MEG", 1.0e6),
            ("MIL", 25.4e-6),
            ("T", 1.0e12),
            ("G", 1.0e9),
            ("K", 1.0e3),
            ("M", 1.0e-3),
            ("U", 1.0e-6),
            ("N", 1.0e-9),
            ("P", 1.0e-12),
            ("F", 1.0e-15),
            ("X", 1.0e6),
            ("", 1.0),
        ];
        for (suffix, mut scale) in scales {
            let Some(written) = numeric.strip_suffix(suffix) else {
                continue;
            };
            let Ok(mantissa) = written.parse::<Value>() else {
                continue;
            };
            if explicit_dimension_unit
                && matches!(dimension, ChebyshevValueDimension::FrequencyHz)
                && suffix == "M"
            {
                // In a frequency unit, `MHz` is unambiguously megahertz even
                // though a bare case-insensitive SPICE `M` means milli.
                scale = 1.0e6;
            }
            return Ok(crate::spice_number::scaled_spice_value(
                written, mantissa, scale,
            ));
        }
        Err(invalid_literal(raw))
    };

    let value = match &stream.peek().kind {
        TokenKind::Number(_) => {
            let raw = stream.peek().lexeme.clone();
            stream.advance();
            ParametricValue::Resolved(parse_literal(&raw)?)
        }
        TokenKind::Expression(expression) => {
            let expression = expression.clone();
            stream.advance();
            if defer_scoped_values {
                ParametricValue::Expression(expression)
            } else {
                match stream.evaluate_expression(&expression, params) {
                    Ok(value) => ParametricValue::Resolved(value),
                    Err(_) => ParametricValue::Expression(expression),
                }
            }
        }
        TokenKind::Ident(raw) => {
            let raw = raw.clone();
            stream.advance();
            if defer_scoped_values && params.get(&raw).is_some() {
                ParametricValue::Expression(raw)
            } else if !defer_scoped_values && let Some(value) = params.get(&raw) {
                ParametricValue::Resolved(value)
            } else if raw
                .starts_with(|character: char| character.is_ascii_digit() || character == '.')
            {
                ParametricValue::Resolved(parse_literal(&raw)?)
            } else if defer_scoped_values {
                ParametricValue::Expression(raw)
            } else {
                // A bare identifier may be a forward top-level `.PARAM`.
                // End-of-parse resolution distinguishes that legal case from
                // a typo once the complete root parameter scope is known.
                ParametricValue::Expression(raw)
            }
        }
        other => {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("CHEBYSHEV expected {}, found {other:?}", dimension.label()),
            });
        }
    };

    if matches!(
        &stream.peek().kind,
        TokenKind::Ident(unit) if unit.eq_ignore_ascii_case(dimension.suffix())
    ) {
        stream.advance();
    }
    Ok(match value {
        ParametricValue::Resolved(value) => ParametricValue::Resolved(sign * value),
        ParametricValue::Expression(expression) if sign < 0.0 => {
            ParametricValue::Expression(format!("-({expression})"))
        }
        value => value,
    })
}

#[derive(Debug, Clone)]
struct ParsedChebyshevSpec {
    kind: PspiceChebyshevKind,
    frequencies_hz: Vec<ParametricValue>,
    ripple_db: ParametricValue,
    stop_db: ParametricValue,
}

impl ParsedChebyshevSpec {
    fn is_resolved(&self) -> bool {
        self.frequencies_hz
            .iter()
            .chain([&self.ripple_db, &self.stop_db])
            .all(|value| matches!(value, ParametricValue::Resolved(_)))
    }

    fn into_resolved(self, line_num: usize) -> Result<ChebyshevSpec, ParseError> {
        let resolved = |value: ParametricValue| match value {
            ParametricValue::Resolved(value) => Ok(value),
            ParametricValue::Expression(expression) => Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "CHEBYSHEV parameter expression '{expression}' was not resolved at top level"
                ),
            }),
            ParametricValue::String(value) | ParametricValue::StringExpression(value) => {
                Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("CHEBYSHEV parameter '{value}' must be numeric"),
                })
            }
            ParametricValue::Array(_) => Err(ParseError::Syntax {
                line: line_num,
                message: "CHEBYSHEV parameter must be a number, not an array".to_string(),
            }),
        };
        Ok(ChebyshevSpec {
            kind: self.kind,
            frequencies_hz: self
                .frequencies_hz
                .into_iter()
                .map(resolved)
                .collect::<Result<Vec<_>, _>>()?,
            ripple_db: resolved(self.ripple_db)?,
            stop_db: resolved(self.stop_db)?,
        })
    }
}

fn parse_chebyshev_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_scoped_values: bool,
) -> Result<ParsedChebyshevSpec, ParseError> {
    let kind = match &stream.peek().kind {
        TokenKind::Ident(kind) if kind.eq_ignore_ascii_case("LP") => PspiceChebyshevKind::LowPass,
        TokenKind::Ident(kind) if kind.eq_ignore_ascii_case("HP") => PspiceChebyshevKind::HighPass,
        TokenKind::Ident(kind) if kind.eq_ignore_ascii_case("BP") => PspiceChebyshevKind::BandPass,
        TokenKind::Ident(kind) if kind.eq_ignore_ascii_case("BR") => {
            PspiceChebyshevKind::BandReject
        }
        TokenKind::Ident(kind) => {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "CHEBYSHEV filter kind '{kind}' is unsupported; expected LP, HP, BP, or BR"
                ),
            });
        }
        other => {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "CHEBYSHEV expected filter kind LP, HP, BP, or BR, found {other:?}"
                ),
            });
        }
    };
    stream.advance();

    let parenthesized = stream.consume(&TokenKind::LParen);
    let mut frequencies_hz = Vec::with_capacity(kind.frequency_count());
    for _ in 0..kind.frequency_count() {
        frequencies_hz.push(expect_chebyshev_value(
            stream,
            line_num,
            params,
            ChebyshevValueDimension::FrequencyHz,
            defer_scoped_values,
        )?);
    }
    if parenthesized && !stream.consume(&TokenKind::RParen) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "CHEBYSHEV {} frequency list requires exactly {} values and a closing ')'",
                kind.label(),
                kind.frequency_count()
            ),
        });
    }

    let ripple_db = expect_chebyshev_value(
        stream,
        line_num,
        params,
        ChebyshevValueDimension::Decibels,
        defer_scoped_values,
    )?;
    let stop_db = expect_chebyshev_value(
        stream,
        line_num,
        params,
        ChebyshevValueDimension::Decibels,
        defer_scoped_values,
    )?;
    Ok(ParsedChebyshevSpec {
        kind,
        frequencies_hz,
        ripple_db,
        stop_db,
    })
}

fn validate_resolved_source_multiplicity(
    multiplicity: &SourceMultiplicity,
    dialect: crate::config::ExpressionDialect,
    line_num: usize,
    element_label: &str,
) -> Result<(), ParseError> {
    if multiplicity.value_expr.is_none()
        && (!multiplicity.value.is_finite()
            || dialect == crate::config::ExpressionDialect::Xyce && multiplicity.value <= 0.0)
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "{element_label} has invalid multiplicity M={}",
                multiplicity.value
            ),
        });
    }
    Ok(())
}

/// LTspice's `VTO=` and `DIR=` on a linear G source. A nonzero `DIR` makes
/// the source a one-sided square law: `gain·(V-VTO)²` while the control
/// voltage is above `VTO` for a positive `DIR`, `-gain·(V-VTO)²` while it is
/// below for a negative one, and no current otherwise. Only the sign of the
/// integer part of `DIR` counts; with `DIR` zero or absent the source stays
/// linear and `VTO` has no effect (LTspice 26.1.1 batch runs).
#[derive(Debug, Clone)]
struct SquareLawThreshold {
    vto: ParametricValue,
    dir: ParametricValue,
}

impl SquareLawThreshold {
    fn current(&self, gain: &str, ctrl_pos: &str, ctrl_neg: &str) -> String {
        let vto = match &self.vto {
            ParametricValue::Resolved(vto) if *vto >= 0.0 => vto.to_string(),
            ParametricValue::Resolved(vto) => format!("({vto})"),
            other => format!("({})", parametric_text(other)),
        };
        let control = format!("V({ctrl_pos},{ctrl_neg})");
        let above = format!("max({control}-{vto},0)");
        let below = format!("max({vto}-{control},0)");
        let above = format!("{gain}*{above}*{above}");
        let below = format!("-{gain}*{below}*{below}");
        match &self.dir {
            ParametricValue::Resolved(dir) if *dir > 0.0 => above,
            ParametricValue::Resolved(_) => below,
            // Each instance has its own direction.
            dir => {
                let dir = parametric_text(dir);
                format!("if(({dir})>=1,{above},if(({dir})<=-1,{below},{gain}*{control}))")
            }
        }
    }
}

/// How an expression reads a number that is still written as text.
fn parametric_text(value: &ParametricValue) -> String {
    match value {
        ParametricValue::Resolved(value) => value.to_string(),
        ParametricValue::Expression(text)
        | ParametricValue::String(text)
        | ParametricValue::StringExpression(text) => text.clone(),
        ParametricValue::Array(values) => {
            let values = values.iter().map(parametric_text).collect::<Vec<_>>();
            format!("[{}]", values.join(" "))
        }
    }
}

/// Takes `VTO=` and `DIR=` off a linear G line, wherever they stand after the
/// control nodes.
fn take_square_law_threshold(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    name: &str,
    in_subcircuit: bool,
) -> Result<Option<SquareLawThreshold>, ParseError> {
    let mut vto = ParametricValue::Resolved(0.0);
    let mut dir = ParametricValue::Resolved(0.0);
    loop {
        let base = stream.checkpoint();
        let tokens = stream.remaining_line_tokens();
        let found = tokens
            .iter()
            .enumerate()
            .find_map(|(index, token)| match &token.kind {
                TokenKind::Ident(word)
                    if (word.eq_ignore_ascii_case("VTO") || word.eq_ignore_ascii_case("DIR"))
                        && matches!(
                            tokens.get(index + 1).map(|token| &token.kind),
                            Some(TokenKind::Equals)
                        ) =>
                {
                    Some((index, word.to_ascii_uppercase()))
                }
                _ => None,
            });
        let Some((index, key)) = found else {
            break;
        };
        let mut probe = stream.clone();
        probe.restore_checkpoint(base + index + 2);
        let value = take_instance_value(&mut probe, line_num, params, in_subcircuit)
            .ok()
            .filter(
                |value| !matches!(value, ParametricValue::Resolved(value) if !value.is_finite()),
            )
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: format!(
                    "G source '{name}' {key}= needs a finite value known where the source is read"
                ),
            })?;
        let end = probe.checkpoint();
        stream.remove_tokens(base + index..end);
        if key == "VTO" {
            vto = value;
        } else {
            dir = match value {
                ParametricValue::Resolved(value) => ParametricValue::Resolved(value.trunc()),
                other => other,
            };
        }
    }
    let linear = matches!(dir, ParametricValue::Resolved(dir) if dir == 0.0);
    Ok((!linear).then_some(SquareLawThreshold { vto, dir }))
}

/// LTspice 26.1.1 reads a caret as power in E/G VALUE but as XOR in a
/// B source. Keep the distinction when lowering VALUE onto the B engine.
/// Quoted filenames and probe names are operands, never operators.
fn controlled_source_value(expression: String, params: &ParamContext) -> String {
    if !params.ltspice_operators() || !expression.contains('^') {
        return expression;
    }
    let mut out = String::with_capacity(expression.len() + 1);
    let mut quoted = false;
    let mut probe = false;
    for (offset, c) in expression.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted && !probe => {
                let prefix = expression[..offset].trim_end();
                let mut previous = prefix.chars().rev();
                probe = matches!(previous.next(), Some('v' | 'V' | 'i' | 'I'))
                    && previous
                        .next()
                        .is_none_or(|c| !c.is_alphanumeric() && c != '_');
            }
            ')' if !quoted => probe = false,
            '^' if !probe && !quoted => {
                out.push_str("**");
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

/// Shared implementation for E (VCVS) and G (VCCS) parsing, covering the
/// linear, POLY, VALUE, and TABLE forms. Extended forms lower onto the
/// behavioral-source engine, which provides Newton linearization, AC
/// small-signal handling, and hierarchical expression remapping.
fn parse_voltage_controlled_source(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    is_voltage_output: bool,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<VoltageControlledSourceParseKind, ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let (node_pos, node_neg) = expect_node_pair(stream, line_num)?;

    let element_label = if is_voltage_output {
        "E (VCVS)"
    } else {
        "G (VCCS)"
    };

    let lower_behavioral = |expression: String, multiplicity: SourceMultiplicity| -> ElementKind {
        if is_voltage_output {
            ElementKind::BehavioralVoltage {
                expression,
                tc1: 0.0,
                tc2: 0.0,
                multiplicity,
                jacobian: true,
            }
        } else {
            ElementKind::BehavioralCurrent {
                expression,
                tc1: 0.0,
                tc2: 0.0,
                multiplicity,
                jacobian: true,
            }
        }
    };

    if let Some(expression) = try_controlled_source_behavioral_assignment(
        stream,
        line_num,
        is_voltage_output,
        !is_voltage_output,
    )? {
        let multiplicity = parse_source_multiplicity_tail(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            element_label,
            !is_voltage_output,
        )?;
        let expression = lower_dynamic_operators(
            &name,
            controlled_source_value(expression, params),
            line_num,
            params.random().seed(),
            elements,
        )?;
        elements.push(Element {
            name,
            kind: lower_behavioral(expression, multiplicity),
            nodes: vec![node_pos, node_neg],
            provenance: crate::netlist::ElementProvenance::Authored,
        });
        return Ok(VoltageControlledSourceParseKind::Ordinary);
    }

    match try_controlled_source_form(stream, line_num)? {
        Some(ControlledSourceForm::Poly(dims)) => {
            let mut vars = Vec::with_capacity(dims);
            for _ in 0..dims {
                let (cp, cn) = expect_node_pair(stream, line_num)?;
                vars.push(format!("V({},{})", cp, cn));
            }
            let coeffs = collect_numeric_tail(
                stream,
                line_num,
                params,
                element_label,
                !is_voltage_output,
                defer_simple_param_refs,
            )?;
            if coeffs.is_empty() {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "{} POLY({}) requires at least one coefficient",
                        element_label, dims
                    ),
                });
            }
            let multiplicity = parse_source_multiplicity_tail(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
                !is_voltage_output,
            )?;
            elements.push(Element {
                name,
                kind: lower_behavioral(poly_expression(&vars, &coeffs, line_num)?, multiplicity),
                nodes: vec![node_pos, node_neg],
                provenance: crate::netlist::ElementProvenance::Authored,
            });
        }
        Some(ControlledSourceForm::Value) => {
            let expression =
                collect_source_expression_argument(stream, line_num, None, !is_voltage_output)?;
            let multiplicity = parse_source_multiplicity_tail(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
                !is_voltage_output,
            )?;
            let expression = lower_dynamic_operators(
                &name,
                controlled_source_value(expression, params),
                line_num,
                params.random().seed(),
                elements,
            )?;
            elements.push(Element {
                name,
                kind: lower_behavioral(expression, multiplicity),
                nodes: vec![node_pos, node_neg],
                provenance: crate::netlist::ElementProvenance::Authored,
            });
        }
        Some(ControlledSourceForm::Table) => {
            let input_expr =
                collect_expression_argument(stream, line_num, Some(&TokenKind::Equals))?;
            stream.consume(&TokenKind::Equals);
            let flat = collect_numeric_tail(
                stream,
                line_num,
                params,
                element_label,
                !is_voltage_output,
                defer_simple_param_refs,
            )?;
            if flat.len() < 4 || !flat.len().is_multiple_of(2) {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("{} TABLE requires at least two (x,y) pairs", element_label),
                });
            }
            let pairs: Vec<(NumericTerm, NumericTerm)> = flat
                .chunks_exact(2)
                .map(|c| (c[0].clone(), c[1].clone()))
                .collect();
            let multiplicity = parse_source_multiplicity_tail(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
                !is_voltage_output,
            )?;
            elements.push(Element {
                name,
                kind: lower_behavioral(
                    table_transfer_expression(&input_expr, &pairs),
                    multiplicity,
                ),
                nodes: vec![node_pos, node_neg],
                provenance: crate::netlist::ElementProvenance::Authored,
            });
        }
        Some(ControlledSourceForm::Laplace) => {
            // LAPLACE {input} = {N(s)/D(s)} — an exact state-space
            // realization (grounded caps + behavioral sources), so every
            // analysis handles it with existing devices.
            let input_expr =
                collect_expression_argument(stream, line_num, Some(&TokenKind::Equals))?;
            stream.consume(&TokenKind::Equals);
            let rational_text =
                collect_source_expression_argument(stream, line_num, None, !is_voltage_output)?;
            let multiplicity = parse_source_multiplicity_tail(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
                !is_voltage_output,
            )?;
            let parameter = |text: &str| {
                (!defer_simple_param_refs)
                    .then(|| stream.evaluate_expression(text, params).ok())
                    .flatten()
            };
            elements.extend(laplace_source(
                &parameter,
                name,
                (node_pos, node_neg),
                input_expr,
                rational_text,
                multiplicity,
                is_voltage_output,
                line_num,
            )?);
        }
        Some(ControlledSourceForm::Chebyshev) => {
            let input_expr = collect_chebyshev_input_expression(stream, line_num)?;
            stream.consume(&TokenKind::Equals);
            let spec = parse_chebyshev_spec(stream, line_num, params, defer_simple_param_refs)?;
            let multiplicity = parse_source_multiplicity_tail(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
                !is_voltage_output,
            )?;
            if defer_simple_param_refs || !spec.is_resolved() || multiplicity.value_expr.is_some() {
                elements.push(Element {
                    name,
                    kind: ElementKind::DeferredTransfer {
                        source_line: line_num,
                        input_expression: input_expr,
                        transfer: TransferSpec::Chebyshev {
                            filter_kind: spec.kind,
                            frequencies_hz: spec.frequencies_hz,
                            ripple_db: spec.ripple_db,
                            stop_db: spec.stop_db,
                        },
                        voltage_output: is_voltage_output,
                        multiplicity,
                    },
                    nodes: vec![node_pos, node_neg],
                    provenance: crate::netlist::ElementProvenance::Authored,
                });
            } else {
                let resolved = spec.into_resolved(line_num)?;
                let mut synthesized = synthesize_chebyshev(
                    &name,
                    &node_pos,
                    &node_neg,
                    &input_expr,
                    &resolved,
                    is_voltage_output,
                    line_num,
                )?;
                set_owner_multiplicity(&mut synthesized, &name, &multiplicity);
                elements.extend(synthesized);
            }
            return Ok(VoltageControlledSourceParseKind::PspiceChebyshev);
        }
        Some(ControlledSourceForm::Freq) => {
            let input_expr =
                collect_expression_argument(stream, line_num, Some(&TokenKind::Equals))?;
            let (mut decibels, mut degrees, mut rectangular) = (true, true, false);
            while let TokenKind::Ident(word) = &stream.peek().kind {
                match word.to_ascii_uppercase().as_str() {
                    "DB" => decibels = true,
                    "MAG" => decibels = false,
                    "DEG" => degrees = true,
                    "RAD" => degrees = false,
                    "R_I" => rectangular = true,
                    _ => break,
                }
                stream.advance();
            }
            stream.consume(&TokenKind::Equals);
            let mut table = Vec::new();
            let mut delay = ParametricValue::Resolved(0.0);
            let number = |stream: &mut TokenStream| {
                take_instance_value(stream, line_num, params, defer_simple_param_refs)
            };
            while !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
                match &stream.peek().kind {
                    TokenKind::Comma | TokenKind::LParen | TokenKind::RParen => {
                        stream.advance();
                    }
                    TokenKind::Ident(word)
                        if word.eq_ignore_ascii_case("DELAY")
                            && matches!(stream.peek_n(1).kind, TokenKind::Equals) =>
                    {
                        stream.advance();
                        stream.advance();
                        delay = number(stream)?;
                    }
                    TokenKind::Minus => {
                        stream.advance();
                        table.push(match number(stream)? {
                            ParametricValue::Expression(text) => {
                                ParametricValue::Expression(format!("-({text})"))
                            }
                            ParametricValue::Resolved(value) => ParametricValue::Resolved(-value),
                            other => other,
                        });
                    }
                    _ => table.push(number(stream)?),
                }
            }
            let units = if rectangular {
                FreqTableUnits::Rectangular
            } else {
                FreqTableUnits::Polar { decibels, degrees }
            };
            let resolved = |value: &ParametricValue| match value {
                ParametricValue::Resolved(value) => Some(*value),
                _ => None,
            };
            if let (Some(table), Some(delay)) = (
                table.iter().map(resolved).collect::<Option<Vec<_>>>(),
                resolved(&delay),
            ) {
                elements.extend(synthesize_freq(
                    &name,
                    &node_pos,
                    &node_neg,
                    &input_expr,
                    &table,
                    units,
                    delay,
                    is_voltage_output,
                    line_num,
                )?);
            } else {
                elements.push(Element {
                    name,
                    kind: ElementKind::DeferredTransfer {
                        source_line: line_num,
                        input_expression: input_expr,
                        transfer: TransferSpec::Frequency {
                            table,
                            units,
                            delay,
                        },
                        voltage_output: is_voltage_output,
                        multiplicity: SourceMultiplicity::default(),
                    },
                    nodes: vec![node_pos, node_neg],
                    provenance: crate::netlist::ElementProvenance::Authored,
                });
            }
        }
        None => {
            if is_voltage_output
                && let Some(element) = try_parse_multi_input_vcvs(
                    stream, line_num, &name, &node_pos, &node_neg, params,
                )?
            {
                elements.push(element);
                return Ok(VoltageControlledSourceParseKind::Ordinary);
            }

            let (ctrl_pos, ctrl_neg) = expect_node_pair(stream, line_num)?;
            if let Some(rational_text) = take_ltspice_laplace(stream, line_num)? {
                let parameter = |text: &str| {
                    (!defer_simple_param_refs)
                        .then(|| stream.evaluate_expression(text, params).ok())
                        .flatten()
                };
                elements.extend(laplace_source(
                    &parameter,
                    name,
                    (node_pos, node_neg),
                    format!("V({ctrl_pos},{ctrl_neg})"),
                    rational_text,
                    SourceMultiplicity::default(),
                    is_voltage_output,
                    line_num,
                )?);
                return Ok(VoltageControlledSourceParseKind::Ordinary);
            }
            if let Some(pairs) = take_ltspice_control_table(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
            )? {
                let multiplicity = parse_source_multiplicity_tail_with_direction(
                    stream,
                    line_num,
                    params,
                    defer_simple_param_refs,
                    element_label,
                    !is_voltage_output,
                    None,
                )?;
                elements.push(Element {
                    name,
                    kind: lower_behavioral(
                        table_transfer_expression(&format!("V({ctrl_pos},{ctrl_neg})"), &pairs),
                        multiplicity,
                    ),
                    nodes: vec![node_pos, node_neg],
                    provenance: crate::netlist::ElementProvenance::Authored,
                });
                return Ok(VoltageControlledSourceParseKind::Ordinary);
            }
            let threshold = if is_voltage_output {
                None
            } else {
                take_square_law_threshold(stream, line_num, params, &name, defer_simple_param_refs)?
            };
            let mut gain_direction = 0.0.into();
            let (gain, gain_expr) = expect_deferrable_controlled_source_value(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
                parameter_direction.as_ref().map(|_| &mut gain_direction),
            )?;
            let mut multiplicity_direction = Ok(0.0.into());
            let multiplicity = parse_source_multiplicity_tail_with_direction(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
                !is_voltage_output,
                parameter_direction
                    .as_ref()
                    .map(|_| &mut multiplicity_direction),
            )?;
            if !defer_simple_param_refs
                && threshold.is_none()
                && gain_expr.is_none()
                && multiplicity.value_expr.is_none()
                && let Some(capture) = parameter_direction
            {
                capture.elements.insert(
                    name.clone(),
                    ElementParameterDirection::Gain(
                        gain_direction * multiplicity.value
                            + multiplicity_direction
                                .map_err(|error| ParseError::InvalidValue(error.to_string()))?
                                * gain,
                    ),
                );
            }
            let kind = if let Some(threshold) = threshold {
                let gain =
                    gain_expr.map_or_else(|| format!("({gain})"), |expr| format!("({expr})"));
                lower_behavioral(threshold.current(&gain, &ctrl_pos, &ctrl_neg), multiplicity)
            } else if is_voltage_output {
                ElementKind::Vcvs {
                    gain,
                    gain_expr,
                    control_nodes: (ctrl_pos, ctrl_neg),
                }
            } else {
                ElementKind::Vccs {
                    transconductance: gain,
                    transconductance_expr: gain_expr,
                    multiplicity,
                    control_nodes: (ctrl_pos, ctrl_neg),
                }
            };
            elements.push(Element {
                name,
                kind,
                nodes: vec![node_pos, node_neg],
                provenance: crate::netlist::ElementProvenance::Authored,
            });
        }
    }

    Ok(VoltageControlledSourceParseKind::Ordinary)
}

fn try_parse_multi_input_vcvs(
    stream: &mut TokenStream,
    line_num: usize,
    name: &str,
    node_pos: &str,
    node_neg: &str,
    params: &ParamContext,
) -> Result<Option<Element>, ParseError> {
    let mut probe = stream.clone();
    let Some((gate, input_count)) = parse_multi_input_gate_head(&mut probe, line_num, params)?
    else {
        return Ok(None);
    };

    let mut ports = Vec::with_capacity(input_count + 1);
    for _ in 0..input_count {
        let pos = expect_node(&mut probe, line_num)?;
        let neg = expect_node(&mut probe, line_num)?;
        ports.push(XspicePort::DifferentialVoltage { pos, neg });
    }
    ports.push(XspicePort::DifferentialVoltage {
        pos: node_pos.to_string(),
        neg: node_neg.to_string(),
    });

    let (x0, y0) = parse_multi_input_pwl_pair(&mut probe, line_num)?;
    let (x1, y1) = parse_multi_input_pwl_pair(&mut probe, line_num)?;
    reject_unexpected_controlled_source_tail(&mut probe, line_num, "E (VCVS)")?;
    *stream = probe;

    Ok(Some(Element {
        name: format!("{name}__MULTI_INPUT"),
        kind: ElementKind::Xspice {
            model: "multi_input_pwl".to_string(),
            pspice_u_timing: None,
            ports,
            params: Vec::new(),
            expr_params: Vec::new(),
            string_params: vec![("model".to_string(), gate)],
            string_expr_params: Vec::new(),
            string_vector_params: Vec::new(),
            string_vector_expr_params: Vec::new(),
            real_vector_params: Vec::new(),
            real_vector_expr_params: vec![
                ("x".to_string(), vec![x0, x1]),
                ("y".to_string(), vec![y0, y1]),
            ],
        },
        nodes: Vec::new(),
        provenance: crate::netlist::ElementProvenance::Authored,
    }))
}

fn parse_multi_input_gate_head(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<Option<(String, usize)>, ParseError> {
    let TokenKind::Ident(raw_gate) = &stream.peek().kind else {
        return Ok(None);
    };
    let gate = raw_gate.to_ascii_lowercase();
    if !matches!(gate.as_str(), "and" | "or" | "nand" | "nor")
        || !matches!(stream.peek_n(1).kind, TokenKind::LParen)
    {
        return Ok(None);
    }

    stream.advance();
    stream.consume(&TokenKind::LParen);
    let input_count = expect_value(stream, line_num, params)?;
    if input_count < 1.0 || input_count.fract().abs() > f64::EPSILON {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "multi-input VCVS gate requires an integer input count, got {input_count}"
            ),
        });
    }
    if !stream.consume(&TokenKind::RParen) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "multi-input VCVS gate requires ')' after input count".to_string(),
        });
    }

    Ok(Some((gate, input_count as usize)))
}

fn parse_multi_input_pwl_pair(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<(String, String), ParseError> {
    skip_commas(stream);
    if !stream.consume(&TokenKind::LParen) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "multi-input VCVS gate requires a parenthesized (x,y) pair".to_string(),
        });
    }
    let x = collect_expression_argument(stream, line_num, Some(&TokenKind::Comma))?;
    if !stream.consume(&TokenKind::Comma) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "multi-input VCVS gate requires ',' between x and y values".to_string(),
        });
    }
    let y = collect_expression_argument(stream, line_num, Some(&TokenKind::RParen))?;
    if !stream.consume(&TokenKind::RParen) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "multi-input VCVS gate requires ')' after x,y pair".to_string(),
        });
    }
    Ok((x, y))
}

/// Shared implementation for F (CCCS) and H (CCVS) parsing, covering the
/// linear and POLY forms (controlling variables are branch currents of named
/// voltage sources).
fn parse_current_controlled_source(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    is_voltage_output: bool,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let (node_pos, node_neg) = expect_node_pair(stream, line_num)?;

    let element_label = if is_voltage_output {
        "H (CCVS)"
    } else {
        "F (CCCS)"
    };

    match try_controlled_source_form(stream, line_num)? {
        Some(ControlledSourceForm::Poly(dims)) => {
            let mut vars = Vec::with_capacity(dims);
            for _ in 0..dims {
                let source = expect_ident(stream, line_num)?;
                vars.push(format!("I({})", source));
            }
            let coeffs = collect_numeric_tail(
                stream,
                line_num,
                params,
                element_label,
                false,
                defer_simple_param_refs,
            )?;
            if coeffs.is_empty() {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "{} POLY({}) requires at least one coefficient",
                        element_label, dims
                    ),
                });
            }
            let expression = poly_expression(&vars, &coeffs, line_num)?;
            let kind = if is_voltage_output {
                ElementKind::BehavioralVoltage {
                    expression,
                    tc1: 0.0,
                    tc2: 0.0,
                    multiplicity: SourceMultiplicity::default(),
                    jacobian: true,
                }
            } else {
                ElementKind::BehavioralCurrent {
                    expression,
                    tc1: 0.0,
                    tc2: 0.0,
                    multiplicity: SourceMultiplicity::default(),
                    jacobian: true,
                }
            };
            elements.push(Element {
                name,
                kind,
                nodes: vec![node_pos, node_neg],
                provenance: crate::netlist::ElementProvenance::Authored,
            });
        }
        Some(other) => {
            let form = match other {
                ControlledSourceForm::Value => "VALUE",
                ControlledSourceForm::Table => "TABLE",
                ControlledSourceForm::Laplace => "LAPLACE",
                ControlledSourceForm::Chebyshev => "CHEBYSHEV",
                ControlledSourceForm::Freq => "FREQ",
                ControlledSourceForm::Poly(_) => unreachable!(),
            };
            return Err(unsupported_form_error(line_num, element_label, form));
        }
        None => {
            let control_element = expect_ident(stream, line_num)?;
            let mut gain_direction = 0.0.into();
            let (mut gain, mut gain_expr) = expect_deferrable_controlled_source_value(
                stream,
                line_num,
                params,
                defer_simple_param_refs,
                element_label,
                parameter_direction.as_ref().map(|_| &mut gain_direction),
            )?;
            // ngspice's CCCS takes `m` as a parallel multiplier folded into
            // its gain (cccs.c, cccspar.c); its CCVS has none, and an `M=`
            // there is refused like any other unknown parameter.
            if !is_voltage_output {
                let mut multiplicity_direction = Ok(0.0.into());
                let multiplicity = parse_source_multiplicity_tail_with_direction(
                    stream,
                    line_num,
                    params,
                    defer_simple_param_refs,
                    element_label,
                    true,
                    parameter_direction
                        .as_ref()
                        .map(|_| &mut multiplicity_direction),
                )?;
                match (&gain_expr, &multiplicity.value_expr) {
                    (None, None) => {
                        if !defer_simple_param_refs && parameter_direction.is_some() {
                            // Take the product derivative before folding M into F's gain.
                            let dm = multiplicity_direction
                                .map_err(|error| ParseError::InvalidValue(error.to_string()))?;
                            gain_direction = gain_direction * multiplicity.value + dm * gain;
                        }
                        gain *= multiplicity.value;
                    }
                    (gain_text, multiplicity_text) => {
                        let gain_text = gain_text.clone().unwrap_or_else(|| gain.to_string());
                        let multiplicity_text = multiplicity_text
                            .clone()
                            .unwrap_or_else(|| multiplicity.value.to_string());
                        gain_expr = Some(format!("({gain_text})*({multiplicity_text})"));
                    }
                }
            }
            if !defer_simple_param_refs
                && gain_expr.is_none()
                && let Some(capture) = parameter_direction
            {
                capture.elements.insert(
                    name.clone(),
                    ElementParameterDirection::Gain(gain_direction),
                );
            }
            let kind = if is_voltage_output {
                ElementKind::Ccvs {
                    transresistance: gain,
                    transresistance_expr: gain_expr,
                    control_element,
                }
            } else {
                ElementKind::Cccs {
                    gain,
                    gain_expr,
                    control_element,
                }
            };
            reject_unexpected_controlled_source_tail(stream, line_num, element_label)?;
            elements.push(Element {
                name,
                kind,
                nodes: vec![node_pos, node_neg],
                provenance: crate::netlist::ElementProvenance::Authored,
            });
        }
    }

    Ok(())
}

fn expect_deferrable_controlled_source_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    element_label: &str,
    direction: Option<&mut Derivative>,
) -> Result<(Value, Option<String>), ParseError> {
    if !defer_simple_param_refs {
        return expect_value_with_direction(stream, line_num, params, direction)
            .map(|value| (value, None));
    }

    match take_deferrable_value(stream, params, true) {
        Some(DeferrableValue::Resolved(value)) => Ok((value, None)),
        Some(DeferrableValue::Deferred(expr)) => {
            let value = stream
                .evaluate_expression(&expr, params)
                .unwrap_or(Value::NAN);
            Ok((value, Some(expr)))
        }
        None => Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "{} requires a numeric gain or parameter expression",
                element_label
            ),
        }),
    }
}

pub(super) fn parse_vcvs(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<VoltageControlledSourceParseKind, ParseError> {
    parse_voltage_controlled_source(
        stream,
        line_num,
        elements,
        params,
        true,
        defer_simple_param_refs,
        parameter_direction,
    )
}

pub(super) fn parse_cccs(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(), ParseError> {
    parse_current_controlled_source(
        stream,
        line_num,
        elements,
        params,
        false,
        defer_simple_param_refs,
        parameter_direction,
    )
}

pub(super) fn parse_vccs(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<VoltageControlledSourceParseKind, ParseError> {
    parse_voltage_controlled_source(
        stream,
        line_num,
        elements,
        params,
        false,
        defer_simple_param_refs,
        parameter_direction,
    )
}

pub(super) fn parse_ccvs(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
    parameter_direction: Option<&mut ParameterDirectionCapture>,
) -> Result<(), ParseError> {
    parse_current_controlled_source(
        stream,
        line_num,
        elements,
        params,
        true,
        defer_simple_param_refs,
        parameter_direction,
    )
}

pub(super) fn parse_behavioral(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;

    // Look for V= or I= form.
    let spec_token = expect_ident(stream, line_num)?;
    let (spec_designator, inline_expr) = if let Some((lhs, rhs)) = spec_token.split_once('=') {
        (lhs.trim().to_ascii_uppercase(), rhs.trim())
    } else {
        (spec_token.trim().to_ascii_uppercase(), "")
    };

    // Consume = if present as a separate token.
    stream.consume(&TokenKind::Equals);

    // Collect the expression text with token-aware reconstruction.
    let mut expression = String::new();
    if !inline_expr.is_empty() {
        expression.push_str(inline_expr);
    }
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        if behavioral_trailing_assignment(stream) {
            break;
        }
        take_behavioral_expr_token(&mut expression, stream);
    }
    let expression = expression.trim().to_string();
    if expression.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Behavioral source requires a non-empty expression".to_string(),
        });
    }
    let expression =
        lower_behavioral_table_expression(&expression, line_num, params, defer_simple_param_refs)?
            .unwrap_or(expression);
    let expression = lower_dynamic_operators(
        &name,
        expression,
        line_num,
        params.random().seed(),
        elements,
    )?;

    let mut tc1 = ParametricValue::Resolved(0.0);
    let mut tc2 = ParametricValue::Resolved(0.0);
    let mut multiplicity = SourceMultiplicity::default();
    let mut parallel = Vec::new();
    let mut jacobian = true;
    let mut crossover = None;
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        let param_name = expect_ident(stream, line_num)?;
        // LTspice's and QSPICE's `NoJacob` leaves the source's partials out
        // of the Jacobian.
        if param_name.eq_ignore_ascii_case("NOJACOB")
            && !matches!(stream.peek().kind, TokenKind::Equals)
        {
            jacobian = false;
            continue;
        }
        if !stream.consume(&TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "Unexpected trailing token in behavioral source specification: {param_name}"
                ),
            });
        }
        // LTspice's Rpar and Cpar load the source with a resistor and a
        // capacitor across its terminals.
        if param_name.eq_ignore_ascii_case("RPAR") || param_name.eq_ignore_ascii_case("CPAR") {
            let parsed = take_deferrable_value(stream, params, defer_simple_param_refs)
                .ok_or_else(|| ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "Behavioral source {param_name} requires a numeric value or expression"
                    ),
                })?;
            let (value, value_expr) = match parsed {
                DeferrableValue::Resolved(value) => (value, None),
                DeferrableValue::Deferred(expression) => (Value::NAN, Some(expression)),
            };
            if value != 0.0 {
                parallel.push((param_name.eq_ignore_ascii_case("RPAR"), value, value_expr));
            }
            continue;
        }
        // LTspice's `vprx` and QSPICE's `VPRXOVER`: the voltage a `P=` line
        // stops holding its power below.
        if param_name.eq_ignore_ascii_case("VPRX") || param_name.eq_ignore_ascii_case("VPRXOVER") {
            crossover = Some((
                param_name.to_ascii_uppercase(),
                take_deferrable_value(stream, params, defer_simple_param_refs).ok_or_else(
                    || ParseError::Syntax {
                        line: line_num,
                        message: format!("Expected a voltage after '{param_name}='"),
                    },
                )?,
            ));
            continue;
        }
        if param_name.eq_ignore_ascii_case("M") {
            let parsed = take_deferrable_value(stream, params, defer_simple_param_refs)
                .ok_or_else(|| ParseError::Syntax {
                    line: line_num,
                    message: "Behavioral source M requires a numeric value or expression"
                        .to_string(),
                })?;
            multiplicity = match parsed {
                DeferrableValue::Resolved(value) => SourceMultiplicity {
                    value,
                    value_expr: None,
                    given: true,
                },
                DeferrableValue::Deferred(expression) => SourceMultiplicity {
                    value: 1.0,
                    value_expr: Some(expression),
                    given: true,
                },
            };
            validate_resolved_source_multiplicity(
                &multiplicity,
                params.expression_dialect(),
                line_num,
                "Behavioral source",
            )?;
            continue;
        }

        let param_value = take_instance_value(stream, line_num, params, defer_simple_param_refs)?;
        if param_name.eq_ignore_ascii_case("TC1") {
            tc1 = param_value;
        } else if param_name.eq_ignore_ascii_case("TC2") {
            tc2 = param_value;
        } else {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Unsupported behavioral source instance parameter '{param_name}'"),
            });
        }
    }

    if let Some((key, _)) = &crossover
        && spec_designator != "P"
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("'{key}=' applies only to a behavioral source's 'P=' line: {name}"),
        });
    }
    if spec_designator == "P" || spec_designator == "R" {
        let absent =
            |tc: &ParametricValue| matches!(tc, ParametricValue::Resolved(tc) if *tc == 0.0);
        if !absent(&tc1) || !absent(&tc2) || multiplicity.given {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "'{spec_designator}=' on a behavioral source takes no TC1, TC2 or M: {name}"
                ),
            });
        }
        let setpoint =
            if let Ok(value) = crate::netlist::lexer::parse_spice_value_complete(&expression) {
                DeferrableValue::Resolved(value)
            } else if crate::netlist::expr::behavioral_expression_references_runtime_quantity(
                &expression,
            ) {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "'{spec_designator}=' on a behavioral source takes a value or a parameter, \
                     not node voltages, currents or time: {name}"
                    ),
                });
            } else if defer_simple_param_refs {
                DeferrableValue::Deferred(expression)
            } else {
                match stream.evaluate_value_capturing_direction(&expression, params, None) {
                    Ok(value) => DeferrableValue::Resolved(value),
                    Err(_) => DeferrableValue::Deferred(expression),
                }
            };
        let mode = if spec_designator == "P" {
            // RSpice reads `P=` as a load, which takes power and gives none.
            if let DeferrableValue::Resolved(power) = setpoint
                && (power.is_nan() || power < 0.0)
            {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "'P=' on a behavioral source is a load and takes a power of zero or \
                         more, found {power}: {name}"
                    ),
                });
            }
            ElectronicLoadMode::ConstantPower
        } else {
            if let DeferrableValue::Resolved(resistance) = setpoint
                && (resistance.is_nan() || resistance <= 0.0)
            {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("'R' must be positive, found {resistance}"),
                });
            }
            ElectronicLoadMode::ConstantResistance
        };
        let mut card = LoadCard {
            mode,
            instance_params: Vec::new(),
            deferred_params: Vec::new(),
            setpoint: Some(setpoint),
            parallel,
        };
        match crossover {
            Some((_, DeferrableValue::Resolved(knee))) if knee.is_nan() || knee <= 0.0 => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "The crossover voltage must be positive, found {knee}: {name}"
                    ),
                });
            }
            Some((_, DeferrableValue::Resolved(knee))) => {
                card.instance_params.push(("VKNEE".to_string(), knee));
            }
            Some((_, DeferrableValue::Deferred(text))) => {
                card.deferred_params.push(("VKNEE".to_string(), text));
            }
            None => {}
        }
        let spec = stream.with_tokens(Vec::new());
        return push_electronic_load(
            name,
            node_pos,
            node_neg,
            card,
            spec,
            line_num,
            elements,
            params,
            defer_simple_param_refs,
        );
    }

    let kind = match (spec_designator.as_str(), tc1, tc2) {
        ("V", ParametricValue::Resolved(tc1), ParametricValue::Resolved(tc2)) => {
            ElementKind::BehavioralVoltage {
                expression,
                tc1,
                tc2,
                multiplicity,
                jacobian,
            }
        }
        ("I", ParametricValue::Resolved(tc1), ParametricValue::Resolved(tc2)) => {
            ElementKind::BehavioralCurrent {
                expression,
                tc1,
                tc2,
                multiplicity,
                jacobian,
            }
        }
        (designator @ ("V" | "I"), tc1, tc2) => ElementKind::DeferredTransfer {
            source_line: line_num,
            input_expression: expression,
            transfer: TransferSpec::Expression { tc1, tc2, jacobian },
            voltage_output: designator == "V",
            multiplicity,
        },
        _ => {
            return Err(ParseError::Syntax {
                line: line_num,
                message: "Behavioral source must have V=, I=, P= or R=".to_string(),
            });
        }
    };

    push_parallel_helpers(&name, &node_pos, &node_neg, parallel, elements);
    elements.push(Element {
        name,
        kind,
        nodes: vec![node_pos, node_neg],
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

fn lower_behavioral_table_expression(
    expression: &str,
    line_num: usize,
    params: &ParamContext,
    defer: bool,
) -> Result<Option<String>, ParseError> {
    let tokens = match tokenize(expression) {
        Ok(tokens) => tokens,
        Err(_) => return Ok(None),
    };
    let mut stream = TokenStream::new(tokens);
    let TokenKind::Ident(keyword) = &stream.peek().kind else {
        return Ok(None);
    };
    if !keyword.eq_ignore_ascii_case("TABLE") {
        return Ok(None);
    }
    if !matches!(stream.peek_n(1).kind, TokenKind::Expression(_)) {
        return Ok(None);
    }

    stream.advance();
    let input_expr = collect_expression_argument(&mut stream, line_num, None)?;
    stream.consume(&TokenKind::Equals);
    let flat = collect_numeric_tail(
        &mut stream,
        line_num,
        params,
        "Behavioral TABLE",
        false,
        defer,
    )?;
    if flat.len() < 4 || !flat.len().is_multiple_of(2) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Behavioral TABLE requires at least two (x,y) pairs".to_string(),
        });
    }

    let pairs = flat
        .chunks_exact(2)
        .map(|c| (c[0].clone(), c[1].clone()))
        .collect::<Vec<_>>();
    Ok(Some(table_transfer_expression(&input_expr, &pairs)))
}

/// Whether the stream is at the first instance parameter after a behavioral
/// source's expression: an assignment such as `Rpar=`, or the bare `NoJacob`
/// flag ending the card or followed by another parameter.
pub(super) fn behavioral_trailing_assignment(stream: &TokenStream) -> bool {
    match &stream.peek().kind {
        TokenKind::Ident(name) if name.eq_ignore_ascii_case("NOJACOB") => matches!(
            stream.peek_n(1).kind,
            TokenKind::Newline | TokenKind::Eof | TokenKind::Ident(_)
        ),
        TokenKind::Ident(name) => {
            ["TC1", "TC2", "M", "RPAR", "CPAR", "VPRX", "VPRXOVER"]
                .iter()
                .any(|key| name.eq_ignore_ascii_case(key))
                && matches!(stream.peek_n(1).kind, TokenKind::Equals)
        }
        _ => false,
    }
}

pub(super) fn behavioral_expr_token_fragment(token: &TokenKind) -> Option<String> {
    match token {
        TokenKind::Ident(s) => Some(s.clone()),
        TokenKind::Number(n) => Some(format!("{}", n)),
        TokenKind::StringLit(s) => Some(format_behavioral_string_literal(s)),
        TokenKind::Expression(expr) => Some(expr.clone()),
        TokenKind::Equals => Some("=".to_string()),
        TokenKind::Comma => Some(",".to_string()),
        TokenKind::LParen => Some("(".to_string()),
        TokenKind::RParen => Some(")".to_string()),
        TokenKind::Plus => Some("+".to_string()),
        TokenKind::Minus => Some("-".to_string()),
        TokenKind::Star => Some("*".to_string()),
        TokenKind::Slash => Some("/".to_string()),
        TokenKind::AtSign => Some("@".to_string()),
        TokenKind::Tilde => Some("~".to_string()),
        TokenKind::LBracket => Some("[".to_string()),
        TokenKind::RBracket => Some("]".to_string()),
        TokenKind::Other(c) => Some(c.to_string()),
        TokenKind::Newline | TokenKind::Eof => None,
    }
}

/// What an LTspice capacitor's `Q=` or inductor's `Flux=` expression defines.
#[derive(Clone, Copy)]
enum StateFunction {
    /// Charge as a function of `x`, the voltage across the capacitor.
    Charge,
    /// Flux linkage as a function of `x`, the current through the inductor.
    Flux,
}

/// Read a capacitor written `Q=<expression>` or an inductor written
/// `Flux=<expression>`, LTspice's charge and flux forms, when the card is one.
/// The expression runs to the end of the card and reads `x`, the element's
/// own voltage or current.
///
/// A capacitor becomes a current source of `ddt(Q)`: open at DC, `jω·dQ/dv`
/// in AC, and charge-conserving in transient. An inductor becomes a voltage
/// source of `ddt(Flux)` reading its own branch current: a short at DC.
fn take_state_function(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    function: StateFunction,
    (name, node_pos, node_neg): (&str, &str, &str),
) -> Result<bool, ParseError> {
    let key = match function {
        StateFunction::Charge => "Q",
        StateFunction::Flux => "FLUX",
    };
    if !matches!(&stream.peek().kind, TokenKind::Ident(word) if word.eq_ignore_ascii_case(key))
        || !matches!(stream.peek_n(1).kind, TokenKind::Equals)
    {
        return Ok(false);
    }
    stream.advance();
    stream.advance();
    let own = match function {
        StateFunction::Charge => format!("V({node_pos},{node_neg})"),
        StateFunction::Flux => format!("I({name})"),
    };
    let mut expression = String::new();
    // Paren depth, and the depth at which each open probe's arguments sit.
    let mut depth = 0usize;
    let mut probes: Vec<usize> = Vec::new();
    while !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        let token = stream.peek().kind.clone();
        match &token {
            TokenKind::Ident(word)
                if depth == 0 && matches!(stream.peek_n(1).kind, TokenKind::Equals) =>
            {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "{name}: {word} is not read after a {key}= expression, which runs to the \
                         end of the card"
                    ),
                });
            }
            TokenKind::Ident(word)
                if (word.eq_ignore_ascii_case("V") || word.eq_ignore_ascii_case("I"))
                    && matches!(stream.peek_n(1).kind, TokenKind::LParen) =>
            {
                probes.push(depth + 1);
                append_behavioral_expr_token(&mut expression, &token);
            }
            TokenKind::Ident(word)
                if word.eq_ignore_ascii_case("X")
                    && probes.last() != Some(&depth)
                    && !matches!(stream.peek_n(1).kind, TokenKind::LParen) =>
            {
                append_behavioral_expr_fragment(&mut expression, &own);
            }
            TokenKind::Expression(inner) => {
                append_behavioral_expr_fragment(
                    &mut expression,
                    &format!("({})", substitute_state_variable(inner, &own)),
                );
            }
            TokenKind::LParen => {
                depth += 1;
                append_behavioral_expr_token(&mut expression, &token);
            }
            TokenKind::RParen => {
                if probes.last() == Some(&depth) {
                    probes.pop();
                }
                depth = depth.saturating_sub(1);
                append_behavioral_expr_token(&mut expression, &token);
            }
            _ => append_behavioral_expr_token(&mut expression, &token),
        }
        stream.advance();
    }
    if expression.trim().is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("{name}: {key}= needs an expression"),
        });
    }
    let expression = lower_dynamic_operators(
        name,
        format!("ddt({expression})"),
        line_num,
        params.random().seed(),
        elements,
    )?;
    let kind = match function {
        StateFunction::Charge => ElementKind::BehavioralCurrent {
            expression,
            tc1: 0.0,
            tc2: 0.0,
            multiplicity: SourceMultiplicity::default(),
            jacobian: true,
        },
        StateFunction::Flux => ElementKind::BehavioralVoltage {
            expression,
            tc1: 0.0,
            tc2: 0.0,
            multiplicity: SourceMultiplicity::default(),
            jacobian: true,
        },
    };
    elements.push(Element {
        name: name.to_string(),
        kind,
        nodes: vec![node_pos.to_string(), node_neg.to_string()],
        provenance: crate::netlist::ElementProvenance::Authored,
    });
    Ok(true)
}

/// A braced part of a `Q=` or `Flux=` expression with each `x` read as the
/// element's own voltage or current, `own`. LTspice and QSPICE read `x` alike
/// whether the expression is braced (`Flux={1m*tanh(x)}`) or not; a number's
/// scale suffix, a call named `x`, and a probe's operands keep their spelling.
fn substitute_state_variable(inner: &str, own: &str) -> String {
    let chars: Vec<char> = inner.chars().collect();
    let mut out = String::with_capacity(inner.len());
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c.is_ascii_digit()
            || (c == '.' && chars.get(index + 1).is_some_and(char::is_ascii_digit))
        {
            let start = index;
            while let Some(&d) = chars.get(index) {
                if matches!(d, 'e' | 'E')
                    && matches!(chars.get(index + 1), Some('+' | '-'))
                    && chars.get(index + 2).is_some_and(char::is_ascii_digit)
                {
                    index += 3;
                } else if d.is_ascii_alphanumeric() || d == '.' {
                    index += 1;
                } else {
                    break;
                }
            }
            out.extend(&chars[start..index]);
            continue;
        }
        if !(c.is_alphabetic() || c == '_') {
            out.push(c);
            index += 1;
            continue;
        }
        let start = index;
        while chars
            .get(index)
            .is_some_and(|d| d.is_alphanumeric() || matches!(d, '_' | '.' | '$' | '#'))
        {
            index += 1;
        }
        let word: String = chars[start..index].iter().collect();
        let mut next = index;
        while chars.get(next).is_some_and(|d| d.is_whitespace()) {
            next += 1;
        }
        let called = chars.get(next) == Some(&'(');
        if called && (word.eq_ignore_ascii_case("V") || word.eq_ignore_ascii_case("I")) {
            out.push_str(&word);
            let mut depth = 0usize;
            while let Some(&d) = chars.get(index) {
                out.push(d);
                index += 1;
                match d {
                    '(' => depth += 1,
                    ')' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        } else if !called && word.eq_ignore_ascii_case("X") {
            out.push_str(own);
        } else {
            out.push_str(&word);
        }
    }
    out
}

/// LTspice reads `R=` to the end of the card, or to the next `name=`
/// assignment, as one expression whether or not it is braced:
/// `R=V(rval)*2`, `R=if(mode>0.5,1.6k,100)`. A single value, or a run that
/// holds a braced expression, is left to the value readers.
fn take_unbraced_value_expression(stream: &mut TokenStream) -> Option<String> {
    let mut depth = 0usize;
    let mut count = 0usize;
    let mut operated = false;
    loop {
        match &stream.peek_n(count).kind {
            TokenKind::Newline | TokenKind::Eof | TokenKind::Expression(_) if depth > 0 => {
                return None;
            }
            TokenKind::Newline | TokenKind::Eof => break,
            TokenKind::Expression(_) => return None,
            TokenKind::Ident(name)
                if depth == 0
                    && (matches!(stream.peek_n(count + 1).kind, TokenKind::Equals)
                        || name.eq_ignore_ascii_case("NOISELESS")) =>
            {
                break;
            }
            TokenKind::LParen => {
                depth += 1;
                operated = true;
            }
            TokenKind::RParen => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            TokenKind::Plus | TokenKind::Minus | TokenKind::Star | TokenKind::Slash => {
                operated = true;
            }
            _ => {}
        }
        count += 1;
    }
    if count < 2 || !operated {
        return None;
    }
    let mut expression = String::new();
    for _ in 0..count {
        take_behavioral_expr_token(&mut expression, stream);
    }
    Some(expression)
}

/// QSPICE reads a value written as unbraced arithmetic, `1000u +100n`,
/// `1k -100`, `1k * 3` or `U(-prb)`, as one expression, spaces and all; the
/// run ends at the first operand no operator joins to the one before it,
/// which QSPICE warns about and ignores. Returns how many tokens the run
/// spans when it joins operands or calls a function; a lone value is left to
/// the value readers. A word `stop` accepts ends the run, as does a `name=`.
/// Xyce reads one value and ignores the rest, so its dialect never takes a
/// run.
pub(super) fn unbraced_arithmetic_extent(
    stream: &TokenStream,
    params: &ParamContext,
    stop: fn(&str) -> bool,
) -> Option<usize> {
    if params.expression_dialect() == crate::config::ExpressionDialect::Xyce {
        return None;
    }
    let group_end = |open: usize| {
        let mut depth = 0usize;
        let mut index = open;
        loop {
            match stream.peek_n(index).kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(index + 1);
                    }
                }
                TokenKind::Newline | TokenKind::Eof => return None,
                _ => {}
            }
            index += 1;
        }
    };
    let mut index = 0;
    let mut end = 0;
    let mut joined = false;
    let mut after_operator = false;
    loop {
        let mut at = index;
        while matches!(stream.peek_n(at).kind, TokenKind::Plus | TokenKind::Minus) {
            at += 1;
        }
        let called = match &stream.peek_n(at).kind {
            TokenKind::Number(_) | TokenKind::Expression(_) => {
                at += 1;
                false
            }
            TokenKind::Ident(name)
                if !stop(name) && !matches!(stream.peek_n(at + 1).kind, TokenKind::Equals) =>
            {
                at += 1;
                let called = matches!(stream.peek_n(at).kind, TokenKind::LParen);
                if called {
                    at = group_end(at)?;
                }
                called
            }
            TokenKind::LParen => {
                at = group_end(at)?;
                true
            }
            _ => break,
        };
        joined |= after_operator || called;
        index = at;
        end = at;
        let next = stream.peek_n(index);
        match next.kind {
            TokenKind::Plus | TokenKind::Minus | TokenKind::Star | TokenKind::Slash => index += 1,
            // The lexer reads `-100` after a space as one negative number;
            // after an operand it subtracts: `1k -100` is 900.
            TokenKind::Number(_) if next.lexeme.starts_with('-') => {}
            _ => break,
        }
        after_operator = true;
    }
    joined.then_some(end)
}

/// Take the run [`unbraced_arithmetic_extent`] finds as one expression.
pub(super) fn take_unbraced_arithmetic(
    stream: &mut TokenStream,
    params: &ParamContext,
    stop: fn(&str) -> bool,
) -> Option<String> {
    let count = unbraced_arithmetic_extent(stream, params, stop)?;
    Some(take_tokens_as_expression(stream, count))
}

/// Join the next `count` tokens into one expression. A braced operand keeps
/// its own grouping: `{a+b} *2` is `(a+b)*2`.
pub(super) fn take_tokens_as_expression(stream: &mut TokenStream, count: usize) -> String {
    let mut expression = String::new();
    for _ in 0..count {
        match &stream.peek().kind {
            TokenKind::Expression(inner) => {
                append_behavioral_expr_fragment(&mut expression, &format!("({inner})"));
            }
            token => append_behavioral_expr_token(&mut expression, token),
        }
        stream.advance();
    }
    expression
}

/// Move the next token into a behavioral expression. Braces group what they
/// hold, so `V(a)*{1+V(a)}` multiplies the whole sum.
fn take_behavioral_expr_token(expression: &mut String, stream: &mut TokenStream) {
    match &stream.peek().kind {
        TokenKind::Expression(inner)
            if !braced_part_stands_alone(expression, &stream.peek_n(1).kind) =>
        {
            append_behavioral_expr_fragment(expression, &format!("({inner})"));
        }
        token => append_behavioral_expr_token(expression, token),
    }
    stream.advance();
}

/// Whether a braced part, read after `before` and followed by `next`, is a
/// whole expression or a whole argument, which nothing outside can split.
pub(super) fn braced_part_stands_alone(before: &str, next: &TokenKind) -> bool {
    matches!(before.trim_end().chars().last(), None | Some('(' | ','))
        && matches!(
            next,
            TokenKind::Newline
                | TokenKind::Eof
                | TokenKind::RParen
                | TokenKind::Comma
                | TokenKind::Ident(_)
        )
}

fn append_behavioral_expr_token(expression: &mut String, token: &TokenKind) {
    if let Some(fragment) = behavioral_expr_token_fragment(token) {
        append_behavioral_expr_fragment(expression, &fragment);
    }
}

/// A deck string as the expression parser reads it back: as written, since
/// neither gives a backslash a meaning and the lexer's string holds no `"`.
fn format_behavioral_string_literal(value: &str) -> String {
    format!("\"{value}\"")
}

fn append_behavioral_expr_fragment(expression: &mut String, fragment: &str) {
    if behavioral_expr_needs_space(expression, fragment) {
        expression.push(' ');
    }
    expression.push_str(fragment);
}

fn behavioral_expr_needs_space(expression: &str, fragment: &str) -> bool {
    let Some(prev) = expression.chars().rev().find(|ch| !ch.is_whitespace()) else {
        return false;
    };
    let Some(next) = fragment.chars().find(|ch| !ch.is_whitespace()) else {
        return false;
    };

    behavioral_expr_atom_char(prev) && behavioral_expr_atom_char(next)
}

fn behavioral_expr_atom_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '#' | '%')
}

/// Parse subcircuit definition: .SUBCKT name ports [PARAMS: p1=v1 p2=v2] or .SUBCKT name ports p1=v1
pub(super) fn parse_subckt_def(
    line: &str,
    line_num: usize,
    params_ctx: &ParamContext,
    abort: &dyn AbortSignal,
) -> Result<(SubcircuitDef, Option<ParseError>), ParseWithAbortError> {
    let expression_dialect = params_ctx.expression_dialect();
    let (fields, parenthesized_port_count) = split_subckt_definition_fields(
        line,
        line_num,
        expression_dialect == ExpressionDialect::Xyce,
    )?;
    let fields = split_glued_subckt_params_marker(fields, expression_dialect);
    if fields.len() < 2 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: ".SUBCKT requires a subcircuit name".to_string(),
        }
        .into());
    }

    let name = fields[1].clone();
    if params_ctx.expression_dialect() == ExpressionDialect::Xyce && name.contains(['(', ')']) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: ".SUBCKT name cannot contain parentheses in Xyce syntax".to_string(),
        }
        .into());
    }
    let mut ports = Vec::new();
    let mut optional_ports = Vec::new();

    let mut idx = 2usize;
    if let Some(port_count) = parenthesized_port_count {
        for field in fields.iter().skip(2).take(port_count) {
            if is_subckt_params_marker(field, expression_dialect)
                || is_subckt_optional_marker(field, expression_dialect)
                || field.contains('=')
            {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "parenthesized .SUBCKT formal-port list may contain only ports"
                        .to_string(),
                }
                .into());
            }
            ports.push(field.to_ascii_uppercase());
        }
        idx += port_count;
        if let Some(field) = fields.get(idx)
            && !is_subckt_params_marker(field, expression_dialect)
            && !is_subckt_optional_marker(field, expression_dialect)
            && !field.contains('=')
            && !matches!(fields.get(idx + 1).map(String::as_str), Some("="))
        {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "unexpected token '{field}' after parenthesized .SUBCKT formal-port list"
                ),
            }
            .into());
        }
    } else {
        while idx < fields.len() {
            let field = &fields[idx];
            if is_subckt_params_marker(field, expression_dialect) {
                idx += 1;
                break;
            }
            if is_subckt_optional_marker(field, expression_dialect) {
                idx += 1;
                parse_subckt_optional_ports(
                    &fields,
                    &mut idx,
                    expression_dialect,
                    line_num,
                    &mut optional_ports,
                )?;
                continue;
            }
            if field.contains('=') || matches!(fields.get(idx + 1).map(String::as_str), Some("=")) {
                break;
            }
            if field.contains(['(', ')']) {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message:
                        "parentheses around .SUBCKT formal ports must form one balanced outer pair"
                            .to_string(),
                }
                .into());
            }
            ports.push(field.to_ascii_uppercase());
            idx += 1;
        }
    }

    // Parse default parameters: NAME=VALUE pairs. Defaults may reference
    // earlier defaults in the same .SUBCKT declaration.
    let mut assignments = Vec::new();
    while idx < fields.len() {
        let field = &fields[idx];
        if is_subckt_params_marker(field, expression_dialect) {
            idx += 1;
            continue;
        }
        if is_subckt_optional_marker(field, expression_dialect) {
            idx += 1;
            parse_subckt_optional_ports(
                &fields,
                &mut idx,
                expression_dialect,
                line_num,
                &mut optional_ports,
            )?;
            continue;
        }

        let assignment = if let Some((param_name, raw_value)) = field.split_once('=') {
            idx += 1;
            Some((param_name.to_string(), raw_value.to_string()))
        } else if matches!(fields.get(idx + 1).map(String::as_str), Some("=")) {
            let Some(raw_value) = fields.get(idx + 2) else {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Expected value after subcircuit parameter '{}='", field),
                }
                .into());
            };
            let assignment = Some((field.clone(), raw_value.clone()));
            idx += 3;
            assignment
        } else {
            idx += 1;
            None
        };

        if let Some((param_name, raw_value)) = assignment {
            if param_name.is_empty() {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "Expected parameter name before '=' in .SUBCKT".to_string(),
                }
                .into());
            }
            assignments.push((param_name, raw_value));
            continue;
        }
    }

    let ResolvedSubcktDefaults {
        params,
        expr_params,
        string_params,
        provisional_error,
    } = resolve_subckt_default_params(assignments, params_ctx, line_num, abort)?;

    let definition = SubcircuitDef {
        name,
        ports,
        optional_ports,
        body: Default::default(),
        params,
        expr_params,
        string_params,

        local_options: std::collections::HashMap::new(),
        library_ref: None,
        nested_subcircuits: Vec::new(),
    };
    Ok((definition, provisional_error))
}

/// Split a `.SUBCKT` declaration while recognizing the HSpice-compatible
/// `name (port ...)` form as one structural formal-port list.
///
/// Only the outer formal-port delimiters are removed. Parentheses in default
/// parameter expressions remain byte-for-byte intact for the expression
/// parser, and malformed/nested lists are rejected rather than inheriting
/// Xyce's historical blanket deletion of standalone parenthesis tokens. The
/// group itself is scanned by the same primitive the X-instance form uses.
fn split_subckt_definition_fields(
    line: &str,
    line_num: usize,
    xyce_syntax: bool,
) -> Result<(Vec<String>, Option<usize>), ParseError> {
    let trimmed = line.trim_start();
    let directive_end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let directive = &trimmed[..directive_end];
    let name_start = skip_subckt_header_separators(trimmed, directive_end);
    if trimmed[directive_end..name_start].contains(',') {
        return Err(ParseError::Syntax {
            line: line_num,
            message: ".SUBCKT name must be separated from the directive by whitespace only"
                .to_string(),
        });
    }

    if name_start >= trimmed.len() {
        return Ok((split_spice_fields(line), None));
    }
    let name_end = name_start + subckt_header_token_end(&trimmed[name_start..]);
    let name = &trimmed[name_start..name_end];

    let group = scan_parenthesized_name_group(
        trimmed,
        name_end,
        line_num,
        ParenthesizedGroupSyntax {
            list: ".SUBCKT formal-port list",
            head: "its name",
            tail: "content",
            reject_commas: xyce_syntax,
        },
    )?;
    let ParenthesizedNameGroup::Present { names, tail } = group else {
        return Ok((
            assemble_unwrapped_subckt_definition_fields(directive, name, &trimmed[name_end..]),
            None,
        ));
    };

    let mut fields = Vec::with_capacity(2 + names.len());
    fields.push(directive.to_string());
    fields.push(name.to_string());
    let formal_port_count = names.len();
    fields.extend(names);
    fields.extend(split_subckt_header_tail_fields(tail));
    Ok((fields, Some(formal_port_count)))
}

fn assemble_unwrapped_subckt_definition_fields(
    directive: &str,
    name: &str,
    tail: &str,
) -> Vec<String> {
    let mut fields = Vec::new();
    fields.push(directive.to_string());
    fields.push(name.to_string());
    fields.extend(split_subckt_header_tail_fields(tail));
    fields
}

/// Split the non-structural portion of a `.SUBCKT` header without breaking
/// commas or whitespace inside parameter-expression function calls.
///
/// The ordinary SPICE field splitter deliberately treats commas as top-level
/// separators. Subcircuit defaults additionally permit unbraced expressions
/// such as `CURVE=lookup(1, 2)`, so their tail needs balanced-parenthesis
/// awareness. Structural formal-port parentheses are consumed before this
/// helper is called and are never normalized here.
fn split_subckt_header_tail_fields(source: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut single_quote = false;
    let mut double_quote = false;
    let mut brace_depth = 0usize;
    let mut parenthesis_depth = 0usize;

    for character in source.chars() {
        match character {
            '\'' if !double_quote => {
                single_quote = !single_quote;
                current.push(character);
            }
            '"' if !single_quote => {
                double_quote = !double_quote;
                current.push(character);
            }
            '{' if !single_quote && !double_quote => {
                brace_depth += 1;
                current.push(character);
            }
            '}' if !single_quote && !double_quote => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(character);
            }
            '(' if !single_quote && !double_quote && brace_depth == 0 => {
                parenthesis_depth += 1;
                current.push(character);
            }
            ')' if !single_quote && !double_quote && brace_depth == 0 => {
                parenthesis_depth = parenthesis_depth.saturating_sub(1);
                current.push(character);
            }
            ',' | ' ' | '\t'
                if !single_quote && !double_quote && brace_depth == 0 && parenthesis_depth == 0 =>
            {
                if !current.is_empty() {
                    fields.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }

    if !current.is_empty() {
        fields.push(current);
    }

    fields
}

fn skip_subckt_header_separators(source: &str, mut cursor: usize) -> usize {
    while cursor < source.len() {
        let character = source[cursor..]
            .chars()
            .next()
            .expect("cursor remains on a character boundary");
        if !character.is_whitespace() && character != ',' {
            break;
        }
        cursor += character.len_utf8();
    }
    cursor
}

fn is_subckt_params_marker(field: &str, expression_dialect: ExpressionDialect) -> bool {
    if expression_dialect == ExpressionDialect::Xyce {
        return field.eq_ignore_ascii_case("PARAMS:");
    }
    matches!(
        field.to_ascii_uppercase().as_str(),
        "PARAM" | "PARAM:" | "PARAMS" | "PARAMS:" | "PARAMETERS" | "PARAMETERS:"
    )
}

/// `params:amp=1`, with no space after the colon, declares `amp`: ngspice and
/// Xyce both split the keyword off at the colon. Kept whole, the field read
/// as a formal named `params:amp` that no card can reference.
fn split_glued_subckt_params_marker(
    fields: Vec<String>,
    expression_dialect: ExpressionDialect,
) -> Vec<String> {
    let mut split = Vec::with_capacity(fields.len() + 1);
    for (index, field) in fields.into_iter().enumerate() {
        match field.find(':') {
            Some(colon)
                if index >= 2
                    && colon + 1 < field.len()
                    && is_subckt_params_marker(&field[..=colon], expression_dialect) =>
            {
                split.push(field[..=colon].to_string());
                split.push(field[colon + 1..].to_string());
            }
            _ => split.push(field),
        }
    }
    split
}

fn is_subckt_optional_marker(field: &str, expression_dialect: ExpressionDialect) -> bool {
    expression_dialect != ExpressionDialect::Xyce
        && (field.eq_ignore_ascii_case("OPTIONAL") || field.eq_ignore_ascii_case("OPTIONAL:"))
}

/// Read the `<port>=<default node>` pairs after a PSpice `OPTIONAL:` marker,
/// up to `PARAMS:` or the end of the header, into `optional_ports`, each
/// port as written. A pair may be written `PORT=NODE`, `PORT = NODE`,
/// `PORT= NODE` or `PORT =NODE`. The deck parser and the library catalog
/// both read a header's optional ports through this.
pub(crate) fn read_subckt_optional_ports(
    fields: &[String],
    idx: &mut usize,
    expression_dialect: ExpressionDialect,
    optional_ports: &mut Vec<(String, String)>,
) -> Result<(), String> {
    while let Some(field) = fields.get(*idx) {
        if is_subckt_params_marker(field, expression_dialect) {
            break;
        }
        let next = fields
            .get(*idx + 1)
            .map(String::as_str)
            .filter(|next| !is_subckt_params_marker(next, expression_dialect));
        let (port, default, used) = match field.split_once('=') {
            Some((port, "")) => (port, next.unwrap_or(""), 2),
            Some((port, default)) => (port, default, 1),
            None => match next {
                Some("=") => (
                    field.as_str(),
                    fields.get(*idx + 2).map_or("", String::as_str),
                    3,
                ),
                Some(next) if next.starts_with('=') => (field.as_str(), &next[1..], 2),
                _ => (field.as_str(), "", 1),
            },
        };
        let (port, default) = (port.trim(), default.trim());
        if port.is_empty() || default.is_empty() {
            return Err(format!(
                "OPTIONAL: in a .SUBCKT line takes <port>=<default node> pairs, but found '{field}'"
            ));
        }
        optional_ports.push((port.to_string(), default.to_string()));
        *idx += used;
    }
    Ok(())
}

/// [`read_subckt_optional_ports`] for a deck line: its ports in upper case,
/// as every formal port is.
fn parse_subckt_optional_ports(
    fields: &[String],
    idx: &mut usize,
    expression_dialect: ExpressionDialect,
    line_num: usize,
    optional_ports: &mut Vec<(String, String)>,
) -> Result<(), ParseError> {
    let first = optional_ports.len();
    read_subckt_optional_ports(fields, idx, expression_dialect, optional_ports).map_err(
        |message| ParseError::Syntax {
            line: line_num,
            message,
        },
    )?;
    for (port, _) in &mut optional_ports[first..] {
        *port = port.to_ascii_uppercase();
    }
    Ok(())
}

/// Defaults retain expressions for each instance, including defaults that
/// cannot yet be evaluated at the provisional parser temperatures.
#[derive(Default)]
struct ResolvedSubcktDefaults {
    params: Vec<(String, Value)>,
    expr_params: Vec<(String, String)>,
    string_params: Vec<(String, String)>,
    provisional_error: Option<ParseError>,
}

fn resolve_subckt_default_params(
    assignments: Vec<(String, String)>,
    params_ctx: &ParamContext,
    line_num: usize,
    abort: &dyn AbortSignal,
) -> Result<ResolvedSubcktDefaults, ParseWithAbortError> {
    let mut eval_ctx = params_ctx.isolated_random_clone();
    let mut resolved = ResolvedSubcktDefaults::default();
    let mut pending = authoritative_subckt_default_assignments(
        assignments,
        params_ctx.parameter_redefinition_policy(),
    );

    while !pending.is_empty() {
        let mut progress = false;
        let mut unresolved = Vec::new();
        let mut first_error = None;

        for (param_name, raw_value) in pending {
            ensure_parse_not_aborted(abort)?;
            if let Some(value) = parse_string_field_value(&raw_value, &eval_ctx) {
                eval_ctx.set_string(&param_name, value.clone());
                resolved.string_params.push((param_name, value));
                progress = true;
                continue;
            }

            match parse_numeric_field_value_with_abort(&raw_value, &eval_ctx, line_num, abort) {
                Ok(value) => {
                    eval_ctx.set(&param_name, value);
                    if parse_spice_value(raw_value.trim()).is_err() {
                        let expr = strip_wrapping_expression_delimiters(&raw_value).to_string();
                        upsert_param_expression(
                            &mut resolved.expr_params,
                            param_name.clone(),
                            expr,
                        );
                    }
                    resolved.params.push((param_name, value));
                    progress = true;
                }
                Err(ParseWithAbortError::Aborted) => return Err(ParseWithAbortError::Aborted),
                Err(ParseWithAbortError::Parse(err)) => {
                    if !parameter_error_can_defer(&err) {
                        first_error.get_or_insert(err);
                    }
                    unresolved.push((param_name, raw_value));
                }
            }
        }

        if !progress {
            // Only retain failures after the header's forward defaults stop
            // making progress: a later default can repair an earlier operand.
            // Undefined names keep their ordinary instance-time resolution;
            // other failures require a successful fresh-source temperature
            // pass, even if this definition is unused or an instance overrides
            // the failing default. Never invent a numeric fallback binding.
            resolved.provisional_error = first_error;
            for (param_name, raw_value) in unresolved {
                let expr = strip_wrapping_expression_delimiters(&raw_value).to_string();
                upsert_param_expression(&mut resolved.expr_params, param_name, expr);
            }
            break;
        }
        pending = unresolved;
    }

    Ok(resolved)
}

fn authoritative_subckt_default_assignments(
    assignments: Vec<(String, String)>,
    policy: ParameterRedefinitionPolicy,
) -> Vec<(String, String)> {
    let mut selected = HashSet::new();
    let mut authoritative = Vec::with_capacity(assignments.len());
    match policy {
        ParameterRedefinitionPolicy::UseFirst => {
            for assignment in assignments {
                if selected.insert(assignment.0.to_ascii_uppercase()) {
                    authoritative.push(assignment);
                }
            }
        }
        ParameterRedefinitionPolicy::UseLast => {
            for assignment in assignments.into_iter().rev() {
                if selected.insert(assignment.0.to_ascii_uppercase()) {
                    authoritative.push(assignment);
                }
            }
            authoritative.reverse();
        }
    }
    authoritative
}

pub(super) fn parameter_error_can_defer(err: &ParseError) -> bool {
    matches!(err, ParseError::InvalidValue(message) if ExprError::text_can_be_known_later(message))
}

fn source_spec_error_can_defer(
    err: &ParseError,
    raw_spec: &str,
    params: &ParamContext,
    stream: &TokenStream,
) -> bool {
    parameter_error_can_defer(err)
        // A name in a numeric position can also be a source keyword, e.g.
        // `DC=DC`. The grammar, not a keyword scan, identifies that binding.
        || matches!(err, ParseError::Syntax { message, .. }
            if ExprError::text_can_be_known_later(message)
                || message.contains("Expected value, found identifier '"))
        || raw_source_spec_has_unresolved_parameter(raw_spec, params, stream)
}

fn raw_source_spec_has_unresolved_parameter(
    raw_spec: &str,
    params: &ParamContext,
    stream: &TokenStream,
) -> bool {
    let Ok(tokens) = tokenize(raw_spec) else {
        return false;
    };

    tokens.into_iter().any(|token| match token.kind {
        TokenKind::Expression(expr) => stream
            .evaluate_expression(&expr, &params.isolated_random_clone())
            .is_err_and(|err| err.can_be_known_later()),
        TokenKind::Ident(name) => source_ident_could_be_later_parameter(&name, params),
        _ => false,
    })
}

fn source_ident_could_be_later_parameter(name: &str, params: &ParamContext) -> bool {
    params.get(name).is_none()
        && crate::netlist::lexer::parse_spice_value(name).is_err()
        && !matches!(
            name.to_ascii_uppercase().as_str(),
            "DC" | "AC"
                | "PULSE"
                | "SIN"
                | "SINE"
                | "PWL"
                | "PAT"
                | "LFSR"
                | "EXP"
                | "SFFM"
                | "AM"
                | "TRNOISE"
                | "DISTOF1"
                | "DISTOF2"
                | "PORTNUM"
                | "Z0"
        )
}

pub(super) fn upsert_param_expression(
    items: &mut Vec<(String, String)>,
    name: String,
    expr: String,
) {
    if let Some((_, existing_expr)) = items
        .iter_mut()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
    {
        *existing_expr = expr;
    } else {
        items.push((name, expr));
    }
}

fn parse_string_field_value(raw_value: &str, params_ctx: &ParamContext) -> Option<String> {
    if let Some(value) = strip_wrapping_double_quoted_string_literal(raw_value) {
        return Some(value.to_string());
    }
    let expr = strip_wrapping_expression_delimiters(raw_value);
    params_ctx.get_string(expr).map(ToString::to_string)
}

#[cfg(test)]
mod controlled_source_operators {
    use super::*;

    #[test]
    fn value_keeps_the_power_operator_only_in_ltspice_source_context() {
        let mut params = ParamContext::new();
        for ltspice in [true, false] {
            params.set_ltspice_operators(ltspice);
            for card in ["E1 out 0 VALUE={3^2}", "G1 out 0 VALUE {3^2}"] {
                let mut stream = TokenStream::new(tokenize(card).unwrap());
                let mut elements = Vec::new();
                parse_voltage_controlled_source(
                    &mut stream,
                    1,
                    &mut elements,
                    &params,
                    card.starts_with('E'),
                    false,
                    None,
                )
                .unwrap();
                let expression = match &elements[0].kind {
                    ElementKind::BehavioralVoltage { expression, .. }
                    | ElementKind::BehavioralCurrent { expression, .. } => expression,
                    _ => panic!("expected a behavioral source"),
                };
                assert_eq!(expression, if ltspice { "3**2" } else { "3^2" });
            }
        }
        params.set_ltspice_operators(true);
        assert_eq!(
            controlled_source_value(r#"V(a^b)^2+table("x^y")"#.to_string(), &params),
            r#"V(a^b)**2+table("x^y")"#
        );
    }
}

#[cfg(test)]
mod literal_resistor_tests {
    use super::*;

    fn through_the_token_parser(card: &str, params: &ParamContext) -> Element {
        let mut stream = TokenStream::new(tokenize(card).expect("card tokenizes"));
        let mut elements = Vec::new();
        let mut diagnostics = Vec::new();
        parse_resistor(
            &mut stream,
            1,
            &mut elements,
            params,
            &mut diagnostics,
            false,
            None,
        )
        .expect("card parses");
        elements.pop().expect("one resistor")
    }

    fn resistance(element: &Element) -> Value {
        let ElementKind::Resistor { value, .. } = element.kind else {
            panic!("{} is not a resistor", element.name);
        };
        value
    }

    #[test]
    fn a_plain_card_reads_as_the_token_parser_reads_it() {
        let params = ParamContext::default();
        for card in [
            "R1 a b 1k",
            "r_2 0 12 4700",
            "RX N1 007 1e3",
            "R3\ta  b 5MEG",
            "R4 2b c 10",
        ] {
            let read =
                parse_literal_resistor(card, &params, 1, &mut Vec::new()).expect("plain card");
            let parsed = through_the_token_parser(card, &params);
            assert_eq!(read.name, parsed.name, "{card}");
            assert_eq!(read.nodes, parsed.nodes, "{card}");
            assert_eq!(resistance(&read), resistance(&parsed), "{card}");
        }
    }

    #[test]
    fn any_other_card_is_left_to_the_token_parser() {
        let mut params = ParamContext::default();
        params.set("RVAL", 2.0);
        for card in [
            "R1 a b",
            "R1 a b 1k tc1=0.01",
            "R1 a b {2}",
            "R1 a b rmod",
            "R1 a b RVAL",
            "R1 a b 1.5",
            "R1 a b 1k;note",
            "C1 a b 1k",
            " R1 a b 1k",
        ] {
            assert!(
                parse_literal_resistor(card, &params, 1, &mut Vec::new()).is_none(),
                "{card}"
            );
        }
    }

    #[test]
    fn arithmetic_flags_and_extra_values_are_left_to_the_token_parser() {
        let params = ParamContext::default();
        for card in [
            "R1 a b 1k shorted",
            "R1 a b shorted",
            "R1 a b 1k*2",
            "R1 a b 1k * 2",
            "R1 a b 2+3",
            "R1 a b 1k +2",
            "R1 a b 1k -2",
            "R1 a b -1k",
            "R1 a b 1k Ohm",
            "R1 a b 1k,2k",
            "R1 a b (1k)",
        ] {
            assert!(
                parse_literal_resistor(card, &params, 1, &mut Vec::new()).is_none(),
                "{card}"
            );
        }
    }

    #[test]
    fn a_plain_diode_card_reads_as_the_token_parser_reads_it() {
        let params = ParamContext::default();
        for card in [
            "D1 a b dmod",
            "d_2 0 12 DX",
            "DX N1 007 d1n4148",
            "D3\ta  b dmod",
            "D4 2b c m_1",
            "D5 a b 1k",
        ] {
            let read = parse_literal_diode(card).expect("plain card");
            let mut stream = TokenStream::new(tokenize(card).expect("card tokenizes"));
            let mut elements = Vec::new();
            parse_diode(&mut stream, 1, &mut elements, &params, false).expect("card parses");
            let parsed = elements.pop().expect("one diode");
            assert_eq!(format!("{read:?}"), format!("{parsed:?}"), "{card}");
        }
    }

    #[test]
    fn any_other_diode_card_is_left_to_the_token_parser() {
        for card in [
            "D1 a b",
            "D1 a b dmod 2",
            "D1 a b dmod area=2",
            "D1 a b dmod off",
            "D1 a b dmod;note",
            "D1 a b {m}",
            "R1 a b dmod",
            " D1 a b dmod",
        ] {
            assert!(parse_literal_diode(card).is_none(), "{card}");
        }
    }
}

#[cfg(test)]
mod xyce_ydevice_table_tests {
    use super::{
        XyceYDeviceFamily, XyceYDeviceLowering, XyceYDeviceOwnership, xyce_y_digital_spec,
    };

    #[test]
    fn every_family_appears_in_the_table_exactly_once() {
        for (index, family) in XyceYDeviceFamily::ALL.into_iter().enumerate() {
            assert_eq!(
                family.ordinal(),
                index,
                "{family:?} is listed out of order or twice in XyceYDeviceFamily::ALL"
            );
        }
    }

    #[test]
    fn keywords_are_uppercase_y_prefixed_and_unambiguous() {
        let mut seen = Vec::new();
        for family in XyceYDeviceFamily::ALL {
            let keywords = family.keywords();
            assert!(
                !keywords.is_empty(),
                "{family:?} must declare at least one keyword spelling"
            );
            for keyword in keywords {
                assert!(
                    keyword.starts_with('Y') && *keyword == keyword.to_ascii_uppercase(),
                    "{family:?} keyword '{keyword}' must be an uppercase Y-prefixed spelling"
                );
                assert!(
                    !seen.contains(keyword),
                    "keyword '{keyword}' is claimed by more than one Y-device family"
                );
                seen.push(keyword);
            }
        }
    }

    #[test]
    fn classification_is_case_insensitive_and_closed() {
        assert_eq!(
            XyceYDeviceFamily::classify("ymemristor"),
            Some(XyceYDeviceFamily::Memristor)
        );
        assert_eq!(
            XyceYDeviceFamily::classify("YPowerGridBranch"),
            Some(XyceYDeviceFamily::PowerGridBranch)
        );
        assert_eq!(
            XyceYDeviceFamily::classify("YPGBR"),
            Some(XyceYDeviceFamily::PowerGridBranch)
        );
        assert_eq!(XyceYDeviceFamily::classify("Y1"), None);
        assert_eq!(XyceYDeviceFamily::classify("YFOO"), None);
    }

    #[test]
    fn every_bridged_digital_family_has_a_u_device_lowering() {
        for family in XyceYDeviceFamily::ALL {
            let has_gate_spec = xyce_y_digital_spec(family).is_some();
            match family.ownership() {
                // A YADC is lowered onto the adc code model after the parse.
                XyceYDeviceOwnership::DigitalXspiceBridge(XyceYDeviceLowering::AnalogToDigital) => {
                    assert!(
                        !has_gate_spec,
                        "{family:?} is lowered onto the adc code model"
                    );
                }
                XyceYDeviceOwnership::DigitalXspiceBridge(_) => assert!(
                    has_gate_spec,
                    "{family:?} is routed to the XSPICE digital bridge without a lowering"
                ),
                _ => assert!(
                    !has_gate_spec,
                    "{family:?} declares a digital-gate lowering it is not routed to"
                ),
            }
        }
    }
}
