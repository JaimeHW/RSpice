//! The linear N-port's cards.
//!
//! - HSPICE: `S1 n1 .. nN [nref] mname` with `.model mname S TSTONEFILE=f`.
//!   An `S` line is an N-port when its model card has type `S`; every other
//!   `S` line stays a switch.
//! - Xyce: `YLIN name p1 n1 .. pN nN mname` with `.model mname LIN
//!   TSTONEFILE=f`.
//! - Spectre: `s1 (p1 n1 .. pN nN) nport file=f`, which the Spectre adapter
//!   writes as the Xyce form, naming its file on the line.
//!
//! Every spelling of a parameter is kept under Spectre's name (`file`, `m`,
//! `interp`, ...), so one table serves the three forms and the model card.

use super::*;
use crate::netlist::NPortTerminals;

/// The model types whose cards describe an N-port: HSPICE's and Xyce's.
const NPORT_MODEL_TYPES: [&str; 2] = ["S", "LIN"];

/// Whether a model card of `model_type` describes an N-port.
pub(crate) fn is_nport_model_type(model_type: &str) -> bool {
    NPORT_MODEL_TYPES
        .iter()
        .any(|kind| model_type.eq_ignore_ascii_case(kind))
}

/// The name a `.model` card declares when its type is an N-port's.
pub(crate) fn nport_model_card_name(card: &str) -> Option<String> {
    let mut words = card.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case(".model") {
        return None;
    }
    let name = words.next()?;
    let model_type = words.next()?.split('(').next()?;
    is_nport_model_type(model_type).then(|| name.to_ascii_uppercase())
}

/// What one N-port parameter holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NPortParameterKind {
    /// A number, or an expression that gives one.
    Number,
    /// One word from a fixed set.
    Word(&'static [&'static str]),
    /// The Touchstone file.
    File,
}

/// The words `interp` takes; Xyce's `INTERPOLATION=1` is `linear`.
const INTERP_WORDS: &[&str] = &["linear", "spline", "rational"];
const YES_NO: &[&str] = &["yes", "no"];

/// The canonical name and kind of an N-port parameter in any of its
/// spellings, or the sentence that refuses it.
pub fn nport_parameter(name: &str) -> Result<(&'static str, NPortParameterKind), String> {
    use NPortParameterKind::{File, Number, Word};
    let lower = name.to_ascii_lowercase();
    let found = match lower.as_str() {
        "file" | "tstonefile" => ("file", File),
        "m" => ("m", Number),
        "scale" => ("scale", Number),
        "interp" | "interpolation" => ("interp", Word(INTERP_WORDS)),
        "dcextrap" => ("dcextrap", Word(&["constant", "unwrap"])),
        "hfextrap" => ("hfextrap", Word(&["constant", "linear"])),
        "passivity" => ("passivity", Word(&["check", "enforce"])),
        "pabstol" => ("pabstol", Number),
        "relerr" => ("relerr", Number),
        "abserr" => ("abserr", Number),
        "ratorder" => ("ratorder", Number),
        "acmodel" => ("acmodel", Word(&["freqdomain", "timedomain"])),
        "isnoisy" | "noise" => ("isnoisy", Word(YES_NO)),
        "noisemodel" => ("noisemodel", Word(&["internal", "external"])),
        "trise" | "dtemp" => ("trise", Number),
        "datafmt" => ("datafmt", Word(&["touchstone"])),
        "fmax" | "fdelta" | "maxn" | "imptrunc" | "impnoiselevel" | "datatrunc" | "usewindow"
        | "causality" | "gmin" => {
            return Err(format!(
                "'{name}' belongs to Spectre's convolution method, which RSpice does not use; \
                 RSpice fits a rational model to the file instead"
            ));
        }
        "com_file" | "matrixform" | "romdatfile" | "outfile" => {
            return Err(format!(
                "'{name}' is not supported; an N-port reads its data from its Touchstone file only"
            ));
        }
        matrix if matrix.starts_with("matrix") => {
            return Err(format!(
                "'{name}' is not supported; an N-port reads its data from its Touchstone file only"
            ));
        }
        "isc_fd" | "isc_td_file" => {
            return Err(format!(
                "'{name}' gives Xyce's Y-parameter data for time-domain runs, which RSpice does \
                 not read; RSpice fits a rational model to the Touchstone file instead"
            ));
        }
        "fqmodel" | "type" | "zo" | "fbase" | "precfac" | "delayhandle" | "delayfreq"
        | "intdattyp" | "highpass" | "lowpass" | "mixedmode" | "datatype" => {
            return Err(format!(
                "'{name}' is an HSPICE S-element setting RSpice does not take; remove it to \
                 use the file as it is written"
            ));
        }
        _ => {
            return Err(format!("'{name}' is not an N-port parameter"));
        }
    };
    Ok(found)
}

