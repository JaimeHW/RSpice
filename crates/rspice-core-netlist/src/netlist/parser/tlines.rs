//! Coupling, switch, and transmission-line parsers.

use super::*;

fn reject_unexpected_tail(
    stream: &mut TokenStream,
    line_num: usize,
    element_label: &str,
) -> Result<(), ParseError> {
    skip_commas(stream);
    if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        return Ok(());
    }

    Err(ParseError::Syntax {
        line: line_num,
        message: format!(
            "Unexpected trailing token in {element_label} specification: {}",
            stream.peek().kind
        ),
    })
}

/// Read a scalar card field that may name parameters this pass cannot
/// resolve yet: a subcircuit's instance parameters, or a root `.PARAM`
/// declared later in the file. A plain number resolves now. An expression is
/// kept with its value in the current scope and resolved again once its
/// scope is known, the way a controlled source keeps its gain expression.
fn expect_deferrable_scalar(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    defer: bool,
    field: &str,
) -> Result<(Value, Option<String>), ParseError> {
    match take_deferrable_value(stream, params, true) {
        Some(DeferrableValue::Resolved(value)) => Ok((value, None)),
        Some(DeferrableValue::Deferred(expression)) => {
            match stream.evaluate_expression(&expression, params) {
                Ok(value) if !defer => Ok((value, None)),
                Ok(value) => Ok((value, Some(expression))),
                Err(_) => Ok((Value::NAN, Some(expression))),
            }
        }
        None => Err(ParseError::Syntax {
            line: line_num,
            message: format!("{field} requires a numeric value or parameter expression"),
        }),
    }
}

