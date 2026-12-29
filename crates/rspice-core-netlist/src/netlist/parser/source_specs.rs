//! Source specification parsing for independent, voltage, and current sources.

use super::*;
use crate::netlist::{ElementProvenance, SourceDistortionTone};

mod lfsr;
mod multi_tone;
//=============================================================================
// Source Specification Parsing
//=============================================================================

const PWL_REPEAT_VALUE_ERROR: &str =
    "PWL source repeat value (R) must be >= 0 and < last value in time-voltage list";

type SourceValueMapper<'a> =
    dyn Fn(&str, Value, &dyn AbortSignal) -> Result<String, ParseWithAbortError> + 'a;

struct SourceValueMapping<'a> {
    map: &'a SourceValueMapper<'a>,
    abort: &'a dyn AbortSignal,
    error: std::cell::RefCell<Option<ParseWithAbortError>>,
    replacements: std::cell::RefCell<Vec<(std::ops::Range<usize>, String)>>,
}

struct SourceParseContext<'a> {
    params: &'a ParamContext,
    mapping: Option<SourceValueMapping<'a>>,
    direction: Option<&'a std::cell::RefCell<[Derivative; 3]>>,
}

impl std::ops::Deref for SourceParseContext<'_> {
    type Target = ParamContext;

    fn deref(&self) -> &Self::Target {
        self.params
    }
}

/// Only values consumed by the source grammar participate in mapping. Source
/// keywords, PWL paths and PAT bit strings retain their original spelling.
fn expect_value(
    stream: &mut TokenStream,
    line_num: usize,
    context: &SourceParseContext<'_>,
) -> Result<Value, ParseError> {
    let Some(mapping) = &context.mapping else {
        return super::expect_value(stream, line_num, context.params);
    };
    let mapping_error = || ParseError::InvalidValue("source value mapping failed".into());
    if mapping.error.borrow().is_some() {
        return Err(mapping_error());
    }
    skip_commas(stream);
    let start = stream.peek().span.start;
    let sign = match stream.peek().kind {
        TokenKind::Minus => Some("-"),
        TokenKind::Plus => Some("+"),
        _ => None,
    };
    let token = stream.peek_n(usize::from(sign.is_some()));
    let end = token.span.end;
    let expression = match &token.kind {
        TokenKind::Expression(expression) => expression.as_str(),
        _ => token.lexeme.as_str(),
    };
    let expression = sign.map_or_else(
        || expression.to_owned(),
        |sign| format!("{sign}({expression})"),
    );
    let value = super::expect_value(stream, line_num, context.params)?;
    // Mapping can cancel independently of numeric parsing. Retain its typed
    // error across optional-field grammar probes, which only carry ParseError.
    let mapped = (mapping.map)(&expression, value, mapping.abort).map_err(|error| {
        *mapping.error.borrow_mut() = Some(error);
        mapping_error()
    })?;
    mapping
        .replacements
        .borrow_mut()
        .push((start..end, format!("{{{mapped}}}")));
    Ok(value)
}

/// Parse source specification (DC, AC, PULSE, SIN, PWL, PAT, EXP, SFFM, AM,
/// TRNOISE)
///
/// Like ngspice, the DC level, AC small-signal terms, and the transient
/// function may appear in any order on the card, including AC after the
/// transient function ("DC 1 SIN(...) AC 1").
pub(super) fn parse_source_spec_with_direction(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
    direction: Option<&std::cell::RefCell<[Derivative; 3]>>,
) -> Result<(SourceSpec, ElementProvenance), ParseError> {
    // A later unresolved field may follow an already sampled field. A failed
    // attempt must not advance the live stream before the whole card is
    // deferred. Use the same grammar for the probe, including lazy values and
    // optional waveform fields; complete specifications draw live only once.
    if card_values_may_sample(stream) {
        parse_source_spec_impl(
            &mut stream.clone(),
            line_num,
            &SourceParseContext {
                params: &params.isolated_random_clone(),
                mapping: None,
                direction: None,
            },
        )?;
    }
    parse_source_spec_impl(
        stream,
        line_num,
        &SourceParseContext {
            params,
            mapping: None,
            direction,
        },
    )
}

fn parse_source_spec_impl(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<(SourceSpec, ElementProvenance), ParseError> {
    skip_commas(stream);

    // Standard SPICE behavior: missing source spec defaults to DC 0
    if stream.is_eof() || matches!(stream.peek().kind, TokenKind::Newline) {
        return Ok((SourceSpec::Dc(0.0), ElementProvenance::Authored));
    }

    let mut dc_value: Option<Value> = None;
    let mut ac_terms: Option<(Value, Value)> = None;
    let mut transient: Option<SourceSpec> = None;
    let mut rf_port = SourceRfPortBuilder::default();
    let mut distortion_f1: Option<SourceDistortionTone> = None;
    let mut distortion_f2: Option<SourceDistortionTone> = None;
    let mut multiplier: Option<Value> = None;
    let mut multiplier_direction = Ok(Derivative::from(0.0));

    loop {
        skip_commas(stream);
        let keyword = match &stream.peek().kind {
            // An X-line can put M in scope. Only a bare M is a scalar
            // parameter here: M= still starts the source's assignment.
            TokenKind::Ident(s) if source_multiplier_assignment(stream) => s.to_ascii_uppercase(),
            TokenKind::Ident(s)
                if dc_value.is_none()
                    && ac_terms.is_none()
                    && transient.is_none()
                    && !is_source_level_keyword(s)
                    && crate::netlist::lexer::parse_spice_value(s).is_ok() =>
            {
                dc_value = Some(expect_dc_level(stream, line_num, params)?);
                continue;
            }
            TokenKind::Ident(s)
                if dc_value.is_some()
                    && ac_terms.is_none()
                    && transient.is_none()
                    && !is_source_level_keyword(s)
                    && crate::netlist::lexer::parse_spice_value(s).is_ok() =>
            {
                // Xyce accepts extra unlabeled numeric values after the DC
                // source level and ignores them unless an AC/transient keyword
                // gives them meaning.
                let v = expect_value(stream, line_num, params)?;
                if !v.is_finite() {
                    return Err(non_finite_source_value_error(
                        line_num,
                        "source tail",
                        "value",
                        v,
                    ));
                }
                continue;
            }
            TokenKind::Ident(s)
                if dc_value.is_none()
                    && ac_terms.is_none()
                    && transient.is_none()
                    && !is_source_level_keyword(s)
                    && params.get(s).is_some() =>
            {
                dc_value = Some(expect_dc_level(stream, line_num, params)?);
                continue;
            }
            TokenKind::Ident(s)
                if dc_value.is_some()
                    && ac_terms.is_none()
                    && transient.is_none()
                    && !is_source_level_keyword(s)
                    && params.get(s).is_some() =>
            {
                let v = expect_value(stream, line_num, params)?;
                if !v.is_finite() {
                    return Err(non_finite_source_value_error(
                        line_num,
                        "source tail",
                        "value",
                        v,
                    ));
                }
                continue;
            }
            TokenKind::Ident(s) => s.to_uppercase(),
            _ => {
                // A bare leading value is the DC level; later unlabelled
                // values are ignored. A value-shaped token commits to the
                // fallible reader so a bad expression cannot become DC zero.
                if ac_terms.is_none()
                    && transient.is_none()
                    && matches!(
                        stream.peek().kind,
                        TokenKind::Number(_)
                            | TokenKind::Expression(_)
                            | TokenKind::Plus
                            | TokenKind::Minus
                    )
                {
                    if dc_value.is_none() {
                        dc_value = Some(expect_dc_level(stream, line_num, params)?);
                    } else {
                        expect_finite_source_value(
                            stream,
                            line_num,
                            params,
                            "source tail",
                            "value",
                        )?;
                    }
                    continue;
                }
                break;
            }
        };

        match keyword.as_str() {
            "DISTOF1" => {
                if distortion_f1.is_some() {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: "DISTOF1 may be specified at most once per source".to_string(),
                    });
                }
                distortion_f1 = Some(parse_distortion_source_annotation(
                    stream, line_num, params, "DISTOF1",
                )?);
            }
            "DISTOF2" => {
                if distortion_f2.is_some() {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: "DISTOF2 may be specified at most once per source".to_string(),
                    });
                }
                distortion_f2 = Some(parse_distortion_source_annotation(
                    stream, line_num, params, "DISTOF2",
                )?);
            }
            "DC" if dc_value.is_none() => {
                stream.advance();
                // Allow optional = after DC (e.g., "dc = 5" or "dc 5")
                skip_commas(stream);
                let had_equals = stream.consume(&TokenKind::Equals);
                if !had_equals && source_term_is_omitted(stream) {
                    dc_value = Some(0.0);
                } else {
                    dc_value = Some(expect_dc_level(stream, line_num, params)?);
                }
            }
            // QSPICE lets a later `DC=` replace the level: `DC 0 DC=Vout`.
            "DC" if matches!(stream.peek_n(1).kind, TokenKind::Equals) => {
                stream.advance();
                stream.advance();
                skip_commas(stream);
                dc_value = Some(expect_dc_level(stream, line_num, params)?);
            }
            "AC" if ac_terms.is_none() => {
                stream.advance();
                skip_commas(stream);
                stream.consume(&TokenKind::Equals);
                // AC magnitude is optional - defaults to 1.0 if not specified
                let ac_magnitude =
                    optional_ac_value_or_default(stream, line_num, params, "magnitude", 1.0)?;
                // Remove whole turns in degrees, before the conversion can
                // lose the residual angle of a large phase.
                let degrees = optional_ac_value_or_default(stream, line_num, params, "phase", 0.0)?;
                let ac_phase = (degrees % 360.0).to_radians();
                ac_terms = Some((ac_magnitude, ac_phase));
            }
            _ if is_source_port_annotation_keyword(&keyword) => {
                consume_source_port_annotation(stream, line_num, params, &mut rf_port)?;
            }
            _ if is_source_multiplier_parameter(&keyword)
                && matches!(stream.peek_n(1).kind, TokenKind::Equals) =>
            {
                stream.advance();
                stream.advance();
                skip_commas(stream);
                if params.expression_dialect() == crate::config::ExpressionDialect::Xyce {
                    // Xyce's independent-source reader accepts instance-style
                    // assignments after the source waveform and leaves them
                    // to the source device.  The built-in V/ISRC devices do
                    // not define these parameters, so they have no effect on
                    // the source value.  Consume the assignment here to
                    // preserve that compatibility.
                    if !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
                        stream.advance();
                    }
                } else {
                    // ngspice's current source takes `m` as a parallel
                    // multiplier on its whole output: DC, AC and transient
                    // (isrc.c, isrcload.c, isrcacld.c). Its voltage source
                    // has no `m`, and the V card refuses one before its
                    // specification is read.
                    multiplier = Some(if params.direction.is_some() {
                        let value = super::expect_value_capturing_direction(
                            stream,
                            line_num,
                            params.params,
                            Some(&mut multiplier_direction),
                        )?;
                        if !value.is_finite() {
                            return Err(non_finite_source_value_error(
                                line_num, "M", "value", value,
                            ));
                        }
                        value
                    } else {
                        expect_finite_source_value(stream, line_num, params, "M", "value")?
                    });
                }
            }
            _ if (dc_value.is_some() || ac_terms.is_some() || transient.is_some())
                && multi_tone::at_added_tone(stream) =>
            {
                return Err(multi_tone::misplaced_tone(line_num));
            }
            _ if transient.is_none() => {
                match parse_transient_source_spec_keyword(stream, line_num, params)? {
                    Some(spec) => transient = Some(spec),
                    None => break,
                }
            }
            _ => break,
        }
    }

    skip_commas(stream);
    if !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "Unexpected trailing token in source specification: {}",
                stream.peek().kind
            ),
        });
    }

    let source = match (dc_value, ac_terms, transient) {
        (None, None, None)
            if distortion_f1.is_some()
                || distortion_f2.is_some()
                || rf_port.portnum.is_some()
                || multiplier.is_some() =>
        {
            // Annotation-only independent sources retain SPICE's default
            // zero DC value. DISTOF1/DISTOF2 and RF-port metadata are
            // excitations for their own analyses, not ordinary AC terms.
            SourceSpec::Dc(0.0)
        }
        (None, None, None) => {
            // Nothing recognized: surface the same error a bad value gives.
            SourceSpec::Dc(expect_finite_source_value(
                stream, line_num, params, "DC", "value",
            )?)
        }
        (Some(dc_value), None, None) => SourceSpec::Dc(dc_value),
        (None, Some((magnitude, phase)), None) => SourceSpec::Ac { magnitude, phase },
        (Some(dc_value), Some((ac_magnitude, ac_phase)), None) => SourceSpec::DcAc {
            dc_value,
            ac_magnitude,
            ac_phase,
        },
        (None, None, Some(transient)) => transient,
        (Some(dc_value), None, Some(transient)) => SourceSpec::DcTransient {
            dc_value,
            transient: Box::new(transient),
        },
        (None, Some((ac_magnitude, ac_phase)), Some(transient)) => SourceSpec::AcTransient {
            ac_magnitude,
            ac_phase,
            transient: Box::new(transient),
        },
        (Some(dc_value), Some((ac_magnitude, ac_phase)), Some(transient)) => {
            SourceSpec::DcAcTransient {
                dc_value,
                ac_magnitude,
                ac_phase,
                transient: Box::new(transient),
            }
        }
    };

    let source = if distortion_f1.is_some() || distortion_f2.is_some() {
        SourceSpec::Distortion {
            inner: Box::new(source),
            f1: distortion_f1,
            f2: distortion_f2,
        }
    } else {
        source
    };

    let mut source = if let Some(port) = rf_port.into_port() {
        SourceSpec::RfPort {
            inner: Box::new(source),
            port,
        }
    } else {
        source
    };
    let provenance = if let Some(multiplier) = multiplier {
        // The stored source owns effective levels. Differentiate the product
        // before scaling so a zero multiplier still has its own direction.
        if let Some(directions) = params.direction {
            let dm = multiplier_direction
                .map_err(|error| ParseError::InvalidValue(error.to_string()))?;
            let mut levels = directions.borrow_mut();
            levels[0] = levels[0] * multiplier + dm * dc_value.unwrap_or(0.0);
            levels[1] = levels[1] * multiplier + dm * ac_terms.map_or(0.0, |(mag, _)| mag);
        }
        crate::netlist::flattener::scale_source_amplitudes(&mut source, multiplier);
        ElementProvenance::MultipliedCurrentSource(crate::netlist::CurrentSourceScale {
            authored_dc: dc_value,
            multiplier,
        })
    } else {
        ElementProvenance::Authored
    };
    Ok((source, provenance))
}