/// The word an N-port's word parameter takes, in lower case, or the
/// sentence refusing the value. Xyce writes `INTERPOLATION=1` for linear
/// interpolation, its only scheme.
pub fn nport_word_value(
    canonical: &str,
    authored_name: &str,
    words: &[&str],
    value: &str,
) -> Result<String, String> {
    let lower = value.trim().trim_matches('"').to_ascii_lowercase();
    if canonical == "interp" {
        if authored_name.eq_ignore_ascii_case("interpolation") {
            return match lower.as_str() {
                "1" => Ok("linear".to_owned()),
                _ => Err(format!(
                    "INTERPOLATION={value} is not supported; Xyce's linear interpolation \
                     (INTERPOLATION=1) is the one RSpice reads"
                )),
            };
        }
        if lower == "bbspice" {
            return Err(
                "interp=bbspice is not supported; use linear, spline or rational".to_owned(),
            );
        }
    }
    if canonical == "isnoisy" {
        match lower.as_str() {
            "1" | "yes" | "true" => return Ok("yes".to_owned()),
            "0" | "no" | "false" => return Ok("no".to_owned()),
            _ => {}
        }
    }
    if words.contains(&lower.as_str()) {
        return Ok(lower);
    }
    Err(format!(
        "{authored_name}={value} is not one of {}",
        or_list(words)
    ))
}

fn or_list(words: &[&str]) -> String {
    match words {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [head @ .., last] => format!("{} or {last}", head.join(", ")),
    }
}

/// Check every parameter of an N-port model card, returning the first
/// sentence that refuses one. The card's file, if it names one, is not
/// looked for here: paths resolve once the deck is read.
pub fn check_nport_model_card(model: &ModelDef) -> Result<(), String> {
    let name = super::name_without_branches(&model.name);
    let refuse = |message: String| format!(".model {name}: {message}");
    for (name, _) in &model.params {
        let (canonical, kind) = nport_parameter(name).map_err(refuse)?;
        match kind {
            NPortParameterKind::Number => {}
            NPortParameterKind::Word(words) => {
                // A word given as a number: only INTERPOLATION=1 and the
                // yes/no switch take one.
                let value = model
                    .params
                    .iter()
                    .find(|(other, _)| other == name)
                    .map(|(_, value)| format!("{value}"))
                    .unwrap_or_default();
                nport_word_value(canonical, name, words, &value).map_err(refuse)?;
            }
            NPortParameterKind::File => {
                return Err(refuse(format!("{name} names a file, not a number")));
            }
        }
    }
    for (name, value) in &model.string_params {
        let (canonical, kind) = nport_parameter(name).map_err(refuse)?;
        match kind {
            NPortParameterKind::Word(words) => {
                nport_word_value(canonical, name, words, value).map_err(refuse)?;
            }
            NPortParameterKind::File => {}
            NPortParameterKind::Number => {
                return Err(refuse(format!("{name}={value} is not a number")));
            }
        }
    }
    for (name, _) in &model.expr_params {
        let (_, kind) = nport_parameter(name).map_err(refuse)?;
        if kind != NPortParameterKind::Number {
            return Err(refuse(format!("{name} takes a word, not an expression")));
        }
    }
    Ok(())
}