/// Parse coupling coefficient: K1 L1 L2 [L3...] coefficient [model]
pub(super) fn parse_coupling(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
    params: &ParamContext,
    defer_simple_param_refs: bool,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;

    // Collect inductor names until we hit a number (the coefficient)
    let mut inductors = Vec::new();

    loop {
        skip_commas(stream);

        if stream.is_eof() || matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        match &stream.peek().kind {
            TokenKind::Ident(s) if s.starts_with('L') || s.starts_with('l') => {
                inductors.push(s.clone());
                stream.advance();
            }
            TokenKind::Number(_) | TokenKind::Expression(_) => {
                break;
            }
            _ => {
                // Try as inductor name anyway
                if let TokenKind::Ident(s) = &stream.peek().kind {
                    inductors.push(s.clone());
                    stream.advance();
                } else {
                    break;
                }
            }
        }
    }

    let (coefficient, coefficient_expr) = if matches!(stream.peek().kind, TokenKind::Number(_)) {
        (expect_value(stream, line_num, params)?, None)
    } else {
        expect_deferrable_scalar(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            "Coupling coefficient",
        )?
    };
    // Xyce's nonlinear magnetic-core form appends a model name after the
    // coupling value (for example `K1 Lp1 1 CORE_MODEL`).  A single-winding
    // card without that model is not a valid mutual-inductor declaration;
    // multi-winding cards are retained as one shared Core device so the
    // builder can assemble Xyce's common magnetization state and mutual Q
    // matrix.
    // A coupling card may name a nonlinear Core model after its coefficient,
    // and model names are not restricted to a particular prefix.  However,
    // an element designator followed by another inductor list is the
    // unmistakable adjacent-coupling form that Xyce rejects as a trailing
    // token (for example `K1 L1 L2 0.75 K2 L1 L3 0.8`).  Leave that designator
    // for the normal tail validator so the parser reports the first invalid
    // token rather than silently treating it as a model name.
    let adjacent_coupling = match (&stream.peek().kind, &stream.peek_n(1).kind) {
        (TokenKind::Ident(candidate), TokenKind::Ident(next)) => {
            let candidate = candidate.as_bytes();
            let next = next.as_bytes();
            candidate
                .first()
                .is_some_and(|byte| byte.eq_ignore_ascii_case(&b'k'))
                && candidate.get(1..).is_some_and(|suffix| {
                    !suffix.is_empty() && suffix.iter().all(u8::is_ascii_digit)
                })
                && next
                    .first()
                    .is_some_and(|byte| byte.eq_ignore_ascii_case(&b'l'))
        }
        _ => false,
    };
    let model = if matches!(stream.peek().kind, TokenKind::Ident(_)) && !adjacent_coupling {
        Some(expect_ident(stream, line_num)?)
    } else {
        None
    };

    // A deferred coefficient is validated once its scope resolves it.
    if coefficient_expr.is_none()
        && let Some(message) = crate::netlist::mutual_inductor::coupling_coefficient_error(
            coefficient,
            model.is_some(),
        )
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message,
        });
    }

    if inductors.len() < 2 && model.is_none() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Coupling requires at least two inductors or a nonlinear core model"
                .to_string(),
        });
    }
    reject_unexpected_tail(stream, line_num, "coupling")?;

    elements.push(Element {
        name,
        kind: ElementKind::Coupling {
            inductors,
            coefficient,
            coefficient_expr,
            model,
        },
        nodes: vec![], // Coupling doesn't have direct node connections
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

/// Parse voltage-controlled switch: S1 n+ n- nc+ nc- MODEL [ON|OFF]
pub(super) fn parse_vswitch(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;
    if looks_like_xyce_generic_switch_control(stream) {
        let model = expect_ident(stream, line_num)?;
        let initial_state = parse_switch_state(stream);
        let control_expression = parse_generic_switch_control_expression(stream, line_num)?;
        elements.push(Element {
            name,
            kind: ElementKind::GenericSwitch {
                model,
                control_expression,
                initial_state,
            },
            nodes: vec![node_pos, node_neg],
            provenance: crate::netlist::ElementProvenance::Authored,
        });
        return Ok(());
    }
    let (control_pos, control_neg) = super::elements::expect_node_pair(stream, line_num)?;
    let model = expect_model_name(stream, line_num)?;

    // Optional initial state
    let initial_state = parse_switch_state(stream);
    reject_unexpected_tail(stream, line_num, "voltage-controlled switch")?;

    elements.push(Element {
        name,
        kind: ElementKind::VSwitch {
            control_pos,
            control_neg,
            model,
            initial_state,
        },
        nodes: vec![node_pos, node_neg],
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

/// QSPICE writes a voltage-controlled switch's model on the switch's own
/// card, `S1 n+ n- nc+ nc- Ron=10 Roff=1Meg Vt=.5 Vh=-.4 [ON|OFF]`. Returns
/// the `.model` card that form stands for, named after the switch, and the
/// switch card that uses it.
pub(super) fn inline_switch_model(line: &str) -> Option<(String, String)> {
    // The card's first field is its name; only a switch card is split.
    if !line
        .trim_start_matches([',', ' ', '\t'])
        .starts_with(['S', 's'])
    {
        return None;
    }
    let fields = split_spice_fields(line);
    let name = fields.first()?;
    if !name.starts_with(['S', 's']) || fields.len() < 6 {
        return None;
    }
    let tail = &fields[5..];
    let assigned = |index: usize| {
        tail[index].contains('=')
            || tail
                .get(index + 1)
                .is_some_and(|next| next.starts_with('='))
            || index > 0 && tail[index - 1].ends_with('=')
    };
    if !assigned(0) {
        return None;
    }
    let mut parameters = Vec::new();
    let mut state = None;
    for (index, field) in tail.iter().enumerate() {
        if !assigned(index)
            && (field.eq_ignore_ascii_case("ON") || field.eq_ignore_ascii_case("OFF"))
        {
            state = Some(field.as_str());
        } else {
            parameters.push(field.as_str());
        }
    }
    // Xyce's generic switch writes `CONTROL={expr}` after its model.
    if parameters.iter().any(|parameter| {
        parameter
            .split('=')
            .next()
            .is_some_and(|key| key.trim().eq_ignore_ascii_case("CONTROL"))
    }) {
        return None;
    }
    let model = format!("{name}#SW");
    let mut element = format!("{} {model}", fields[..5].join(" "));
    if let Some(state) = state {
        element.push(' ');
        element.push_str(state);
    }
    Some((
        format!(".model {model} SW({})", parameters.join(" ")),
        element,
    ))
}

fn looks_like_xyce_generic_switch_control(stream: &TokenStream) -> bool {
    let TokenKind::Ident(_) = &stream.peek().kind else {
        return false;
    };

    let mut control_offset = 1;
    if let TokenKind::Ident(state) = &stream.peek_n(control_offset).kind
        && (state.eq_ignore_ascii_case("ON") || state.eq_ignore_ascii_case("OFF"))
    {
        control_offset += 1;
    }

    matches!(
        (&stream.peek_n(control_offset).kind, &stream.peek_n(control_offset + 1).kind),
        (TokenKind::Ident(keyword), TokenKind::Equals) if keyword.eq_ignore_ascii_case("CONTROL")
    )
}

fn parse_generic_switch_control_expression(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<String, ParseError> {
    skip_commas(stream);
    match &stream.peek().kind {
        TokenKind::Ident(keyword) if keyword.eq_ignore_ascii_case("CONTROL") => {
            stream.advance();
        }
        other => {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Xyce generic SWITCH requires CONTROL={{expr}}, found {other:?}"),
            });
        }
    }

    if !stream.consume(&TokenKind::Equals) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "Xyce generic SWITCH CONTROL requires '='".to_string(),
        });
    }

    match &stream.peek().kind {
        TokenKind::Expression(expr) => {
            let expr = expr.clone();
            stream.advance();
            Ok(expr)
        }
        other => Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Xyce generic SWITCH CONTROL requires a braced expression, found {other:?}"
            ),
        }),
    }
}

