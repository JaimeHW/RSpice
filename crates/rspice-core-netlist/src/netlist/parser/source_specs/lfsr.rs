//! HSPICE's pseudo-random bit sequence source,
//! `LFSR [(] vlow vhigh tdelay trise tfall rate seed [taps] [ROUT=0] [)]`.
//!
//! Jitter is written as named values inside or after the parentheses:
//! `RJRMS=` and `RJSEED=` for random jitter, `PJAMP=` and `PJFREQ=` (one
//! value each, or bracketed lists with one frequency per amplitude) and
//! `PJTYPE=sine|square|sawtooth` for periodic jitter. These are the names of
//! Spectre's `prbs` parameters, so one spelling serves both front ends.

use super::*;
use crate::netlist::{Prbs, PrbsJitter, PrbsJitterShape, PrbsJitterTone, PrbsTiming};

const NAME: &str = "LFSR";
const VALUE_NAMES: [&str; 7] = ["VLOW", "VHIGH", "TDELAY", "TRISE", "TFALL", "RATE", "SEED"];

pub(super) fn parse_lfsr_spec(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<SourceSpec, ParseError> {
    let has_paren = stream.consume(&TokenKind::LParen);
    let mut values = [None; VALUE_NAMES.len()];
    for (slot, name) in values.iter_mut().zip(VALUE_NAMES) {
        *slot = source_optional_value(stream, line_num, params, NAME, name, has_paren)?;
        if slot.is_none() {
            break;
        }
    }
    require_leading_source_values(line_num, NAME, &VALUE_NAMES, leading_source_values(&values))?;
    let [low, high, delay, rise, fall, rate, seed] = values.map(Option::unwrap_or_default);
    if rate <= 0.0 {
        return Err(syntax(
            line_num,
            format!("LFSR RATE is the bit rate and must be positive, got {rate}"),
        ));
    }
    let seed = whole_number(line_num, "SEED", seed)?;
    let taps = parse_taps(stream, line_num, params)?;

    let mut options = Options::default();
    parse_options(stream, line_num, params, has_paren, &mut options)?;
    close_source_args(stream, line_num, NAME, has_paren)?;
    parse_options(stream, line_num, params, false, &mut options)?;
    let jitter = options.jitter(line_num)?;

    let timing = PrbsTiming {
        delay,
        bit_period: rate.recip(),
        rise,
        fall,
    };
    Prbs::new([low, high], timing, &taps, seed, jitter)
        .map(SourceSpec::Prbs)
        .map_err(|reason| syntax(line_num, format!("This LFSR source {reason}")))
}

fn syntax(line: usize, message: String) -> ParseError {
    ParseError::Syntax { line, message }
}

fn whole_number(line_num: usize, name: &str, value: Value) -> Result<u64, ParseError> {
    // 2^64: the first whole number a u64 cannot hold.
    if value >= 0.0 && value.fract() == 0.0 && value < 18_446_744_073_709_551_616.0 {
        Ok(value as u64)
    } else {
        Err(syntax(
            line_num,
            format!("LFSR {name} must be a whole number, got {value}"),
        ))
    }
}

/// The bracketed feedback taps, `[7, 6]`. A register with none is refused
/// when the source is built, with an example of what to write.
fn parse_taps(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
) -> Result<Vec<u32>, ParseError> {
    skip_commas(stream);
    if !stream.consume(&TokenKind::LBracket) {
        return Ok(Vec::new());
    }
    parse_bracketed_values(stream, line_num, params, "taps")?
        .into_iter()
        .map(|tap| {
            if tap >= 0.0 && tap.fract() == 0.0 && tap <= Value::from(u32::MAX) {
                Ok(tap as u32)
            } else {
                Err(syntax(
                    line_num,
                    format!("LFSR taps must be whole numbers, got {tap}"),
                ))
            }
        })
        .collect()
}

/// Values up to the `]` that closes a list whose `[` was just read.
fn parse_bracketed_values(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    what: &str,
) -> Result<Vec<Value>, ParseError> {
    let mut values = Vec::new();
    loop {
        skip_commas(stream);
        if stream.consume(&TokenKind::RBracket) {
            return Ok(values);
        }
        if matches!(stream.peek().kind, TokenKind::Newline | TokenKind::Eof) {
            return Err(syntax(
                line_num,
                format!("LFSR {what} expected ']' before the end of the card"),
            ));
        }
        let found = stream.peek().kind.to_string();
        let value = expect_value(stream, line_num, params).map_err(|err| {
            syntax(
                line_num,
                format!("LFSR {what} expected a number, found {found} ({err})"),
            )
        })?;
        values.push(value);
    }
}

#[derive(Default)]
struct Options {
    jitter: PrbsJitter,
    amplitudes: Option<Vec<Value>>,
    frequencies: Option<Vec<Value>>,
}

impl Options {
    fn jitter(self, line_num: usize) -> Result<PrbsJitter, ParseError> {
        let mut jitter = self.jitter;
        jitter.tones = match (self.amplitudes, self.frequencies) {
            (None, None) => Vec::new(),
            (Some(amplitudes), Some(frequencies)) if amplitudes.len() == frequencies.len() => {
                amplitudes
                    .into_iter()
                    .zip(frequencies)
                    .map(|(amplitude, frequency)| PrbsJitterTone {
                        amplitude,
                        frequency,
                    })
                    .collect()
            }
            (Some(amplitudes), Some(frequencies)) => {
                return Err(syntax(
                    line_num,
                    format!(
                        "LFSR PJAMP gives {} values but PJFREQ gives {}; give one frequency \
                         for each amplitude",
                        amplitudes.len(),
                        frequencies.len()
                    ),
                ));
            }
            (Some(_), None) => {
                return Err(syntax(
                    line_num,
                    "LFSR PJAMP needs PJFREQ, the frequency of the periodic jitter".into(),
                ));
            }
            (None, Some(_)) => {
                return Err(syntax(
                    line_num,
                    "LFSR PJFREQ needs PJAMP, the size of the periodic jitter".into(),
                ));
            }
        };
        Ok(jitter)
    }
}

fn parse_options(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    has_paren: bool,
    options: &mut Options,
) -> Result<(), ParseError> {
    loop {
        skip_commas(stream);
        if source_args_end(stream, has_paren) {
            return Ok(());
        }
        let TokenKind::Ident(key) = &stream.peek().kind else {
            return Err(syntax(
                line_num,
                format!("Unsupported LFSR option token '{}'", stream.peek().kind),
            ));
        };
        let key = key.to_ascii_uppercase();
        if matches!(key.as_str(), "ENCODE" | "RD_INIT") {
            return Err(syntax(
                line_num,
                format!("LFSR {key} is for 8b/10b coding, which is not supported"),
            ));
        }
        stream.advance();
        if !stream.consume(&TokenKind::Equals) {
            return Err(syntax(
                line_num,
                format!("LFSR option '{key}' requires '='"),
            ));
        }
        skip_commas(stream);
        match key.as_str() {
            "PJTYPE" => {
                let shape = match &stream.peek().kind {
                    TokenKind::Ident(name) | TokenKind::StringLit(name) => {
                        PrbsJitterShape::named(name)
                    }
                    _ => None,
                };
                let Some(shape) = shape else {
                    return Err(syntax(
                        line_num,
                        format!(
                            "LFSR PJTYPE must be sine, square or sawtooth, got {}",
                            stream.peek().kind
                        ),
                    ));
                };
                stream.advance();
                options.jitter.shape = shape;
            }
            "PJAMP" | "PJFREQ" => {
                let values = if stream.consume(&TokenKind::LBracket) {
                    parse_bracketed_values(stream, line_num, params, &key)?
                } else {
                    vec![option_value(stream, line_num, params, has_paren, &key)?]
                };
                if key == "PJAMP" {
                    options.amplitudes = Some(values);
                } else {
                    options.frequencies = Some(values);
                }
            }
            "RJRMS" => {
                options.jitter.random_rms =
                    option_value(stream, line_num, params, has_paren, &key)?;
            }
            "RJSEED" => {
                let seed = option_value(stream, line_num, params, has_paren, &key)?;
                options.jitter.random_seed = whole_number(line_num, &key, seed)?;
            }
            "ROUT" => {
                let resistance = option_value(stream, line_num, params, has_paren, &key)?;
                if resistance != 0.0 {
                    return Err(syntax(
                        line_num,
                        format!(
                            "LFSR ROUT={resistance} is not supported; put a resistor of \
                             that value in series with the source"
                        ),
                    ));
                }
            }
            _ => {
                return Err(syntax(line_num, format!("Unsupported LFSR option '{key}'")));
            }
        }
    }
}

fn option_value(
    stream: &mut TokenStream,
    line_num: usize,
    params: &SourceParseContext<'_>,
    has_paren: bool,
    key: &str,
) -> Result<Value, ParseError> {
    source_optional_value(stream, line_num, params, NAME, key, has_paren)?
        .ok_or_else(|| syntax(line_num, format!("LFSR option '{key}' requires a value")))
}