/// One card split into its fields: quotes and braces keep their spaces, and
/// `name = value` written with spaces is one field.
fn card_fields(line: &str) -> Vec<String> {
    let mut raw: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote = false;
    let mut depth = 0usize;
    for character in line.chars() {
        match character {
            '"' => {
                quote = !quote;
                current.push(character);
            }
            '{' if !quote => {
                depth += 1;
                current.push(character);
            }
            '}' if !quote => {
                depth = depth.saturating_sub(1);
                current.push(character);
            }
            c if (c.is_whitespace() || c == ',' || c == '(' || c == ')')
                && !quote
                && depth == 0 =>
            {
                if !current.is_empty() {
                    raw.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }
    if !current.is_empty() {
        raw.push(current);
    }
    // Join `a = b`, `a= b` and `a =b` into `a=b`.
    let mut fields: Vec<String> = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        let field = &raw[index];
        if field == "=" && !fields.is_empty() && index + 1 < raw.len() {
            let last = fields.pop().unwrap_or_default();
            fields.push(format!("{last}={}", raw[index + 1]));
            index += 2;
            continue;
        }
        if field.ends_with('=') && !field.starts_with('"') && index + 1 < raw.len() {
            fields.push(format!("{field}{}", raw[index + 1]));
            index += 2;
            continue;
        }
        if let Some(value) = field.strip_prefix('=')
            && let Some(last) = fields.pop()
        {
            fields.push(format!("{last}={value}"));
            index += 1;
            continue;
        }
        fields.push(field.clone());
        index += 1;
    }
    fields
}

/// The `name=value` split of a field, unless it is a plain word.
fn assignment(field: &str) -> Option<(&str, &str)> {
    if field.starts_with('"') || field.starts_with('{') {
        return None;
    }
    field.split_once('=')
}

/// Instance parameters as an N-port keeps them.
#[derive(Default)]
struct InstanceParameters {
    numbers: Vec<(String, Value)>,
    deferred: Vec<(String, String)>,
    words: Vec<(String, String)>,
}

fn read_instance_parameters(
    element: &str,
    fields: &[String],
    line_num: usize,
) -> Result<InstanceParameters, ParseError> {
    let refuse = |message: String| ParseError::Syntax {
        line: line_num,
        message: format!("{element}: {message}"),
    };
    let mut out = InstanceParameters::default();
    for field in fields {
        let Some((name, value)) = assignment(field) else {
            return Err(refuse(format!(
                "'{field}' stands after the parameters; nodes and the model name come first"
            )));
        };
        let (canonical, kind) = nport_parameter(name).map_err(refuse)?;
        out.numbers.retain(|(other, _)| other != canonical);
        out.deferred.retain(|(other, _)| other != canonical);
        out.words.retain(|(other, _)| other != canonical);
        match kind {
            NPortParameterKind::File => {
                let path = value.trim_matches('"');
                if path.is_empty() {
                    return Err(refuse(format!("{name} names no file")));
                }
                out.words.push((canonical.to_owned(), path.to_owned()));
            }
            NPortParameterKind::Word(words) => {
                let word = nport_word_value(canonical, name, words, value).map_err(refuse)?;
                out.words.push((canonical.to_owned(), word));
            }
            NPortParameterKind::Number => {
                let text = value.trim();
                if let Ok(number) = crate::netlist::lexer::parse_spice_value_complete(text) {
                    out.numbers.push((canonical.to_owned(), number));
                } else {
                    let expression = text
                        .strip_prefix('{')
                        .and_then(|inner| inner.strip_suffix('}'))
                        .or_else(|| {
                            text.strip_prefix('\'')
                                .and_then(|inner| inner.strip_suffix('\''))
                        })
                        .unwrap_or(text);
                    if expression.trim().is_empty() {
                        return Err(refuse(format!("{name} has no value")));
                    }
                    out.deferred
                        .push((canonical.to_owned(), expression.trim().to_owned()));
                }
            }
        }
    }
    Ok(out)
}

/// Read an HSPICE `S` line whose model card describes an N-port.
pub(super) fn parse_s_line(
    line: &str,
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<(), ParseError> {
    stream.skip_to_eol();
    let fields = card_fields(line);
    let Some((name, rest)) = fields.split_first() else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "an N-port line needs a name".to_owned(),
        });
    };
    let positional = rest
        .iter()
        .take_while(|field| assignment(field).is_none())
        .count();
    let (bare, assignments) = rest.split_at(positional);
    let Some((model, nodes)) = bare.split_last() else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("{name}: an N-port line names its nodes and then its model"),
        });
    };
    if nodes.is_empty() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("{name}: an N-port line names its nodes before its model {model}"),
        });
    }
    let parameters = read_instance_parameters(name, assignments, line_num)?;
    push_nport(
        elements,
        name.clone(),
        Some(model.clone()),
        NPortTerminals::GroundOrShared,
        nodes,
        parameters,
    );
    Ok(())
}