/// Whether a V card's tail assigns `M=` outside every waveform's
/// parentheses. ngspice's voltage source has no `m` parameter and refuses
/// the card; Xyce's reader accepts and ignores it.
pub(super) fn voltage_source_assigns_multiplier(stream: &TokenStream) -> bool {
    let mut depth = 0usize;
    let tokens = stream.remaining_line_tokens();
    for (index, token) in tokens.iter().enumerate() {
        match &token.kind {
            TokenKind::LParen => depth += 1,
            TokenKind::RParen => depth = depth.saturating_sub(1),
            TokenKind::Ident(name)
                if depth == 0
                    && is_source_multiplier_parameter(name)
                    && tokens
                        .get(index + 1)
                        .is_some_and(|next| matches!(next.kind, TokenKind::Equals)) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Read a `V`/`I` card's waveform specification into a [`SourceSpec`].
///
/// This is the only supported route from source text to a `SourceSpec`, and it
/// is the parser the engine itself uses: a frontend that wants to show what a
/// card will do — a waveform preview, a source inspector, a stimulus library —
/// gets the engine's own reading of the text rather than a second
/// interpretation of it that can disagree.
///
/// # What `raw` is
///
/// The specification alone: everything on the card *after* the instance name
/// and its two node names, and nothing before them. `V1 in 0 PULSE(0 5 0 1n
/// 1n)` is passed here as `PULSE(0 5 0 1n 1n)`. That is exactly what the two
/// element parsers hand it — `collect_deferred_source_spec` takes the tail of
/// the line once the nodes have been consumed — so a caller that strips the
/// same three leading tokens sees the same result the deck does. Trailing
/// annotations belong to the specification and stay: `DC 0 AC 1 90`,
/// `SIN(0 1 1k) AC 1` and `PULSE(0 5) DISTOF1 1` all parse here whole.
///
/// # What `params` is
///
/// The scope any braced expression in `raw` is resolved against. Design
/// variables are the netlister's business, not a preview's: a caller that is
/// only interpreting one card's own text passes `ParamContext::new()`, and any
/// `{name}` in the text then fails to resolve and is reported as a parse error
/// rather than silently taking some other scope's value.
///
/// `line_num` appears in the returned [`ParseError`] and is otherwise unused;
/// a caller with no deck to point at passes `0`, as the flattener does.
///
/// # Errors
///
/// Returns the parser's own diagnostic when the text is not a specification the
/// engine accepts — an unknown waveform keyword, a missing required argument, a
/// value outside the range the family validates.
pub fn parse_source_spec_text(
    raw: &str,
    line_num: usize,
    params: &ParamContext,
) -> Result<SourceSpec, ParseError> {
    parse_source_spec_text_with_provenance(raw, line_num, params).map(|(spec, _)| spec)
}

/// Parse the specification together with the scale needed to rebind DC.
pub fn parse_source_spec_text_with_provenance(
    raw: &str,
    line_num: usize,
    params: &ParamContext,
) -> Result<(SourceSpec, ElementProvenance), ParseError> {
    finish_non_aborting_parse(parse_source_spec_text_with_direction_and_abort(
        raw, line_num, params, None, &NoAbort,
    ))
}

pub(in crate::netlist) fn parse_source_spec_text_with_direction_and_abort(
    raw: &str,
    line_num: usize,
    params: &ParamContext,
    direction: Option<&std::cell::RefCell<[Derivative; 3]>>,
    abort: &dyn AbortSignal,
) -> Result<(SourceSpec, ElementProvenance), ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    let tokens = tokenize(raw).map_err(|err| lex_to_parse_error(err, line_num))?;
    let abort = NumericParseAbort::new(abort);
    let mut stream = TokenStream::new(tokens).with_abort(&abort);
    abort.finish(parse_source_spec_with_direction(
        &mut stream,
        line_num,
        params,
        direction,
    ))
}

/// Resolve a source once in its lexical scope and retain mapped scalar values
/// for later sampling. The ordinary parser owns field boundaries and validation.
pub(in crate::netlist) fn map_source_spec_values(
    raw: &str,
    params: &ParamContext,
    abort: &dyn AbortSignal,
    map: &SourceValueMapper<'_>,
) -> Result<String, ParseWithAbortError> {
    ensure_parse_not_aborted(abort)?;
    let tokens = tokenize(raw).map_err(|error| lex_to_parse_error(error, 0))?;
    let abort = NumericParseAbort::new(abort);
    let context = SourceParseContext {
        params,
        direction: None,
        mapping: Some(SourceValueMapping {
            map,
            abort: &abort,
            error: Default::default(),
            replacements: Default::default(),
        }),
    };
    let result = parse_source_spec_impl(
        &mut TokenStream::new(tokens).with_abort(&abort),
        0,
        &context,
    );
    let mapping = context.mapping.unwrap();
    abort.finish(match mapping.error.into_inner() {
        Some(error) => Err(error),
        None => result.map_err(ParseWithAbortError::from),
    })?;
    let mut mapped = String::with_capacity(raw.len());
    let mut cursor = 0;
    for (span, replacement) in mapping.replacements.into_inner() {
        mapped.push_str(&raw[cursor..span.start]);
        mapped.push_str(&replacement);
        cursor = span.end;
    }
    mapped.push_str(&raw[cursor..]);
    Ok(mapped)
}

/// Inspect an independent source's declared data-file dependency, including
/// deferred statistical or trial-dependent waveforms. Numeric values are not
/// evaluated; the parser's waveform registry and PWL filename grammar determine
/// ownership. This is a dependency query, not numerical waveform validation.
pub fn independent_source_file_dependency(
    kind: &ElementKind,
) -> Result<Option<std::borrow::Cow<'_, str>>, ParseError> {
    match kind {
        ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => {
            Ok(spec.file_dependency().map(std::borrow::Cow::Borrowed))
        }
        ElementKind::VoltageSourceDeferred(raw) | ElementKind::CurrentSourceDeferred(raw) => {
            deferred_source_file_dependency(raw)
                .map(|dependency| dependency.map(|file| std::borrow::Cow::Owned(file.path)))
        }
        _ => Ok(None),
    }
}

struct SourceFileDependency {
    path: String,
    span: std::ops::Range<usize>,
}

/// Resolve only the filename; instance and statistical value expressions must
/// stay unevaluated until the source's scope is materialized.
pub(in crate::netlist) fn normalize_deferred_source_file_path(
    raw: &mut String,
    base: &std::path::Path,
) -> Result<(), ParseError> {
    let Some(file) = deferred_source_file_dependency(raw)? else {
        return Ok(());
    };
    let candidate = crate::naming::source_path_literal_to_host_path(&file.path);
    if candidate.is_absolute() {
        return Ok(());
    }
    let resolved = base.join(candidate).to_string_lossy().into_owned();
    let quoted = crate::netlist::lexer::quote_deck_path(&resolved).ok_or_else(|| {
        ParseError::InvalidValue(format!(
            "PWL filename cannot be represented as a quoted SPICE path: {resolved}"
        ))
    })?;
    raw.replace_range(file.span, &quoted);
    Ok(())
}

fn deferred_source_file_dependency(raw: &str) -> Result<Option<SourceFileDependency>, ParseError> {
    let tokens = tokenize(raw).map_err(|error| lex_to_parse_error(error, 0))?;
    let mut stream = TokenStream::new(tokens);
    loop {
        skip_commas(&mut stream);
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            return Ok(None);
        }
        let keyword = match &stream.peek().kind {
            TokenKind::Ident(name) => Some(name.to_ascii_uppercase()),
            _ => None,
        };
        match keyword.as_deref() {
            Some("PWL") => {
                stream.advance();
                let has_paren = stream.consume(&TokenKind::LParen);
                if !matches!(&stream.peek().kind, TokenKind::Ident(name) if name.eq_ignore_ascii_case("FILE"))
                {
                    return Ok(None);
                }
                stream.advance();
                stream.consume(&TokenKind::Equals);
                return parse_pwl_file_dependency(&mut stream, 0, has_paren).map(Some);
            }
            Some("WAVEFILE") => {
                stream.advance();
                stream.consume(&TokenKind::Equals);
                return parse_wavefile_dependency(&mut stream, 0).map(Some);
            }
            // A source has one transient waveform. PWL/FILE names inside a
            // different waveform's samples cannot declare a second waveform.
            Some(name) if transient_source_parser(name).is_some() => return Ok(None),
            Some("DC") => {
                stream.advance();
                skip_commas(&mut stream);
                let had_equals = stream.consume(&TokenKind::Equals);
                if had_equals || !source_term_is_omitted(&stream) {
                    skip_source_value_syntax(&mut stream)?;
                }
            }
            Some(name @ ("AC" | "DISTOF1" | "DISTOF2")) => {
                stream.advance();
                skip_commas(&mut stream);
                if name == "AC" {
                    stream.consume(&TokenKind::Equals);
                }
                for _ in 0..2 {
                    skip_commas(&mut stream);
                    if source_term_is_omitted(&stream) {
                        break;
                    }
                    skip_source_value_syntax(&mut stream)?;
                }
            }
            Some(name) if is_source_port_annotation_keyword(name) => {
                stream.advance();
                skip_commas(&mut stream);
                stream.consume(&TokenKind::Equals);
                skip_source_value_syntax(&mut stream)?;
            }
            Some(name)
                if is_source_multiplier_parameter(name)
                    && matches!(stream.peek_n(1).kind, TokenKind::Equals) =>
            {
                stream.advance();
                stream.advance();
                skip_commas(&mut stream);
                if !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
                    stream.advance();
                }
            }
            _ => skip_source_value_syntax(&mut stream)?,
        }
    }
}

/// The scalar token grammar accepted by `expect_value`, without parameter
/// lookup or expression evaluation. Braced/quoted expressions are one lexer
/// token, so keyword-like variable names inside them never become source cards.
fn skip_source_value_syntax(stream: &mut TokenStream) -> Result<(), ParseError> {
    skip_commas(stream);
    if matches!(stream.peek().kind, TokenKind::Plus | TokenKind::Minus) {
        stream.advance();
    }
    match &stream.peek().kind {
        TokenKind::Number(_) | TokenKind::Ident(_) | TokenKind::Expression(_) => {
            stream.advance();
            Ok(())
        }
        token => Err(ParseError::Syntax {
            line: 0,
            message: format!("Expected a source value token, found {token}"),
        }),
    }
}

fn parse_distortion_source_annotation(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    expected_name: &str,
) -> Result<SourceDistortionTone, ParseError> {
    let TokenKind::Ident(keyword) = &stream.peek().kind else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("expected {expected_name} source annotation"),
        });
    };
    let source_name = keyword.to_ascii_uppercase();
    debug_assert_eq!(source_name, expected_name);
    stream.advance();

    let magnitude = optional_distortion_value(stream, line_num, params, &source_name, "magnitude")?
        .unwrap_or(1.0);
    let phase = optional_distortion_value(stream, line_num, params, &source_name, "phase")?
        .unwrap_or(0.0)
        .to_radians();

    Ok(SourceDistortionTone { magnitude, phase })
}

