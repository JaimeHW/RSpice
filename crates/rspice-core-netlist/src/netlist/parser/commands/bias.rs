//! LTspice's `.SAVEBIAS <file> [internal] [temp=] [time= [repeat]] [step=]
//! [DC1=] [DC2=] [DC3=]` and `.LOADBIAS <file>` (see
//! [`crate::netlist::bias_file`]). Every keyword binds once.

use super::super::analysis_card_scan::{at_card_end, take_keyword};
use super::super::stream::TokenStream;
use super::{expect_value, skip_commas};
use crate::netlist::lexer::TokenKind;
use crate::netlist::{BiasLoad, BiasSave, NetlistSourceLocation, ParamContext, ParseError};

fn syntax(line: usize, message: impl Into<String>) -> ParseError {
    ParseError::Syntax {
        line,
        message: message.into(),
    }
}

/// The file a card names, quoted or bare. A bare name runs to the next space,
/// whatever it is made of, so an absolute path that starts with `/` or a
/// relative one that starts with `..` is one name, as LTspice reads it.
fn file_name(stream: &mut TokenStream, line: usize, card: &str) -> Result<String, ParseError> {
    skip_commas(stream);
    let missing = || syntax(line, format!("{card} needs the name of its file"));
    if at_card_end(stream) {
        return Err(missing());
    }
    let path = super::super::command_parsers::quoted_path_lexeme(stream)
        .or_else(|| super::super::command_parsers::take_authored_initcond_token(stream))
        .ok_or_else(missing)?;
    if path.trim().is_empty() {
        return Err(missing());
    }
    Ok(path)
}

pub(super) fn parse_savebias_command(
    stream: &mut TokenStream,
    line: usize,
    params: &ParamContext,
    origin: &NetlistSourceLocation,
) -> Result<BiasSave, ParseError> {
    let path = file_name(stream, line, ".SAVEBIAS")?;
    let mut save = BiasSave {
        path,
        internal: false,
        temperature: None,
        time: None,
        repeat: false,
        step: None,
        sweep: [None; 3],
        origin: origin.clone(),
    };
    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        if let Some(keyword) = take_keyword(stream) {
            let value = expect_value(stream, line, params).map_err(|error| {
                syntax(
                    line,
                    format!(".SAVEBIAS {}= {error}", keyword.to_ascii_lowercase()),
                )
            })?;
            if !value.is_finite() {
                return Err(syntax(
                    line,
                    format!(
                        ".SAVEBIAS {}= needs a finite number, not {value}",
                        keyword.to_ascii_lowercase()
                    ),
                ));
            }
            let slot = match keyword.as_str() {
                "TEMP" => &mut save.temperature,
                "TIME" if value < 0.0 => {
                    return Err(syntax(
                        line,
                        format!(".SAVEBIAS time= is a time in the run, not {value}"),
                    ));
                }
                "TIME" => &mut save.time,
                "STEP" => {
                    if value < 0.0 || value.fract() != 0.0 || value > u32::MAX as f64 {
                        return Err(syntax(
                            line,
                            format!(
                                ".SAVEBIAS step= counts .STEP points from 0; {value} is not one"
                            ),
                        ));
                    }
                    if save.step.replace(value as usize).is_some() {
                        return Err(syntax(line, ".SAVEBIAS gives step= twice"));
                    }
                    continue;
                }
                "DC1" => &mut save.sweep[0],
                "DC2" => &mut save.sweep[1],
                "DC3" => &mut save.sweep[2],
                other => {
                    return Err(syntax(
                        line,
                        format!(
                            ".SAVEBIAS has no {}= (it takes temp=, time=, step=, DC1=, DC2= \
                             and DC3=)",
                            other.to_ascii_lowercase()
                        ),
                    ));
                }
            };
            if slot.replace(value).is_some() {
                return Err(syntax(
                    line,
                    format!(".SAVEBIAS gives {}= twice", keyword.to_ascii_lowercase()),
                ));
            }
            continue;
        }
        match &stream.peek().kind {
            TokenKind::Ident(word) if word.eq_ignore_ascii_case("internal") => {
                save.internal = true;
                stream.advance();
            }
            TokenKind::Ident(word) if word.eq_ignore_ascii_case("repeat") => {
                save.repeat = true;
                stream.advance();
            }
            _ => {
                return Err(syntax(
                    line,
                    format!(
                        ".SAVEBIAS takes internal, repeat and keyword=value after its file, \
                         not '{}'",
                        stream.peek().lexeme
                    ),
                ));
            }
        }
    }
    if save.repeat && save.time.is_none() {
        return Err(syntax(
            line,
            ".SAVEBIAS repeat rewrites the file every time= period; give time=",
        ));
    }
    Ok(save)
}

pub(super) fn parse_loadbias_command(
    stream: &mut TokenStream,
    line: usize,
    origin: &NetlistSourceLocation,
    subcircuit: Option<String>,
) -> Result<BiasLoad, ParseError> {
    let path = file_name(stream, line, ".LOADBIAS")?;
    skip_commas(stream);
    if !at_card_end(stream) {
        return Err(syntax(
            line,
            format!(
                ".LOADBIAS takes only the name of its file, not '{}'",
                stream.peek().lexeme
            ),
        ));
    }
    Ok(BiasLoad {
        path,
        origin: origin.clone(),
        subcircuit,
        resolved_path: None,
    })
}