/// Read Xyce's `YLIN name p1 n1 .. pN nN [mname] [params]`; the stream
/// stands after the `YLIN` keyword. Without a model card the line names its
/// file itself (`file=`), as a lowered Spectre `nport` does.
pub(super) fn parse_ylin(
    stream: &mut TokenStream,
    line_num: usize,
    elements: &mut Vec<Element>,
) -> Result<(), ParseError> {
    // The line as written: tokens the deck wrote apart stay apart, and a
    // signed value such as `pabstol=-1e-6` stays one field.
    let mut text = String::new();
    let mut last_end = None;
    while !stream.is_eof() && !matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
        let token = stream.advance().clone();
        if last_end.is_some_and(|end| token.span.start > end) {
            text.push(' ');
        }
        last_end = Some(token.span.end);
        text.push_str(&token_text(&token));
    }
    let fields = card_fields(&text);
    let Some((instance, rest)) = fields.split_first() else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: "YLIN needs an instance name".to_owned(),
        });
    };
    let name = format!("YLIN!{instance}");
    let positional = rest
        .iter()
        .take_while(|field| assignment(field).is_none())
        .count();
    let (bare, assignments) = rest.split_at(positional);
    let parameters = read_instance_parameters(&name, assignments, line_num)?;
    let names_file = parameters.words.iter().any(|(key, _)| key == "file");
    let (model, nodes) = if names_file {
        (None, bare)
    } else {
        match bare.split_last() {
            Some((model, nodes)) => (Some(model.clone()), nodes),
            None => (None, bare),
        }
    };
    if model.is_none() && !names_file {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!("{name}: a YLIN line names its model, or its file with file="),
        });
    }
    if nodes.is_empty() || nodes.len() % 2 != 0 {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "{name}: a YLIN line names two nodes per port, so its node count is even; \
                 it has {}",
                nodes.len()
            ),
        });
    }
    push_nport(
        elements,
        name,
        model,
        NPortTerminals::Pairs,
        nodes,
        parameters,
    );
    Ok(())
}

/// A token as the deck wrote it, for a line read field by field.
fn token_text(token: &crate::netlist::lexer::Token) -> String {
    match &token.kind {
        TokenKind::Ident(text) => text.clone(),
        TokenKind::Number(_) => token.lexeme.clone(),
        TokenKind::StringLit(text) => format!("\"{text}\""),
        TokenKind::Expression(text) => format!("{{{text}}}"),
        TokenKind::Equals => "=".to_owned(),
        _ => token.lexeme.clone(),
    }
}

fn push_nport(
    elements: &mut Vec<Element>,
    name: String,
    model: Option<String>,
    terminals: NPortTerminals,
    nodes: &[String],
    parameters: InstanceParameters,
) {
    elements.push(Element {
        name,
        kind: ElementKind::NPort {
            model,
            terminals,
            instance_params: parameters.numbers,
            deferred_params: parameters.deferred,
            string_params: parameters.words,
        },
        nodes: nodes.iter().map(|node| node.to_ascii_uppercase()).collect(),
        provenance: crate::netlist::ElementProvenance::Authored,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_join_assignments_and_keep_quotes() {
        assert_eq!(
            card_fields("S1 a b 0 amp file = \"my file.s2p\" m= 2 relerr =0.5 scale={2*k}"),
            [
                "S1",
                "a",
                "b",
                "0",
                "amp",
                "file=\"my file.s2p\"",
                "m=2",
                "relerr=0.5",
                "scale={2*k}"
            ]
        );
    }

    #[test]
    fn every_spelling_is_kept_under_spectres_name() {
        for (spelling, canonical) in [
            ("TSTONEFILE", "file"),
            ("INTERPOLATION", "interp"),
            ("NOISE", "isnoisy"),
            ("DTEMP", "trise"),
            ("relerr", "relerr"),
        ] {
            assert_eq!(nport_parameter(spelling).unwrap().0, canonical);
        }
        for refused in ["fmax", "ISC_FD", "Zo", "matrixfile", "bogus"] {
            assert!(nport_parameter(refused).is_err(), "{refused}");
        }
        assert!(
            nport_parameter("causality")
                .unwrap_err()
                .contains("convolution method")
        );
        assert_eq!(
            nport_word_value("interp", "INTERPOLATION", INTERP_WORDS, "1").unwrap(),
            "linear"
        );
        assert!(nport_word_value("interp", "INTERPOLATION", INTERP_WORDS, "2").is_err());
        assert!(nport_word_value("interp", "interp", INTERP_WORDS, "bbspice").is_err());
    }
}