fn optional_distortion_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    source_name: &str,
    arg_name: &str,
) -> Result<Option<Value>, ParseError> {
    skip_commas(stream);
    if source_term_is_omitted(stream) {
        return Ok(None);
    }

    let found = stream.peek().kind.to_string();
    let value = expect_value(stream, line_num, params).map_err(|err| ParseError::Syntax {
        line: line_num,
        message: format!("{source_name} {arg_name} expected numeric value, found {found} ({err})"),
    })?;
    if !value.is_finite() {
        return Err(non_finite_source_value_error(
            line_num,
            source_name,
            arg_name,
            value,
        ));
    }
    Ok(Some(value))
}

fn is_source_level_keyword(keyword: &str) -> bool {
    transient_source_parser(keyword).is_some()
        || is_source_port_annotation_keyword(keyword)
        || matches!(
            keyword.to_ascii_uppercase().as_str(),
            "DC" | "AC" | "DISTOF1" | "DISTOF2"
        )
}

fn is_source_port_annotation_keyword(keyword: &str) -> bool {
    matches!(
        keyword.to_ascii_uppercase().as_str(),
        "PORT" | "PORTNUM" | "Z0" | "PWR" | "FREQ" | "PHASE"
    )
}

#[derive(Default)]
struct SourceRfPortBuilder {
    portnum: Option<usize>,
    z0: Option<Value>,
    power: Option<Value>,
    frequency: Option<Value>,
    phase: Option<Value>,
}

impl SourceRfPortBuilder {
    fn into_port(self) -> Option<SourceRfPort> {
        Some(SourceRfPort {
            portnum: self.portnum?,
            z0: self.z0.unwrap_or(50.0),
            power: self.power,
            frequency: self.frequency,
            phase: self.phase,
            // An annotated source drives its port node directly.
            reference_plane: None,
        })
    }
}

fn consume_source_port_annotation(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    rf_port: &mut SourceRfPortBuilder,
) -> Result<(), ParseError> {
    let keyword = expect_ident(stream, line_num)?;
    skip_commas(stream);
    stream.consume(&TokenKind::Equals);
    let value = expect_finite_source_value(stream, line_num, params, &keyword, "value")?;
    match keyword.to_ascii_uppercase().as_str() {
        "PORT" | "PORTNUM" => {
            if value < 1.0 || value.fract().abs() > 1e-12 {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("{keyword} requires a positive integer value"),
                });
            }
            rf_port.portnum = Some(value as usize);
        }
        "Z0" => {
            if value <= 0.0 {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "Z0 requires a positive impedance".to_string(),
                });
            }
            rf_port.z0 = Some(value);
        }
        "PWR" => {
            if value < 0.0 {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "PWR requires a non-negative power".to_string(),
                });
            }
            rf_port.power = Some(value);
        }
        "FREQ" => {
            if value <= 0.0 {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "FREQ requires a positive frequency".to_string(),
                });
            }
            rf_port.frequency = Some(value);
        }
        "PHASE" => {
            rf_port.phase = Some(value);
        }
        _ => {}
    }
    Ok(())
}

fn optional_ac_value_or_default(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    arg_name: &str,
    default: Value,
) -> Result<Value, ParseError> {
    skip_commas(stream);
    if source_term_is_omitted(stream) {
        return Ok(default);
    }

    let found = stream.peek().kind.to_string();
    let value =
        expect_source_field_value(stream, line_num, params, "AC", arg_name).map_err(|err| {
            ParseError::Syntax {
                line: line_num,
                message: format!("AC {arg_name} expected numeric value, found {found} ({err})"),
            }
        })?;
    if !value.is_finite() {
        return Err(non_finite_source_value_error(
            line_num, "AC", arg_name, value,
        ));
    }
    Ok(value)
}

/// The lexical dependency scan and numeric parse must agree on where
/// optional DC, AC and distortion terms stop, including in a subcircuit.
fn source_term_is_omitted(stream: &TokenStream) -> bool {
    match &stream.peek().kind {
        TokenKind::Newline | TokenKind::Eof => true,
        TokenKind::Ident(keyword) => {
            is_source_level_keyword(keyword) || source_multiplier_assignment(stream)
        }
        _ => false,
    }
}

/// Whether the stream is at an `M=` assignment, which ends any optional
/// value before it (`AC 1 m=2` has no phase).
fn source_multiplier_assignment(stream: &TokenStream) -> bool {
    matches!(&stream.peek().kind, TokenKind::Ident(keyword) if is_source_multiplier_parameter(keyword))
        && matches!(stream.peek_n(1).kind, TokenKind::Equals)
}

type TransientSourceParser =
    fn(&mut TokenStream, usize, &SourceParseContext<'_>) -> Result<SourceSpec, ParseError>;

fn transient_source_parser(keyword: &str) -> Option<TransientSourceParser> {
    Some(match keyword.to_ascii_uppercase().as_str() {
        "PULSE" => parse_pulse_spec,
        "SIN" | "SINE" => parse_sin_spec,
        "PWL" => parse_pwl_spec,
        "WAVEFILE" => parse_wavefile_spec,
        "PAT" => parse_pat_spec,
        "EXP" => parse_exp_spec,
        "SFFM" => parse_sffm_spec,
        "AM" => parse_am_spec,
        "TRNOISE" => parse_trnoise_spec,
        "TRRANDOM" => parse_trrandom_spec,
        "LFSR" => lfsr::parse_lfsr_spec,
        _ => return None,
    })
}

fn parse_transient_source_spec_keyword(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<Option<SourceSpec>, ParseError> {
    skip_commas(stream);
    let TokenKind::Ident(keyword) = &stream.peek().kind else {
        return Ok(None);
    };
    let Some(parser) = transient_source_parser(keyword) else {
        return Ok(None);
    };
    stream.advance();
    parser(stream, line_num, params).map(Some)
}

/// Parse TRNOISE(NA NT NALPHA NAMP [RTSAM RTSCAPT RTSEMT]).
///
fn parse_trnoise_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    let has_paren = stream.consume(&TokenKind::LParen);

    let na = source_value_or_default(stream, line_num, params, "TRNOISE", "NA", has_paren, 0.0)?;
    let nt = source_value_or_default(stream, line_num, params, "TRNOISE", "NT", has_paren, 0.0)?;
    let nalpha = source_value_or_default(
        stream, line_num, params, "TRNOISE", "NALPHA", has_paren, 0.0,
    )?;
    let namp =
        source_value_or_default(stream, line_num, params, "TRNOISE", "NAMP", has_paren, 0.0)?;
    let rts_amplitude =
        source_optional_value(stream, line_num, params, "TRNOISE", "RTSAM", has_paren)?;
    let rts_capture =
        source_optional_value(stream, line_num, params, "TRNOISE", "RTSCAPT", has_paren)?;
    let rts_emit = source_optional_value(stream, line_num, params, "TRNOISE", "RTSEMT", has_paren)?;

    close_source_args(stream, line_num, "TRNOISE", has_paren)?;

    let rts_amplitude = rts_amplitude.unwrap_or(0.0);
    let rts_capture = rts_capture.unwrap_or(0.0);
    let rts_emit = rts_emit.unwrap_or(0.0);

    if (na != 0.0 || namp != 0.0 && nalpha > 0.0) && !(nt.is_finite() && nt > 0.0) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "TRNOISE requires a positive sample interval NT".to_string(),
        });
    }
    // NALPHA=0 is accepted and disables the flicker component, including
    // the spelling used by ngspice's distributed simple-noise.cir. Negative
    // alpha and alpha >= 2 remain outside the supported Kasdin range.
    if namp != 0.0 && !(0.0..2.0).contains(&nalpha) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "TRNOISE NALPHA must satisfy 0 <= NALPHA < 2 when NAMP is set".to_string(),
        });
    }
    let incomplete_rts_is_disabled = rts_capture == 0.0 && rts_emit == 0.0;
    let rts_is_requested = rts_amplitude != 0.0 && !incomplete_rts_is_disabled;
    let rts_times_are_positive =
        rts_capture.is_finite() && rts_capture > 0.0 && rts_emit.is_finite() && rts_emit > 0.0;
    if rts_is_requested && !rts_times_are_positive {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "TRNOISE RTS requires positive capture and emission mean times".to_string(),
        });
    }

    Ok(SourceSpec::TrNoise {
        na,
        nt,
        nalpha,
        namp,
        rts_amplitude,
        rts_capture,
        rts_emit,
    })
}

/// Parse `TRRANDOM(TYPE TS [TD [PARAM1 [PARAM2]]])` using the ngspice
/// distribution defaults documented for independent sources.
fn parse_trrandom_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    let has_paren = stream.consume(&TokenKind::LParen);
    let distribution =
        source_optional_value(stream, line_num, params, "TRRANDOM", "TYPE", has_paren)?
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: "TRRANDOM requires TYPE and TS".to_string(),
            })?;
    let sample_interval = source_optional_value(
        stream, line_num, params, "TRRANDOM", "TS", has_paren,
    )?
    .ok_or_else(|| ParseError::Syntax {
        line: line_num,
        message: "TRRANDOM requires TYPE and TS".to_string(),
    })?;
    let delay =
        source_value_or_default(stream, line_num, params, "TRRANDOM", "TD", has_paren, 0.0)?;
    let parameter1 = source_value_or_default(
        stream, line_num, params, "TRRANDOM", "PARAM1", has_paren, 1.0,
    )?;
    let parameter2 = source_value_or_default(
        stream, line_num, params, "TRRANDOM", "PARAM2", has_paren, 0.0,
    )?;
    close_source_args(stream, line_num, "TRRANDOM", has_paren)?;

    let rounded = distribution.round();
    if !distribution.is_finite()
        || (distribution - rounded).abs() > f64::EPSILON
        || !(1.0..=4.0).contains(&rounded)
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "TRRANDOM TYPE must be an integer from 1 through 4".to_string(),
        });
    }
    if !(sample_interval.is_finite() && sample_interval > 0.0) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "TRRANDOM requires a positive sample interval TS".to_string(),
        });
    }
    if !(delay.is_finite()
        && delay >= 0.0
        && parameter1.is_finite()
        && parameter2.is_finite()
        && parameter1 >= 0.0)
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "TRRANDOM delay and distribution parameters must be finite and non-negative where required".to_string(),
        });
    }

    Ok(SourceSpec::TrRandom {
        distribution: rounded as u8,
        sample_interval,
        delay,
        parameter1,
        parameter2,
    })
}

/// Parse SFFM(VO VA FC MDI FM TD PHASEM PHASEC); omitted values stay NaN so
/// the transient runtime can resolve its dialect's tstop-based defaults.
fn parse_sffm_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    let has_paren = stream.consume(&TokenKind::LParen);

    let offset = source_optional_value(stream, line_num, params, "SFFM", "VO", has_paren)?;
    let amplitude = source_optional_value(stream, line_num, params, "SFFM", "VA", has_paren)?;
    require_leading_source_values(
        line_num,
        "SFFM",
        &["VO", "VA"],
        leading_source_values(&[offset, amplitude]),
    )?;
    let (offset, amplitude) = (offset.unwrap_or(0.0), amplitude.unwrap_or(1.0));
    let carrier_freq = source_optional_value(stream, line_num, params, "SFFM", "FC", has_paren)?
        .unwrap_or(Value::NAN);
    let modulation_index =
        source_optional_value(stream, line_num, params, "SFFM", "MDI", has_paren)?
            .unwrap_or(Value::NAN);
    let signal_freq = source_optional_value(stream, line_num, params, "SFFM", "FM", has_paren)?
        .unwrap_or(Value::NAN);
    let delay = source_value_or_default(stream, line_num, params, "SFFM", "TD", has_paren, 0.0)?;
    // SFFM/AM phases stay in degrees: the runtime converts exactly like
    // ngspice's vsrcload.c so the stored spec mirrors the netlist text.
    let phase_modulation =
        source_value_or_default(stream, line_num, params, "SFFM", "PHASEM", has_paren, 0.0)?;
    let phase_carrier =
        source_value_or_default(stream, line_num, params, "SFFM", "PHASEC", has_paren, 0.0)?;

    close_source_args(stream, line_num, "SFFM", has_paren)?;

    if carrier_freq.is_finite()
        && signal_freq.is_finite()
        && signal_freq > 0.0
        && modulation_index.is_finite()
        && modulation_index > carrier_freq / signal_freq
    {
        log::warn!(
            "line {line_num}: SFFM modulation index {modulation_index} exceeds FC/FM = {}; \
             the ngspice dialect limits it to that ratio",
            carrier_freq / signal_freq
        );
    }
    if delay != 0.0 || phase_modulation != 0.0 || phase_carrier != 0.0 {
        log::warn!(
            "line {line_num}: SFFM TD, PHASEM and PHASEC are read only by the ngspice dialect"
        );
    }

    Ok(SourceSpec::Sffm {
        offset,
        amplitude,
        carrier_freq,
        modulation_index,
        signal_freq,
        delay,
        phase_modulation,
        phase_carrier,
    })
}