/// Parse current-controlled switch: W1 n+ n- Vname MODEL [ON|OFF]
pub(super) fn parse_iswitch(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<(), ParseError> {
    let name = expect_element_name(stream, line_num)?;
    let node_pos = expect_node(stream, line_num)?;
    let node_neg = expect_node(stream, line_num)?;
    let control_element = expect_ident(stream, line_num)?;
    let model = expect_model_name(stream, line_num)?;

    // Optional initial state
    let initial_state = parse_switch_state(stream);
    reject_unexpected_tail(stream, line_num, "current-controlled switch")?;

    elements.push(Element {
        name,
        kind: ElementKind::ISwitch {
            control_element,
            model,
            initial_state,
        },
        nodes: vec![node_pos, node_neg],
        provenance: crate::netlist::ElementProvenance::Authored,
    });

    Ok(())
}

/// Parse switch initial state (ON/OFF)
pub(super) fn parse_switch_state(stream: &mut TokenStream) -> Option<SwitchState> {
    skip_commas(stream);

    if let TokenKind::Ident(s) = &stream.peek().kind {
        let upper = s.to_uppercase();
        match upper.as_str() {
            "ON" => {
                stream.advance();
                return Some(SwitchState::On);
            }
            "OFF" => {
                stream.advance();
                return Some(SwitchState::Off);
            }
            _ => {}
        }
    }
    None
}

/// Parse transmission line: T1 port1+ port1- port2+ port2- Z0=val TD=val
/// Or: T1 port1+ port1- port2+ port2- Z0=val F=freq NL=wavelengths
pub(super) fn parse_transmission_line(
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

    let parsed = parse_tline_params(stream, line_num, params, false, defer_simple_param_refs)?;
    let z0 = parsed.z0.ok_or_else(|| ParseError::Syntax {
        line: line_num,
        message: "Transmission line requires Z0".to_string(),
    })?;

    elements.push(Element {
        name,
        kind: ElementKind::TransmissionLine {
            z0: Some(z0),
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

#[derive(Default)]
pub(super) struct ParsedTlineParams {
    pub(super) z0: Option<Value>,
    pub(super) td: Option<Value>,
    pub(super) freq: Option<Value>,
    pub(super) nl: Option<Value>,
    pub(super) model: Option<String>,
    /// Named fields whose expressions resolve once their scope is known.
    pub(super) deferred: Vec<(String, String)>,
}

/// The fields a transmission-line card may set by name.
fn is_tline_field(name: &str) -> bool {
    ["Z0", "ZO", "TD", "F", "FREQ", "NL", "MODEL"]
        .iter()
        .any(|field| name.eq_ignore_ascii_case(field))
}

/// Whether the rest of the card names every field it sets, so that `Z0 100
/// TD 1n` sets Z0 and TD even where parameters have those names too, and
/// `Z0 TD` there gives the two parameters' values in order. A card that
/// names its fields gives an impedance and a delay or a frequency.
fn tline_card_names_its_fields(stream: &TokenStream, params: &ParamContext) -> bool {
    let mut probe = stream.clone();
    let (mut impedance, mut delay) = (false, false);
    loop {
        skip_commas(&mut probe);
        let field = match &probe.peek().kind {
            TokenKind::Newline | TokenKind::Eof => return impedance && delay,
            TokenKind::Ident(name) if is_tline_field(name) => name.to_ascii_uppercase(),
            _ => return false,
        };
        probe.advance();
        probe.consume(&TokenKind::Equals);
        if take_deferrable_value(&mut probe, params, true).is_none() {
            return false;
        }
        impedance |= matches!(field.as_str(), "Z0" | "ZO");
        delay |= matches!(field.as_str(), "TD" | "F" | "FREQ");
    }
}

/// Whether the next token is a value given by position: a number, an
/// expression, or a name that a parameter has.
fn tline_value_by_position(stream: &TokenStream, params: &ParamContext) -> bool {
    match &stream.peek().kind {
        TokenKind::Number(_) | TokenKind::Expression(_) => true,
        TokenKind::Ident(name) => {
            params.has_any_parameter_binding(name)
                || parse_boolean_literal(name).is_some()
                || parse_spice_value(name).is_ok()
        }
        _ => false,
    }
}

pub(super) fn parse_tline_params(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    allow_bare_model: bool,
    defer_simple_param_refs: bool,
) -> Result<ParsedTlineParams, ParseError> {
    let mut parsed = ParsedTlineParams::default();
    let named_value = |stream: &mut TokenStream,
                       field: &str,
                       deferred: &mut Vec<(String, String)>|
     -> Result<Option<Value>, ParseError> {
        let (value, expression) = expect_deferrable_scalar(
            stream,
            line_num,
            params,
            defer_simple_param_refs,
            &format!("Transmission-line {field}"),
        )?;
        if let Some(expression) = expression {
            deferred.push((field.to_string(), expression));
        }
        Ok(Some(value))
    };
    let names_fields = tline_card_names_its_fields(stream, params);

    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        skip_commas(stream);
        if stream.is_eof() || matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            break;
        }

        let has_equals = matches!(stream.peek_n(1).kind, TokenKind::Equals);
        let names_field = has_equals
            || names_fields
                && matches!(&stream.peek().kind, TokenKind::Ident(name) if is_tline_field(name));
        if !names_field && tline_value_by_position(stream, params) {
            // Positional values map to Z0 then TD.
            if parsed.z0.is_none() {
                parsed.z0 = named_value(stream, "Z0", &mut parsed.deferred)?;
            } else if parsed.td.is_none() {
                parsed.td = named_value(stream, "TD", &mut parsed.deferred)?;
            } else {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "Transmission line has too many positional numeric parameters"
                        .to_string(),
                });
            }
            continue;
        }

        let TokenKind::Ident(token) = &stream.peek().kind else {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "Unsupported transmission-line parameter token '{}'",
                    stream.peek().kind
                ),
            });
        };

        let token = token.clone();
        let token_upper = token.to_ascii_uppercase();

        // O/Y/P legacy syntax often uses a bare model token after node list.
        if allow_bare_model && !has_equals && parsed.model.is_none() && !is_tline_field(&token) {
            stream.advance();
            parsed.model = Some(token);
            continue;
        }

        stream.advance();
        if has_equals {
            stream.consume(&TokenKind::Equals);
        }

        match token_upper.as_str() {
            "Z0" | "ZO" => {
                parsed.z0 = named_value(stream, "Z0", &mut parsed.deferred)?;
            }
            "TD" => {
                parsed.td = named_value(stream, "TD", &mut parsed.deferred)?;
            }
            "F" | "FREQ" => {
                parsed.freq = named_value(stream, "F", &mut parsed.deferred)?;
            }
            "NL" => {
                parsed.nl = named_value(stream, "NL", &mut parsed.deferred)?;
            }
            "MODEL" => {
                parsed.model = Some(expect_ident(stream, line_num)?);
            }
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Unsupported transmission-line parameter '{}'", token),
                });
            }
        }
    }

    Ok(parsed)
}