/// Parse AM(VO VMO VMA FM FC TD PHASEM PHASEC); omitted frequencies stay
/// NaN so the transient runtime can resolve ngspice's tstop-based defaults.
fn parse_am_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    let has_paren = stream.consume(&TokenKind::LParen);

    let offset = source_optional_value(stream, line_num, params, "AM", "VO", has_paren)?;
    let modulation_offset =
        source_optional_value(stream, line_num, params, "AM", "VMO", has_paren)?;
    require_leading_source_values(
        line_num,
        "AM",
        &["VO", "VMO"],
        leading_source_values(&[offset, modulation_offset]),
    )?;
    let (offset, modulation_offset) = (offset.unwrap_or(0.0), modulation_offset.unwrap_or(0.0));
    let modulation_amplitude =
        source_value_or_default(stream, line_num, params, "AM", "VMA", has_paren, 1.0)?;
    let modulating_freq = source_optional_value(stream, line_num, params, "AM", "FM", has_paren)?
        .unwrap_or(Value::NAN);
    let carrier_freq = source_optional_value(stream, line_num, params, "AM", "FC", has_paren)?
        .unwrap_or(Value::NAN);
    let delay = source_value_or_default(stream, line_num, params, "AM", "TD", has_paren, 0.0)?;
    let phase_modulation =
        source_value_or_default(stream, line_num, params, "AM", "PHASEM", has_paren, 0.0)?;
    let phase_carrier =
        source_value_or_default(stream, line_num, params, "AM", "PHASEC", has_paren, 0.0)?;

    close_source_args(stream, line_num, "AM", has_paren)?;

    Ok(SourceSpec::Am {
        offset,
        modulation_offset,
        modulation_amplitude,
        modulating_freq,
        carrier_freq,
        delay,
        phase_modulation,
        phase_carrier,
    })
}

/// LTspice 26.1.1 reports the durations it substitutes for zero edges.
/// Both take a tenth of the shorter positive plateau, before either edge
/// has consumed any of the available off time.
fn ltspice_zero_pulse_edges(
    rise: &mut Option<Value>,
    fall: &mut Option<Value>,
    width: Option<Value>,
    period: &mut Value,
    pulse_count: &mut Value,
) {
    if *rise != Some(0.0) && *fall != Some(0.0) {
        return;
    }
    let (tr, tf, pw) = (
        rise.unwrap_or(0.0),
        fall.unwrap_or(0.0),
        width.unwrap_or(0.0),
    );
    if tr < 0.0 || tf < 0.0 || pw < 0.0 || *period < 0.0 {
        return;
    }
    let occupied = tr + pw + tf;
    if *period <= occupied {
        if occupied == 0.0 {
            // An all-zero timing list yields a single 10 ns + 10 ns
            // triangle, even with an explicit repetition count.
            *pulse_count = 1.0;
        } else {
            // LTspice leaves a small positive off time even when the
            // authored period is exactly the occupied duration.
            let extended = occupied * (1.0 + 2e-15);
            if !extended.is_finite() {
                return;
            }
            *period = extended;
        }
    }
    let off = if period.is_nan() {
        0.0
    } else {
        *period - pw - tr - tf
    };
    let edge = if off > 0.0 && pw > 0.0 {
        0.1 * off.min(pw)
    } else if off > 0.0 || pw > 0.0 {
        0.1 * off.max(pw)
    } else if tr + tf > 0.0 {
        0.1 * (tr + tf)
    } else {
        10e-9
    };
    for duration in [rise, fall] {
        if *duration == Some(0.0) {
            *duration = Some(edge);
        }
    }
}

fn parse_pulse_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    use crate::netlist::SourceSimulator::{Ltspice, Qspice};

    // Consume opening paren if present
    let has_paren = stream.consume(&TokenKind::LParen);
    // Xyce accepts a redundant grouping layer around the numeric argument
    // list (for example, PULSE((V1 V2 TD TR TF PW PER))).  Keep both closing
    // delimiters paired so the outer source-spec parser sees the following
    // AC/DC/transient annotations at the correct level.
    let nested_paren = has_paren && stream.consume(&TokenKind::LParen);

    let v1 = source_optional_value(stream, line_num, params, "PULSE", "V1", has_paren)?;
    let v2 = source_optional_value(stream, line_num, params, "PULSE", "V2", has_paren)?;
    // Xyce asks only for V1, as HSPICE does; ngspice and PSpice need V2 too.
    let required: &[&str] = if xyce_source_dialect(params) {
        &["V1"]
    } else {
        &["V1", "V2"]
    };
    require_leading_source_values(
        line_num,
        "PULSE",
        required,
        leading_source_values(&[v1, v2]),
    )?;
    // Only a Xyce card can leave V2 out, and Xyce defaults it to 0 (Xyce
    // Reference Guide 7.10, Table 2-60).
    let (v1, v2) = (v1.unwrap_or(0.0), v2.unwrap_or(0.0));
    let mut delay =
        source_value_or_default(stream, line_num, params, "PULSE", "TD", has_paren, 0.0)?;
    // Keep omitted timing fields as NaN sentinels so the transient resolves
    // them against its own TSTEP and TSTOP (`SourceRules::default_for`).
    let mut rise = source_optional_value(stream, line_num, params, "PULSE", "TR", has_paren)?;
    let mut fall = source_optional_value(stream, line_num, params, "PULSE", "TF", has_paren)?;
    let width = source_optional_value(stream, line_num, params, "PULSE", "PW", has_paren)?;
    let width_defaults_to_zero = rise.is_some() && fall.is_some() && width.is_none();
    let mut period = source_optional_value(stream, line_num, params, "PULSE", "PER", has_paren)?
        .unwrap_or(Value::NAN);
    let count = source_optional_value(stream, line_num, params, "PULSE", "NP", has_paren)?;
    let mut pulse_count = count.unwrap_or(0.0);

    close_source_args(stream, line_num, "PULSE", has_paren)?;
    if nested_paren {
        close_source_args(stream, line_num, "PULSE", has_paren)?;
    }

    // QSPICE uses the authored PER for standalone bias and extends it
    // only when resolving the waveform. LTspice always uses the extension.
    if params.source_profile == Some(Ltspice)
        && let (Some(tr), Some(tf), Some(pw)) = (rise, fall, width)
        && tr > 0.0
        && tf > 0.0
        && pw >= 0.0
        && period > 0.0
    {
        let occupied = tr + pw + tf;
        if occupied.is_finite() {
            period = period.max(occupied);
        }
    }
    if params.source_profile == Some(Ltspice) {
        if rise.is_none() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: "LTspice PULSE requires at least four values: V1 V2 TD TR".to_owned(),
            });
        }
        delay = delay.max(0.0);
        ltspice_zero_pulse_edges(&mut rise, &mut fall, width, &mut period, &mut pulse_count);
        // LTspice always emits its first pulse, even for 0 < NP < 1.
        if pulse_count > 0.0 {
            pulse_count = pulse_count.max(1.0);
        }
    }

    // QSPICE repeats an omitted NP but holds V1 for an explicit NP <= 0.
    // Retain the pulse so source selection and DC/AC overrides still work.
    let v2 = if params.source_profile == Some(Qspice) && count.is_some_and(|n| n <= 0.0) {
        v1
    } else {
        v2
    };
    Ok(SourceSpec::Pulse {
        v1,
        v2,
        delay,
        rise: rise.unwrap_or(Value::NAN),
        fall: fall.unwrap_or(Value::NAN),
        width: width.unwrap_or(Value::NAN),
        period,
        pulse_count,
        width_defaults_to_zero,
        timing_rule: if params.source_profile == Some(Qspice) {
            crate::netlist::PulseTimingRule::Qspice
        } else {
            crate::netlist::PulseTimingRule::Dialect
        },
    })
}

fn parse_sin_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    let has_paren = stream.consume(&TokenKind::LParen);

    let offset = source_optional_value(stream, line_num, params, "SIN", "VO", has_paren)?;
    let amplitude = source_optional_value(stream, line_num, params, "SIN", "VA", has_paren)?;
    let frequency = source_optional_value(stream, line_num, params, "SIN", "FREQ", has_paren)?;
    // Xyce also asks for FREQ; ngspice defaults it to 1/TSTOP.
    let required: &[&str] = if xyce_source_dialect(params) {
        &["VO", "VA", "FREQ"]
    } else {
        &["VO", "VA"]
    };
    require_leading_source_values(
        line_num,
        "SIN",
        required,
        leading_source_values(&[offset, amplitude, frequency]),
    )?;
    let (offset, amplitude) = (offset.unwrap_or(0.0), amplitude.unwrap_or(1.0));
    let frequency = frequency.unwrap_or(Value::NAN);
    let delay = source_value_or_default(stream, line_num, params, "SIN", "TD", has_paren, 0.0)?;
    let damping =
        source_value_or_default(stream, line_num, params, "SIN", "THETA", has_paren, 0.0)?;
    // SPICE SIN phase is specified in degrees; store radians internally.
    let phase = source_value_or_default(stream, line_num, params, "SIN", "PHASE", has_paren, 0.0)?
        .to_radians();
    // LTspice and QSPICE stop after NCYCLES cycles; a count that is not
    // positive runs on, as in both. Xyce reads six values.
    let cycles = if xyce_source_dialect(params) {
        None
    } else {
        source_optional_value(stream, line_num, params, "SIN", "NCYCLES", has_paren)?
            .filter(|cycles| *cycles > 0.0)
    };

    close_source_args(stream, line_num, "SIN", has_paren)?;

    let sin = SourceSpec::Sin {
        offset,
        amplitude,
        frequency,
        delay,
        damping,
        phase,
        cycles,
        timing_rule: match params.source_profile {
            Some(crate::netlist::SourceSimulator::Ltspice) => {
                crate::netlist::SinTimingRule::Ltspice
            }
            Some(crate::netlist::SourceSimulator::Qspice) => crate::netlist::SinTimingRule::Qspice,
            _ => crate::netlist::SinTimingRule::Dialect,
        },
    };
    if has_paren {
        multi_tone::with_added_tones(stream, line_num, params, sin)
    } else {
        Ok(sin)
    }
}

fn parse_pwl_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    use crate::netlist::PwlDataRule;

    let has_paren = stream.consume(&TokenKind::LParen);
    let rule = PwlDataRule::from_profile(params.source_profile);

    // PWL FILE="path" [TD=..] [R=..] [TSCALE=..] [VSCALE=..] [TOFFSET=..] [VOFFSET=..]
    if let TokenKind::Ident(s) = &stream.peek().kind
        && s.eq_ignore_ascii_case("FILE")
    {
        stream.advance();
        stream.consume(&TokenKind::Equals);

        let path = parse_pwl_file_path(stream, line_num, has_paren)?;

        let mut time_scale = 1.0;
        let mut value_scale = 1.0;
        let mut time_offset = 0.0;
        let mut value_offset = 0.0;
        let mut delay = 0.0;
        let mut repeat_from = None;

        loop {
            skip_commas(stream);
            if source_args_end(stream, has_paren) {
                break;
            }

            let TokenKind::Ident(key) = &stream.peek().kind else {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Unsupported PWL FILE option token '{}'", stream.peek().kind),
                });
            };
            let key = key.clone();
            let key_upper = key.to_uppercase();
            stream.advance();

            let target = match key_upper.as_str() {
                key if is_pwl_file_time_scale_key(key) => &mut time_scale,
                key if is_pwl_file_value_scale_key(key) => &mut value_scale,
                key if is_pwl_file_time_offset_key(key) => &mut time_offset,
                key if is_pwl_file_value_offset_key(key) => &mut value_offset,
                key if is_pwl_file_delay_key(key) => &mut delay,
                "R" | "REPEAT" => {
                    if !stream.consume(&TokenKind::Equals) {
                        return Err(ParseError::Syntax {
                            line: line_num,
                            message: format!("PWL FILE option '{key}' requires '='"),
                        });
                    }
                    repeat_from = Some(
                        source_optional_value(
                            stream, line_num, params, "PWL FILE", &key_upper, has_paren,
                        )?
                        .ok_or_else(|| ParseError::Syntax {
                            line: line_num,
                            message: format!("PWL FILE option '{key}' requires a value"),
                        })?,
                    );
                    continue;
                }
                _ => {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: format!("Unsupported PWL FILE option '{key}'"),
                    });
                }
            };

            if !stream.consume(&TokenKind::Equals) {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("PWL FILE option '{key}' requires '='"),
                });
            }

            *target =
                source_optional_value(stream, line_num, params, "PWL FILE", &key_upper, has_paren)?
                    .ok_or_else(|| ParseError::Syntax {
                        line: line_num,
                        message: format!("PWL FILE option '{key}' requires a value"),
                    })?;
        }

        close_source_args(stream, line_num, "PWL FILE", has_paren)?;
        validate_pwl_file_scaling(line_num, time_scale, value_scale, time_offset, value_offset)?;
        validate_pwl_delay(line_num, delay, "PWL FILE")?;
        validate_pwl_repeat_from(line_num, repeat_from)?;

        return Ok(SourceSpec::PwlFile {
            path,
            time_scale,
            value_scale,
            time_offset,
            value_offset,
            delay,
            repeat_from,
            wav_channel: None,
            data_rule: rule,
        });
    }

    let mut points = Vec::new();
    while !stream.is_eof() {
        skip_commas(stream);

        if matches!(
            stream.peek().kind,
            TokenKind::RParen | TokenKind::Newline | TokenKind::Eof
        ) {
            break;
        }

        let grouped_pair = stream.consume(&TokenKind::LParen);
        if !grouped_pair && pwl_timing_option_ahead(stream) {
            break;
        }
        // LTspice and QSPICE count a time written `+1m` from the point before
        // it, and the first one from zero.
        let since = (!params.signed_pwl_times() && stream.consume(&TokenKind::Plus)).then(|| {
            points
                .last()
                .map_or(0.0, |&(time, _): &(Value, Value)| time)
        });
        if let Some(time) =
            source_optional_value(stream, line_num, params, "PWL", "time", has_paren)?
        {
            let time = since.unwrap_or(0.0) + time;
            let Some(value) =
                source_optional_value(stream, line_num, params, "PWL", "value", has_paren)?
            else {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "PWL requires complete time/value pairs".to_string(),
                });
            };
            if grouped_pair && !stream.consume(&TokenKind::RParen) {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("PWL point pair expected ')' before {}", stream.peek().kind),
                });
            }
            points.push((time, value));
        } else {
            if grouped_pair {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "PWL point pair requires a time/value pair".to_string(),
                });
            }
            break;
        }
    }

    close_source_args(stream, line_num, "PWL", has_paren)?;
    let (delay, repeat_from) = parse_pwl_timing_options(stream, line_num, params)?;

    // ngspice and Xyce both refuse a PWL with no time/value pair; a silent
    // 0 V waveform is not what the card asked for.
    if points.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "PWL requires at least one time/value pair, but the card gives none"
                .to_string(),
        });
    }
    // Resolve relative times against the authored predecessor before
    // coalescing any rows. The final resolved knot also bounds R=.
    if rule == PwlDataRule::Ltspice {
        if points[0].0 < 0.0 {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "LTspice inline PWL times must be nonnegative, got {}",
                    points[0].0
                ),
            });
        }
        if let Some(pair) = points.windows(2).find(|pair| pair[1].0 <= pair[0].0) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!(
                    "LTspice inline PWL times must increase strictly, got {} after {}",
                    pair[1].0, pair[0].0
                ),
            });
        }
    } else {
        rule.normalize_table(&mut points);
    }
    validate_pwl_repeat_from(line_num, repeat_from)?;
    validate_pwl_repeat_before_last(line_num, repeat_from, points.last().map(|(time, _)| *time))?;

    Ok(SourceSpec::Pwl {
        points,
        delay,
        repeat_from,
    })
}

/// LTspice's `WAVEFILE="file.wav" [CHAN=n]`: the source plays the WAV file's
/// channel `n`, counted from 0, a sample every 1/rate from t = 0 and the line
/// between samples, and holds the last sample once the file ends.
fn parse_wavefile_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    if !stream.consume(&TokenKind::Equals) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "WAVEFILE needs '=' and the name of the WAV file it plays".to_string(),
        });
    }
    let path = parse_wavefile_dependency(stream, line_num)?.path;
    let mut wav_channel = 0;
    skip_commas(stream);
    if let TokenKind::Ident(key) = &stream.peek().kind
        && key.eq_ignore_ascii_case("CHAN")
        && matches!(stream.peek_n(1).kind, TokenKind::Equals)
    {
        stream.advance();
        stream.advance();
        let channel = source_optional_value(stream, line_num, params, "WAVEFILE", "CHAN", false)?
            .ok_or_else(|| ParseError::Syntax {
            line: line_num,
            message: "WAVEFILE's CHAN= needs the number of the channel it plays".to_string(),
        })?;
        wav_channel = (channel.fract() == 0.0 && (0.0..65535.0).contains(&channel))
            .then_some(channel as u16)
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: format!(
                    "WAVEFILE's CHAN={channel} names no channel; a WAV file's channels are \
                     numbered from 0 to 65534"
                ),
            })?;
    }
    Ok(SourceSpec::PwlFile {
        path,
        time_scale: 1.0,
        value_scale: 1.0,
        time_offset: 0.0,
        value_offset: 0.0,
        delay: 0.0,
        repeat_from: None,
        wav_channel: Some(wav_channel),
        data_rule: crate::netlist::PwlDataRule::Native,
    })
}

/// The file a `WAVEFILE=` source plays: a quoted name, or a bare one up to the
/// first space.
fn parse_wavefile_dependency(
    stream: &mut TokenStream,
    line_num: usize,
) -> Result<SourceFileDependency, ParseError> {
    let mut span = stream.peek().span.start..stream.peek().span.end;
    if let Some(path) = super::command_parsers::quoted_path_lexeme(stream) {
        return Ok(SourceFileDependency { path, span });
    }
    let mut path = String::new();
    while !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof)
        && (path.is_empty() || stream.peek().span.start == span.end)
    {
        if matches!(stream.peek().kind, TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: "a WAVEFILE name cannot contain '='; quote the file name".to_string(),
            });
        }
        path.push_str(&stream.peek().lexeme);
        span.end = stream.advance().span.end;
    }
    if path.is_empty() {
        Err(ParseError::MissingParameter(format!(
            "WAVEFILE file name at line {line_num}"
        )))
    } else {
        Ok(SourceFileDependency { path, span })
    }
}

fn parse_pwl_file_path(
    stream: &mut TokenStream,
    line_num: usize,
    has_paren: bool,
) -> Result<String, ParseError> {
    parse_pwl_file_dependency(stream, line_num, has_paren).map(|file| file.path)
}

fn parse_pwl_file_dependency(
    stream: &mut TokenStream,
    line_num: usize,
    has_paren: bool,
) -> Result<SourceFileDependency, ParseError> {
    let mut span = stream.peek().span.start..stream.peek().span.end;
    if let Some(path) = super::command_parsers::quoted_path_lexeme(stream) {
        return Ok(SourceFileDependency { path, span });
    }

    let mut path = String::new();
    while !source_args_end(stream, has_paren) && !matches!(stream.peek().kind, TokenKind::Comma) {
        if pwl_file_option_assignment_ahead(stream) {
            break;
        }
        match &stream.peek().kind {
            TokenKind::StringLit(_) | TokenKind::Expression(_) => break,
            TokenKind::Equals => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "PWL FILE path cannot contain '='; quote the filename if needed"
                        .to_string(),
                });
            }
            _ => {
                path.push_str(&stream.peek().lexeme);
                span.end = stream.advance().span.end;
            }
        }
    }

    if path.is_empty() {
        Err(ParseError::MissingParameter(format!(
            "PWL filename at line {}",
            line_num
        )))
    } else {
        Ok(SourceFileDependency { path, span })
    }
}

fn pwl_file_option_assignment_ahead(stream: &TokenStream) -> bool {
    let TokenKind::Ident(key) = &stream.peek().kind else {
        return false;
    };
    matches!(stream.peek_n(1).kind, TokenKind::Equals) && is_pwl_file_option_key(key)
}

fn is_pwl_file_option_key(key: &str) -> bool {
    let key = key.to_ascii_uppercase();
    is_pwl_file_time_scale_key(&key)
        || is_pwl_file_value_scale_key(&key)
        || is_pwl_file_time_offset_key(&key)
        || is_pwl_file_value_offset_key(&key)
        || is_pwl_file_delay_key(&key)
        || matches!(key.as_str(), "R" | "REPEAT")
}

fn is_pwl_file_time_scale_key(key: &str) -> bool {
    matches!(key, "TSCALE" | "TIMESCALE")
}

fn is_pwl_file_value_scale_key(key: &str) -> bool {
    matches!(key, "VSCALE" | "VALUESCALE" | "SCALE")
}

fn is_pwl_file_time_offset_key(key: &str) -> bool {
    matches!(key, "TOFFSET" | "TIMEOFFSET")
}

fn is_pwl_file_value_offset_key(key: &str) -> bool {
    matches!(key, "VOFFSET" | "VALUEOFFSET" | "DC")
}

fn is_pwl_file_delay_key(key: &str) -> bool {
    matches!(key, "TD" | "DELAY")
}

fn parse_pat_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    let has_paren = stream.consume(&TokenKind::LParen);

    let vhi = source_value_or_default(stream, line_num, params, "PAT", "VHI", has_paren, 0.0)?;
    let vlo = source_value_or_default(stream, line_num, params, "PAT", "VLO", has_paren, 0.0)?;
    let delay = source_value_or_default(stream, line_num, params, "PAT", "TD", has_paren, 0.0)?;
    let rise = source_value_or_default(stream, line_num, params, "PAT", "TR", has_paren, 0.0)?;
    let fall = source_value_or_default(stream, line_num, params, "PAT", "TF", has_paren, 0.0)?;
    let sample =
        source_value_or_default(stream, line_num, params, "PAT", "TSAMPLE", has_paren, 0.0)?;
    let data = parse_pat_data(stream, line_num)?;
    let mut repeat_count = 0;

    parse_pat_options(stream, line_num, params, has_paren, &mut repeat_count)?;
    close_source_args(stream, line_num, "PAT", has_paren)?;
    parse_pat_options(stream, line_num, params, false, &mut repeat_count)?;

    validate_pat_spec(
        line_num,
        vhi,
        vlo,
        PatTiming {
            delay,
            rise,
            fall,
            sample,
        },
        &data,
    )?;

    Ok(SourceSpec::Pat {
        vhi,
        vlo,
        delay,
        rise,
        fall,
        sample,
        data,
        repeat_count,
    })
}

fn parse_pat_data(stream: &mut TokenStream, line_num: usize) -> Result<String, ParseError> {
    skip_commas(stream);
    match &stream.peek().kind {
        TokenKind::Ident(data) | TokenKind::StringLit(data) => {
            let data = data.to_ascii_uppercase();
            stream.advance();
            Ok(data)
        }
        other => Err(ParseError::Syntax {
            line: line_num,
            message: format!("PAT DATA expected bit string, found {other}"),
        }),
    }
}

fn parse_pat_options(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    has_paren: bool,
    repeat_count: &mut i32,
) -> Result<(), ParseError> {
    loop {
        skip_commas(stream);
        if source_args_end(stream, has_paren) {
            break;
        }

        let TokenKind::Ident(key) = &stream.peek().kind else {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Unsupported PAT option token '{}'", stream.peek().kind),
            });
        };
        let key = key.clone();
        let key_upper = key.to_ascii_uppercase();
        stream.advance();

        if !stream.consume(&TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("PAT option '{key}' requires '='"),
            });
        }

        let value = source_optional_value(stream, line_num, params, "PAT", &key_upper, has_paren)?
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: format!("PAT option '{key}' requires a value"),
            })?;

        match key_upper.as_str() {
            "R" | "REPEAT" => *repeat_count = parse_pat_repeat_count(line_num, value)?,
            "RB" => {
                if value >= 1.0 && (value - 1.0).abs() > Value::EPSILON {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: "Only PAT RB=1 is supported by Xyce".to_string(),
                    });
                }
            }
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Unsupported PAT option '{key}'"),
                });
            }
        }
    }
    Ok(())
}

fn parse_pat_repeat_count(line_num: usize, value: Value) -> Result<i32, ParseError> {
    if !value.is_finite() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("PAT R must be finite, got {value}"),
        });
    }
    let rounded = value.round();
    let tolerance = Value::EPSILON * value.abs().max(1.0);
    if (value - rounded).abs() > tolerance
        || rounded < i32::MIN as Value
        || rounded > i32::MAX as Value
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "PAT R must be an integer repeat count".to_string(),
        });
    }
    let repeat_count = rounded as i32;
    Ok(if repeat_count < -1 { 0 } else { repeat_count })
}

/// The timing of a `PAT` source: when the pattern starts, its edge times, and
/// the bit interval.
#[derive(Clone, Copy)]
struct PatTiming {
    delay: Value,
    rise: Value,
    fall: Value,
    sample: Value,
}

fn validate_pat_spec(
    line_num: usize,
    vhi: Value,
    vlo: Value,
    timing: PatTiming,
    data: &str,
) -> Result<(), ParseError> {
    let PatTiming {
        delay,
        rise,
        fall,
        sample,
    } = timing;
    for (name, value) in [
        ("VHI", vhi),
        ("VLO", vlo),
        ("TD", delay),
        ("TR", rise),
        ("TF", fall),
        ("TSAMPLE", sample),
    ] {
        if !value.is_finite() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("PAT {name} must be finite, got {value}"),
            });
        }
    }
    if rise <= 0.0 || fall <= 0.0 || sample <= 0.0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "PAT TR, TF, and TSAMPLE must be positive".to_string(),
        });
    }
    let mut chars = data.chars();
    if chars.next() != Some('B') || data.len() < 2 || !chars.all(|ch| matches!(ch, '0' | '1')) {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "PAT DATA must be a B-prefixed bit string".to_string(),
        });
    }
    Ok(())
}

/// Refuse a source function that leaves out a value its dialect requires.
///
/// Positional source arguments end at the first omitted one, so `leading`
/// is how many of the function's leading values the card wrote. ngspice
/// refuses PULSE, SIN, EXP, SFFM, AM and PWL with fewer than two values
/// (`vsrcpar.c`, `isrcpar.c`: `numValue < 2` is `E_BADPARM`); Xyce asks for
/// V0, VA and FREQ on SIN, V1 and V2 on EXP, V1 on PULSE and V0 and VA on
/// SFFM (`N_DEV_SourceData.C`). Filling the gap with defaults would run a
/// waveform the deck never described.
fn require_leading_source_values(
    line_num: usize,
    source_name: &str,
    names: &[&str],
    leading: usize,
) -> Result<(), ParseError> {
    if leading >= names.len() {
        return Ok(());
    }
    let required = match names {
        [only] => (*only).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        [] => return Ok(()),
    };
    let written = match leading {
        0 => "no values".to_string(),
        1 => "only one value".to_string(),
        count => format!("only {count} values"),
    };
    Err(ParseError::Syntax {
        line: line_num,
        message: format!("{source_name} requires {required}, but the card gives {written}"),
    })
}

/// How many of `values` the card wrote before the first omitted one.
fn leading_source_values(values: &[Option<Value>]) -> usize {
    values.iter().take_while(|value| value.is_some()).count()
}

fn xyce_source_dialect(params: &SourceParseContext<'_>) -> bool {
    params.expression_dialect() == crate::config::ExpressionDialect::Xyce
}

fn source_value_or_default(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    source_name: &str,
    arg_name: &str,
    has_paren: bool,
    default: Value,
) -> Result<Value, ParseError> {
    Ok(
        source_optional_value(stream, line_num, params, source_name, arg_name, has_paren)?
            .unwrap_or(default),
    )
}

fn source_optional_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    source_name: &str,
    arg_name: &str,
    has_paren: bool,
) -> Result<Option<Value>, ParseError> {
    skip_commas(stream);
    if source_numeric_args_end(stream, has_paren) {
        return Ok(None);
    }

    let found = stream.peek().kind.to_string();
    let value = expect_value(stream, line_num, params).map_err(|err| ParseError::Syntax {
        line: line_num,
        message: format!(
            "{} {} expected numeric value, found {} ({})",
            source_name, arg_name, found, err
        ),
    })?;
    if !value.is_finite() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("{} {} must be finite, got {}", source_name, arg_name, value),
        });
    }
    Ok(Some(value))
}

fn expect_source_field_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    source_name: &str,
    arg_name: &str,
) -> Result<Value, ParseError> {
    let slot = match (source_name, arg_name) {
        ("DC", "value") => Some(0),
        ("AC", "magnitude") => Some(1),
        ("AC", "phase") => Some(2),
        _ => None,
    };
    if let (Some(directions), Some(slot)) = (params.direction, slot) {
        let mut direction = 0.0.into();
        let value = super::expect_value_with_direction(
            stream,
            line_num,
            params.params,
            Some(&mut direction),
        )?;
        directions.borrow_mut()[slot] = if slot == 2 {
            direction * (std::f64::consts::PI / 180.0)
        } else {
            direction
        };
        Ok(value)
    } else {
        expect_value(stream, line_num, params)
    }
}

/// Read a DC level. QSPICE and LTspice take one written as unbraced
/// arithmetic, `DC 1+2` or `DC U(-prb)`, as one expression; a source keyword
/// after it, such as `AC`, ends it.
fn expect_dc_level(
    stream: &mut TokenStream,
    line_num: usize,
    context: &SourceParseContext<'_>,
) -> Result<Value, ParseError> {
    let Some(count) = unbraced_arithmetic_extent(stream, context.params, is_source_level_keyword)
    else {
        return expect_finite_source_value(stream, line_num, context, "DC", "value");
    };
    let span = stream.peek().span.start..stream.peek_n(count - 1).span.end;
    let expression = take_tokens_as_expression(stream, count);
    let mut direction = Ok(Derivative::from(0.0));
    let value = stream
        .evaluate_value_capturing_direction(
            &expression,
            context.params,
            context.direction.map(|_| &mut direction),
        )
        .map_err(|error| ParseError::InvalidValue(format!("DC level '{expression}': {error}")))?;
    if let Some(directions) = context.direction {
        directions.borrow_mut()[0] =
            direction.map_err(|error| ParseError::InvalidValue(error.to_string()))?;
    }
    if !value.is_finite() {
        return Err(non_finite_source_value_error(
            line_num, "DC", "value", value,
        ));
    }
    if let Some(mapping) = &context.mapping {
        let mapped = (mapping.map)(&expression, value, mapping.abort).map_err(|error| {
            *mapping.error.borrow_mut() = Some(error);
            ParseError::InvalidValue("source value mapping failed".into())
        })?;
        mapping
            .replacements
            .borrow_mut()
            .push((span, format!("{{{mapped}}}")));
    }
    Ok(value)
}

fn expect_finite_source_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    source_name: &str,
    arg_name: &str,
) -> Result<Value, ParseError> {
    let value = expect_source_field_value(stream, line_num, params, source_name, arg_name)?;
    if !value.is_finite() {
        return Err(non_finite_source_value_error(
            line_num,
            source_name,
            arg_name,
            value,
        ));
    }
    Ok(value)
}

fn non_finite_source_value_error(
    line_num: usize,
    source_name: &str,
    arg_name: &str,
    value: Value,
) -> ParseError {
    ParseError::Syntax {
        line: line_num,
        message: format!("{source_name} {arg_name} must be finite, got {value}"),
    }
}

fn validate_pwl_file_scaling(
    line_num: usize,
    time_scale: Value,
    value_scale: Value,
    time_offset: Value,
    value_offset: Value,
) -> Result<(), ParseError> {
    if !time_scale.is_finite() || time_scale <= 0.0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "PWL FILE TSCALE must be finite and positive".to_string(),
        });
    }
    for (name, value) in [
        ("VSCALE", value_scale),
        ("TOFFSET", time_offset),
        ("VOFFSET", value_offset),
    ] {
        if !value.is_finite() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("PWL FILE {name} must be finite"),
            });
        }
    }
    Ok(())
}

fn parse_pwl_timing_options(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<(Value, Option<Value>), ParseError> {
    let mut delay = 0.0;
    let mut repeat_from = None;
    loop {
        skip_commas(stream);
        if source_numeric_args_end(stream, false) {
            break;
        }
        let TokenKind::Ident(key) = &stream.peek().kind else {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("Unsupported PWL option token '{}'", stream.peek().kind),
            });
        };
        let key = key.clone();
        let key_upper = key.to_uppercase();
        stream.advance();
        if !stream.consume(&TokenKind::Equals) {
            return Err(ParseError::Syntax {
                line: line_num,
                message: format!("PWL option '{key}' requires '='"),
            });
        }
        let value = source_optional_value(stream, line_num, params, "PWL", &key_upper, false)?
            .ok_or_else(|| ParseError::Syntax {
                line: line_num,
                message: format!("PWL option '{key}' requires a value"),
            })?;
        match key_upper.as_str() {
            "TD" | "DELAY" => delay = value,
            "R" | "REPEAT" => repeat_from = Some(value),
            _ => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!("Unsupported PWL option '{key}'"),
                });
            }
        }
    }
    validate_pwl_delay(line_num, delay, "PWL")?;
    Ok((delay, repeat_from))
}

fn validate_pwl_delay(
    line_num: usize,
    delay: Value,
    source_name: &'static str,
) -> Result<(), ParseError> {
    if !delay.is_finite() || delay < 0.0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("{source_name} TD must be finite and non-negative"),
        });
    }
    Ok(())
}

fn validate_pwl_repeat_from(line_num: usize, repeat_from: Option<Value>) -> Result<(), ParseError> {
    if let Some(value) = repeat_from
        && (!value.is_finite() || value < 0.0)
    {
        return Err(ParseError::Syntax {
            line: line_num,
            message: PWL_REPEAT_VALUE_ERROR.to_string(),
        });
    }
    Ok(())
}

fn pwl_timing_option_ahead(stream: &TokenStream) -> bool {
    let TokenKind::Ident(key) = &stream.peek().kind else {
        return false;
    };
    matches!(
        key.to_ascii_uppercase().as_str(),
        "TD" | "DELAY" | "R" | "REPEAT"
    ) && matches!(stream.peek_n(1).kind, TokenKind::Equals)
}

fn validate_pwl_repeat_before_last(
    line_num: usize,
    repeat_from: Option<Value>,
    last_time: Option<Value>,
) -> Result<(), ParseError> {
    let (Some(repeat_from), Some(last_time)) = (repeat_from, last_time) else {
        return Ok(());
    };
    if repeat_from >= last_time {
        return Err(ParseError::Syntax {
            line: line_num,
            message: PWL_REPEAT_VALUE_ERROR.to_string(),
        });
    }
    Ok(())
}

fn close_source_args(
    stream: &mut TokenStream,
    line_num: usize,
    source_name: &str,
    has_paren: bool,
) -> Result<(), ParseError> {
    skip_commas(stream);
    if !has_paren {
        return Ok(());
    }
    if stream.consume(&TokenKind::RParen) {
        return Ok(());
    }
    Err(ParseError::Syntax {
        line: line_num,
        message: format!("{} expected ')' before {}", source_name, stream.peek().kind),
    })
}

fn source_args_end(stream: &TokenStream, has_paren: bool) -> bool {
    match &stream.peek().kind {
        TokenKind::RParen | TokenKind::Newline | TokenKind::Eof => true,
        TokenKind::Ident(keyword)
            if !has_paren
                && (keyword.eq_ignore_ascii_case("AC")
                    || keyword.eq_ignore_ascii_case("DISTOF1")
                    || keyword.eq_ignore_ascii_case("DISTOF2")
                    || is_source_port_annotation_keyword(keyword)
                    || source_multiplier_assignment(stream)) =>
        {
            true
        }
        TokenKind::Ident(keyword) if !has_paren && keyword.eq_ignore_ascii_case("DC") => {
            !matches!(stream.peek_n(1).kind, TokenKind::Equals)
        }
        _ => false,
    }
}

fn source_numeric_args_end(stream: &TokenStream, has_paren: bool) -> bool {
    match &stream.peek().kind {
        TokenKind::RParen | TokenKind::Newline | TokenKind::Eof => true,
        TokenKind::Ident(keyword)
            if !has_paren
                && (keyword.eq_ignore_ascii_case("AC")
                    || keyword.eq_ignore_ascii_case("DC")
                    || keyword.eq_ignore_ascii_case("DISTOF1")
                    || keyword.eq_ignore_ascii_case("DISTOF2")
                    || is_source_port_annotation_keyword(keyword)
                    || source_multiplier_assignment(stream)) =>
        {
            true
        }
        _ => false,
    }
}

/// Parse EXP(V1 V2 TD1 TAU1 TD2 TAU2 [PERIOD ...]); omitted timing parameters stay NaN
/// so the transient runtime can resolve ngspice's tstep-based defaults
/// (TD1/TAU1/TAU2 default to TSTEP, TD2 to TD1+TSTEP).
fn parse_exp_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    let has_paren = stream.consume(&TokenKind::LParen);

    let v1 = source_optional_value(stream, line_num, params, "EXP", "V1", has_paren)?;
    let v2 = source_optional_value(stream, line_num, params, "EXP", "V2", has_paren)?;
    require_leading_source_values(
        line_num,
        "EXP",
        &["V1", "V2"],
        leading_source_values(&[v1, v2]),
    )?;
    let (v1, v2) = (v1.unwrap_or(0.0), v2.unwrap_or(1.0));
    let td1 = source_optional_value(stream, line_num, params, "EXP", "TD1", has_paren)?
        .unwrap_or(Value::NAN);
    let tau1 = source_optional_value(stream, line_num, params, "EXP", "TAU1", has_paren)?
        .unwrap_or(Value::NAN);
    let td2 = source_optional_value(stream, line_num, params, "EXP", "TD2", has_paren)?
        .unwrap_or(Value::NAN);
    let tau2 = source_optional_value(stream, line_num, params, "EXP", "TAU2", has_paren)?
        .unwrap_or(Value::NAN);
    if let Some(period) =
        source_optional_value(stream, line_num, params, "EXP", "PERIOD", has_paren)?
    {
        use crate::netlist::ExpTrainDialect;
        let count = source_optional_value(stream, line_num, params, "EXP", "N", has_paren)?;
        let burst = source_optional_value(stream, line_num, params, "EXP", "BURST", has_paren)?;
        let dialect = params.exp_train_dialect();
        // LTspice truncates. A negative integer repeats indefinitely only
        // without a burst. QSPICE rounds halves away from zero and plays
        // one pulse per train for a negative integer.
        let pulses = match (dialect, count) {
            (_, None) => None,
            (_, Some(n)) if !n.is_finite() || n >= u64::MAX as Value => {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "EXP: N must fit a finite 64-bit pulse count".to_owned(),
                });
            }
            (ExpTrainDialect::Ltspice, Some(n)) if n <= -1.0 && burst.is_none() => None,
            (ExpTrainDialect::Ltspice, Some(n)) => Some(n.max(0.0) as u64),
            (ExpTrainDialect::Qspice, Some(n)) => {
                let n = n.round();
                Some(if n < 0.0 { 1 } else { n as u64 })
            }
        };
        // Both simulators read past these and do nothing with what they find.
        while source_optional_value(stream, line_num, params, "EXP", "extra", has_paren)?.is_some()
        {
        }
        close_source_args(stream, line_num, "EXP", has_paren)?;
        return crate::netlist::ExpTrain::new(
            dialect,
            [v1, v2],
            [td1, tau1, td2, tau2, period],
            pulses,
            burst,
        )
        .map(|mut train| {
            train.advanced_dc = matches!(
                params.source_profile,
                Some(SourceSimulator::Ltspice | SourceSimulator::Qspice)
            ) && (td1 < 0.0
                || (dialect == ExpTrainDialect::Qspice && td1 == 0.0 && td2 < 0.0));
            SourceSpec::ExpTrain(train)
        })
        .map_err(|message| ParseError::Syntax {
            line: line_num,
            message,
        });
    }

    close_source_args(stream, line_num, "EXP", has_paren)?;

    use crate::netlist::{ExpTimingRule, SourceSimulator};
    let timing_rule = match params.source_profile {
        Some(SourceSimulator::Qspice) => {
            if td1.is_nan() || tau1.is_nan() {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: "QSPICE EXP requires at least four values: V1 V2 TD1 TAU1".to_owned(),
                });
            }
            ExpTimingRule::Qspice
        }
        Some(SourceSimulator::Ltspice) => ExpTimingRule::Ltspice,
        _ => ExpTimingRule::Dialect,
    };
    Ok(SourceSpec::Exp {
        v1,
        v2,
        td1,
        tau1,
        td2,
        tau2,
        timing_rule,
    })
}

/// The independent-source instance parameter `M`: ngspice's current-source
/// parallel multiplier, accepted and ignored by Xyce's source reader.
fn is_source_multiplier_parameter(keyword: &str) -> bool {
    keyword.eq_ignore_ascii_case("M")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pat_repeat_counts_survive_current_source_load_detection() {
        use crate::netlist::{ElectronicLoadMode, ElementKind, Netlist};

        let parse = |tail: &str| Netlist::parse(&format!("pattern\nI1 p 0 {tail}\n.end\n"));
        for (tail, count) in [
            ("PAT(1 0 0 1n 1n 10n b10) R=-1", -1),
            ("pat(1 0 0 1n 1n 10n b10) r=3", 3),
            ("PAT(1 0 0 1n 1n 10n b10 R=2)", 2),
            ("PAT(1 0 0 1n 1n 10n b10) REPEAT=4 RB=1", 4),
            ("PAT 1 0 0 1n 1n 10n b10 R=-1", -1),
        ] {
            let deck = parse(tail).unwrap_or_else(|error| panic!("{tail}: {error}"));
            assert_eq!(deck.elements.len(), 1, "{tail}");
            assert!(
                matches!(
                    deck.elements.first().map(|element| &element.kind),
                    Some(ElementKind::CurrentSource(SourceSpec::Pat { repeat_count, .. }))
                        if *repeat_count == count
                ),
                "{tail}"
            );
        }
        for (tail, diagnostic) in [
            ("PAT(1 0 0 1n 1n 10n b10) R=1.5", "PAT R must be an integer"),
            ("R=-1", "'R' must be positive"),
            ("DC 1 R=2", "a resistive load takes only 'R='"),
        ] {
            let error = parse(tail).unwrap_err().to_string();
            assert!(error.contains(diagnostic), "{tail}: {error}");
        }
        let deck = Netlist::parse("load\n.param pat=10\nI1 p 0 R=pat\n.end\n").unwrap();
        assert!(deck.elements.iter().any(|element| matches!(
            element.kind,
            ElementKind::ElectronicLoad {
                mode: ElectronicLoadMode::ConstantResistance,
                ..
            }
        )));
    }

    /// A quoted `PWL FILE=` path is the path that was written, backslashes and
    /// all. Reading it as an escaped string literal turned every Windows path
    /// into one that does not exist — `C:\meas\step.csv` came back as
    /// `C:measstep.csv` — so a file-backed source could not run from an
    /// absolute path at all. `.INITCOND FILE` states the same contract.
    #[test]
    fn a_quoted_pwl_file_path_retains_drive_and_unc_backslashes() {
        for path in [
            r"C:\meas\step.csv",
            r"\\server\share\meas\step.csv",
            r"C:\new folder\tab\step.csv",
            "relative/meas/step.csv",
        ] {
            let spec = parse_source_spec_text(
                &format!("PWL(FILE=\"{path}\" TD=1u)"),
                0,
                &ParamContext::new(),
            )
            .unwrap_or_else(|error| panic!("{path}: {error}"));
            let SourceSpec::PwlFile {
                path: parsed,
                delay,
                ..
            } = spec
            else {
                panic!("{path}: not a file-backed PWL")
            };
            assert_eq!(parsed, path);
            assert!((delay - 1e-6).abs() < f64::EPSILON, "{path}");
        }
    }

    #[test]
    fn source_mapping_preserves_abort_and_semantic_errors_in_optional_fields() {
        for cancelled in [true, false] {
            let scope = ParamContext::new();
            let calls = std::cell::Cell::new(0);
            let result = map_source_spec_values(
                "SIN(0 1 1 2) AC 1",
                &scope,
                &NoAbort,
                &|expression, value, _| {
                    calls.set(calls.get() + 1);
                    if expression == "2" {
                        Err(if cancelled {
                            ParseWithAbortError::Aborted
                        } else {
                            ParseError::InvalidValue("mapper diagnostic".into()).into()
                        })
                    } else {
                        Ok(value.to_string())
                    }
                },
            );
            assert_eq!(calls.get(), 4, "a failed mapper must not run again");
            match result {
                Err(ParseWithAbortError::Aborted) if cancelled => {}
                Err(ParseWithAbortError::Parse(ParseError::InvalidValue(message)))
                    if !cancelled =>
                {
                    assert_eq!(message, "mapper diagnostic")
                }
                other => panic!("unexpected source mapping result: {other:?}"),
            }
        }
    }

    #[test]
    fn source_value_mapping_preserves_grammar_scope_and_random_draws() {
        let mut scope = ParamContext::new();
        for (name, value) in [
            ("rv", 100.0),
            ("local", 50.0),
            ("pwl", 2.0),
            ("file", 1.0),
            ("b10", 42.0),
        ] {
            scope.set(name, value);
        }
        let preserved = ["RV".to_owned()].into_iter().collect();
        let prepare = |expression: &str, _: Value, abort: &dyn AbortSignal| {
            crate::netlist::expr::prepare_behavioral_expression_preserving_parameters_with_abort(
                expression, &scope, &preserved, abort,
            )
            .map_err(|error| match error {
                crate::netlist::expr::BehavioralPreparationError::Aborted => {
                    ParseWithAbortError::Aborted
                }
                crate::netlist::expr::BehavioralPreparationError::Semantic(error) => {
                    ParseError::InvalidValue(error).into()
                }
            })
        };
        let file = map_source_spec_values(
            "DC -{rv+local} AC {pwl} file PWL(FILE=\"rv-µ.csv\" VSCALE={rv/local})",
            &scope,
            &NoAbort,
            &prepare,
        )
        .unwrap();
        let pattern = map_source_spec_values(
            "PAT({rv+local} 0 0 1n 1n 1u b10 RB=file) DISTOF1 rv file PORTNUM file Z0 local",
            &scope,
            &NoAbort,
            &prepare,
        )
        .unwrap();
        let mut sampled = ParamContext::new();
        sampled.set("rv", 120.0);
        sampled.set("local", 999.0);
        let SourceSpec::DcAcTransient {
            dc_value,
            ac_magnitude,
            ac_phase,
            transient,
        } = parse_source_spec_text(&file, 0, &sampled).unwrap()
        else {
            panic!("DC/AC/PWL retained")
        };
        assert_eq!(dc_value, -170.0);
        assert_eq!(ac_magnitude, 2.0);
        assert_eq!(ac_phase, 1.0_f64.to_radians());
        let SourceSpec::PwlFile {
            path, value_scale, ..
        } = *transient
        else {
            panic!("file retained")
        };
        assert_eq!(path, "rv-µ.csv");
        assert_eq!(value_scale, 2.4);
        let SourceSpec::RfPort { inner, port } =
            parse_source_spec_text(&pattern, 0, &sampled).unwrap()
        else {
            panic!("port retained")
        };
        assert_eq!(port.z0, 50.0);
        let SourceSpec::Distortion { inner, f1, .. } = *inner else {
            panic!("distortion retained")
        };
        assert_eq!(f1.unwrap().magnitude, 120.0);
        let SourceSpec::Pat { vhi, data, .. } = *inner else {
            panic!("pattern retained")
        };
        assert_eq!(vhi, 170.0);
        assert_eq!(data, "B10");

        scope.set_random_seed(41);
        let expected_stream = scope.isolated_random_clone();
        let expected_noise = eval_expression("agauss(0,1,1)", &expected_stream).unwrap();
        let mapped = map_source_spec_values(
            "DC {agauss(0,1,1)} AC rv",
            &scope,
            &NoAbort,
            &|expression, value, _| {
                Ok(if expression.eq_ignore_ascii_case("rv") {
                    expression.to_owned()
                } else {
                    value.to_string()
                })
            },
        )
        .unwrap();
        assert_eq!(
            scope.random().next_uniform(),
            expected_stream.random().next_uniform()
        );
        let SourceSpec::DcAc {
            dc_value,
            ac_magnitude,
            ..
        } = parse_source_spec_text(&mapped, 0, &sampled).unwrap()
        else {
            panic!("random DC retained")
        };
        assert_eq!(dc_value, expected_noise);
        assert_eq!(ac_magnitude, 120.0);
    }

    #[test]
    fn source_file_dependencies_do_not_evaluate_deferred_values() {
        for (raw, expected) in [
            ("PWL FILE \"wave.csv\"", Some("wave.csv")),
            (
                "DC {unbound + agauss(0,1,1)} AC {magnitude} {phase} PWL(FILE=\"wave.csv\" TD={delay})",
                Some("wave.csv"),
            ),
            ("DC=pwl PWL FILE \"wave.csv\"", Some("wave.csv")),
            (
                "DISTOF1 magnitude angle PORTNUM port_index PWL FILE \"wave;file.csv\"",
                Some("wave;file.csv"),
            ),
            ("PWL 0 0 pwl file", None),
            ("PWL(0 file pwl file)", None),
            ("DC=file PWL(0 0 1 {file})", None),
            ("SIN 0 file pwl file", None),
            ("TRRANDOM 1 rate 0 pwl file", None),
            ("{function(pwl,file)}", None),
        ] {
            for kind in [
                ElementKind::VoltageSourceDeferred(raw.to_owned()),
                ElementKind::CurrentSourceDeferred(raw.to_owned()),
            ] {
                assert_eq!(
                    independent_source_file_dependency(&kind)
                        .unwrap_or_else(|error| panic!("{raw}: {error}"))
                        .as_deref(),
                    expected,
                    "{raw}"
                );
            }
        }
    }

    #[test]
    fn source_file_inspection_agrees_with_resolved_waveform_grammar() {
        let mut params = ParamContext::new();
        params.set("file", 1.0);
        params.set("pwl", 2.0);
        for raw in [
            "PWL FILE \"wave.csv\"",
            "PWL FILE \"wave.csv\" AC 1",
            "AC 1 PWL FILE \"wave.csv\" DISTOF1 1 PORTNUM 1",
            "AC 1 M=2 PWL FILE \"wave.csv\"",
            "AC M={2} PWL FILE \"wave.csv\"",
            "DISTOF1 1 M=2 PWL FILE \"wave.csv\"",
            "DISTOF2 M=2 PWL FILE \"wave.csv\"",
            "DC=pwl PWL(FILE=\"wave.csv\")",
            "DC 1 AC 1 PWL FILE \"wave.csv\" DISTOF1 1 PORTNUM 1",
            "PWL 0 0 pwl file",
            "SIN 0 file pwl file",
            "TRRANDOM 1 1 0 pwl file",
            "DC TRRANDOM(1 1 0 2 1)",
            "DC {file} PWL(0 0 1 {pwl})",
        ] {
            let spec = parse_source_spec_text(raw, 0, &params)
                .unwrap_or_else(|error| panic!("{raw}: {error}"));
            let resolved = ElementKind::VoltageSource(spec);
            let deferred = ElementKind::VoltageSourceDeferred(raw.to_owned());
            assert_eq!(
                independent_source_file_dependency(&deferred).unwrap(),
                independent_source_file_dependency(&resolved).unwrap(),
                "{raw}"
            );
        }
    }

    #[test]
    fn inline_pwl_uses_the_card_profile_after_expression_and_relative_time_resolution() {
        use crate::netlist::SourceSimulator;

        let mut params = ParamContext::new();
        params.set("x", 2.0);
        for raw in [
            "PWL(-1 1 0 2)",
            "PWL(0 1 0 2 1 3)",
            "PWL(0 1 1 3 +0 7 2 9)",
            "PWL(0 1 2 2 {x} 3)",
            "PWL(0 1 2 2 1 3)",
        ] {
            params.source_profile = None;
            assert!(parse_source_spec_text(raw, 4, &params).is_ok(), "{raw}");
            params.source_profile = Some(SourceSimulator::Ltspice);
            let error = parse_source_spec_text(raw, 4, &params).unwrap_err();
            assert!(error.to_string().contains("LTspice inline PWL"), "{error}");
        }
        assert!(parse_source_spec_text("PWL(0 1 10f 2)", 4, &params).is_ok());

        params.source_profile = Some(SourceSimulator::Qspice);
        let raw = "PWL(0 1 {x} 10 1 4 +1 1 +2 3 4 5) TD=1 R=2";
        let SourceSpec::Pwl {
            points,
            delay,
            repeat_from,
        } = parse_source_spec_text(raw, 4, &params).unwrap()
        else {
            panic!("{raw}")
        };
        assert_eq!(points, [(0.0, 1.0), (2.0, 5.0), (4.0, 4.0)]);
        assert_eq!((delay, repeat_from), (1.0, Some(2.0)));
        let error = parse_source_spec_text("PWL(0 0 10f 1) R=0", 4, &params).unwrap_err();
        assert!(
            error.to_string().contains(PWL_REPEAT_VALUE_ERROR),
            "{error}"
        );
    }

    #[test]
    fn only_the_ltspice_profile_requires_a_pulse_rise() {
        use crate::netlist::{SourceRules, SourceSimulator};
        let mut params = ParamContext::new();
        // The legacy source marker supplies defaults without changing arity.
        params.source_rules = SourceRules::new(
            crate::config::SpiceDialect::BestAvailable,
            Some(SourceSimulator::Ltspice),
        );
        for card in ["PULSE(0 1)", "DC 0 PULSE(0 1 1n)"] {
            for profile in [None, Some(SourceSimulator::Qspice)] {
                params.source_profile = profile;
                assert!(parse_source_spec_text(card, 4, &params).is_ok());
            }
            params.source_profile = Some(SourceSimulator::Ltspice);
            let error = parse_source_spec_text(card, 4, &params).unwrap_err();
            assert!(error.to_string().contains("V1 V2 TD TR"), "{error}");
        }
        assert!(parse_source_spec_text("PULSE(0 1 1n 0)", 4, &params).is_ok());
    }

    #[test]
    fn qspice_exp_requires_the_first_delay_and_time_constant() {
        let mut params = ParamContext::new();
        for raw in ["EXP(0 1)", "EXP(0 1 2n)"] {
            params.source_profile = None;
            assert!(parse_source_spec_text(raw, 4, &params).is_ok());
            params.source_profile = Some(crate::netlist::SourceSimulator::Qspice);
            let error = parse_source_spec_text(raw, 4, &params).unwrap_err();
            assert!(error.to_string().contains("V1 V2 TD1 TAU1"), "{error}");
        }
        assert!(parse_source_spec_text("EXP(0 1 2n 1n)", 4, &params).is_ok());
    }

    #[test]
    fn a_seventh_exp_value_repeats_it() {
        let params = ParamContext::new();
        assert!(matches!(
            parse_source_spec_text("EXP(0 1 1m 1m 2m 1m)", 4, &params),
            Ok(SourceSpec::Exp { .. })
        ));
        assert!(matches!(
            parse_source_spec_text("EXP(0 1 1m 1m 2m 1m 10m)", 4, &params),
            Ok(SourceSpec::ExpTrain(_))
        ));
        let no_parentheses = parse_source_spec_text("EXP 0 1 1m 1m 2m 1m 10m 2 50m", 4, &params);
        assert!(
            matches!(no_parentheses, Ok(SourceSpec::ExpTrain(_))),
            "{no_parentheses:?}"
        );
    }

    #[test]
    fn exp_train_counts_follow_the_selected_repeat_dialect() {
        use crate::netlist::ExpTrainDialect::{Ltspice, Qspice};
        let edges = |dialect, count| {
            let mut params = ParamContext::new();
            params.set_exp_train_dialect(dialect);
            let card = format!("EXP(0 1 0 0.2 0.8 0.7 5 {count})");
            let SourceSpec::ExpTrain(train) = parse_source_spec_text(&card, 4, &params).unwrap()
            else {
                panic!("expected a train");
            };
            train.edges_until(16.0).count()
        };
        // LTspice 26.1.1 and QSPICE64 Oct 27, 2026. Each pulse here
        // has one rise and one fall within the 16 second window.
        for (count, lt, q) in [
            ("-1", 4, 1),
            ("-0.5", 1, 1),
            ("-0.49", 1, 4),
            ("0", 1, 4),
            ("0.5", 1, 1),
            ("1.5", 1, 2),
            ("2.5", 2, 3),
            ("-1 13", 1, 2),
            ("2", 2, 2),
            ("1e12", 4, 4),
        ] {
            assert_eq!(edges(Ltspice, count), 2 * lt, "{count}");
            assert_eq!(edges(Qspice, count), 2 * q, "{count}");
        }
        let error =
            parse_source_spec_text("EXP(0 1 0 0.2 0.8 0.7 5 1e30)", 4, &ParamContext::new())
                .unwrap_err();
        assert!(error.to_string().contains("64-bit pulse count"), "{error}");
    }

    #[test]
    fn a_repeat_qspice_cannot_run_names_the_reason_and_the_line() {
        let params = ParamContext::new();
        match parse_source_spec_text("EXP(0 1 1m 1m 20m 1m 10m)", 4, &params) {
            Err(ParseError::Syntax { line, message }) => {
                assert_eq!(line, 4);
                assert!(message.contains("at least TD2"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn trnoise_accepts_zero_alpha_with_flicker_disabled() {
        let source = parse_source_spec_text("TRNOISE(0.05 8p 0 1.0 0)", 1, &ParamContext::new())
            .expect("ngspice accepts NALPHA=0 with NAMP");

        assert!(matches!(
            source,
            SourceSpec::TrNoise { nalpha, namp, .. }
                if nalpha == 0.0 && namp == 1.0
        ));
    }

    #[test]
    fn disabled_flicker_does_not_require_a_sample_clock() {
        parse_source_spec_text("TRNOISE(0 0 0 1)", 1, &ParamContext::new())
            .expect("disabled noise requires no positive sample interval");
    }

    #[test]
    fn trnoise_accepts_ngspice_example_with_rts_amplitude_only() {
        let source =
            parse_source_spec_text("TRNOISE(0.05 8p 0 1.0 0.001)", 1, &ParamContext::new())
                .expect("ngspice treats an incomplete RTS group as disabled");

        assert!(matches!(
            source,
            SourceSpec::TrNoise {
                rts_amplitude,
                rts_capture,
                rts_emit,
                ..
            } if rts_amplitude == 0.001 && rts_capture == 0.0 && rts_emit == 0.0
        ));
    }

    #[test]
    fn trnoise_rejects_negative_alpha() {
        let error = parse_source_spec_text("TRNOISE(0.05 8p -0.1 1.0)", 1, &ParamContext::new())
            .expect_err("negative NALPHA remains invalid");

        assert!(error.to_string().contains("0 <= NALPHA < 2"));
    }

    #[test]
    fn pulse_accepts_xyce_redundant_argument_grouping() {
        let source = parse_source_spec_text(
            "PULSE((0 5 10n 0.1n 0.1n 15n 30n))",
            1,
            &ParamContext::new(),
        )
        .expect("Xyce-style redundant PULSE grouping parses");

        let SourceSpec::Pulse {
            v1,
            v2,
            delay,
            rise,
            fall,
            width,
            period,
            ..
        } = source
        else {
            panic!("expected PULSE source specification");
        };
        assert_eq!(v1, 0.0);
        assert_eq!(v2, 5.0);
        assert!((delay - 10e-9).abs() < 1e-20);
        assert!((rise - 0.1e-9).abs() < 1e-20);
        assert!((fall - 0.1e-9).abs() < 1e-20);
        assert!((width - 15e-9).abs() < 1e-20);
        assert!((period - 30e-9).abs() < 1e-20);
    }

    #[test]
    fn a_scoped_m_still_allows_an_independent_source_assignment() {
        let mut scope = ParamContext::new();
        scope.set("M", 3.0);
        for (raw, expected) in [
            ("M", 3.0),
            ("M m=2", 6.0),
            ("DC 1 M={M}", 3.0),
            ("M=2", 0.0),
        ] {
            let source = parse_source_spec_text(raw, 1, &scope).unwrap();
            assert!(
                matches!(source, SourceSpec::Dc(value) if value == expected),
                "{raw}"
            );
        }
        scope.set_expression_dialect(crate::config::ExpressionDialect::Xyce);
        let source = parse_source_spec_text("DC 1 M=2", 1, &scope).unwrap();
        assert!(matches!(source, SourceSpec::Dc(1.0)));
    }

    #[test]
    fn xyce_ignored_source_instance_assignment_is_accepted() {
        let mut xyce = ParamContext::new();
        xyce.set_expression_dialect(crate::config::ExpressionDialect::Xyce);
        let source = parse_source_spec_text("DC 3.361e-02A M=4.190e-07", 1, &xyce)
            .expect("Xyce source instance assignment parses");

        assert!(matches!(source, SourceSpec::Dc(value) if (value - 3.361e-2).abs() < 1e-15));

        // ngspice's current source multiplies its output by `m` (isrcload.c).
        let source = parse_source_spec_text("DC 3.361e-02A M=4.190e-07", 1, &ParamContext::new())
            .expect("ngspice source multiplier parses");
        assert!(
            matches!(source, SourceSpec::Dc(value) if (value - 3.361e-2 * 4.190e-7).abs() < 1e-22)
        );
    }

    /// A source function that leaves out a value its dialect requires is
    /// refused with the card's line, not run with invented defaults. ngspice
    /// 46 refuses `SIN()`, `SIN(0)`, `PULSE(0)`, `EXP(0)`, `SFFM(0)`,
    /// `AM(1)` and `PWL()` (vsrcpar.c: fewer than two values is
    /// E_BADPARM) and runs `SIN(0 1)`.
    #[test]
    fn source_functions_refuse_missing_required_values() {
        let ngspice = ParamContext::new();
        let mut xyce = ParamContext::new();
        xyce.set_expression_dialect(crate::config::ExpressionDialect::Xyce);
        for (text, refused_by_ngspice, refused_by_xyce) in [
            ("SIN()", true, true),
            ("SIN", true, true),
            ("SIN(0)", true, true),
            ("SIN(0 1)", false, true),
            ("SIN(0 1 1k)", false, false),
            ("DC 1 SIN()", true, true),
            ("SIN() AC 1", true, true),
            ("PULSE()", true, true),
            ("PULSE(0)", true, false),
            ("PULSE(0 1)", false, false),
            ("EXP()", true, true),
            ("EXP(0)", true, true),
            ("EXP(0 1)", false, false),
            ("SFFM()", true, true),
            ("SFFM(0)", true, true),
            ("SFFM(0 1)", false, false),
            ("AM()", true, true),
            ("AM(1)", true, true),
            ("AM(1 0)", false, false),
            ("PWL()", true, true),
            ("PWL", true, true),
            ("PWL(0 1)", false, false),
        ] {
            for (scope, refused, dialect) in [
                (&ngspice, refused_by_ngspice, "ngspice"),
                (&xyce, refused_by_xyce, "Xyce"),
            ] {
                match parse_source_spec_text(text, 7, scope) {
                    Err(ParseError::Syntax { line, message }) if refused => {
                        assert_eq!(line, 7, "{text} under {dialect}: {message}");
                        assert!(message.contains("requires"), "{text}: {message}");
                    }
                    Ok(_) if !refused => {}
                    other => panic!("{text} under {dialect}: {other:?}"),
                }
            }
        }
        let message = parse_source_spec_text("SIN(0)", 3, &ngspice)
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("SIN requires VO and VA, but the card gives only one value"),
            "{message}"
        );
    }
}
