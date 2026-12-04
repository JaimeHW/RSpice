//! `.QPSP LIN|DEC|OCT np start stop` or `.QPSP LIST=(offset,...)`, then
//! `[PORTS=(n,...)] [LATTICES=((k1,k2,...),...)|ALL]`, the port-noise and
//! mixed-mode keywords `[MIXEDMODE=YES] [DONOISE=YES] [NOISEIN=n NOISEOUT=n]
//! [NOISEINLATTICE=(k...)] [NOISEOUTLATTICE=(k...)] [IMAGELATTICE=(k...)]
//! [TREF=K] [TUNUSED=K|PORTS]`, and the `.QPAC` solver keywords.
use super::analysis_card_scan::{
    at_card_end, at_keyword, bind_once, card_bool, card_choice, card_count, card_error, card_list,
    card_number, card_signed, take_keyword,
};
use super::*;
use crate::netlist::{QpacSweep, QpspCard, QpspCardLattices};

const CARD: AnalysisCard = AnalysisCard::Qpsp;

fn error(line: usize, message: impl Into<String>) -> ParseError {
    ParseError::Syntax {
        line,
        message: format!(".QPSP: {}", message.into()),
    }
}

fn number(
    stream: &mut TokenStream,
    line: usize,
    params: &ParamContext,
    field: &'static str,
) -> Result<Value, ParseError> {
    card_number(stream, line, params, CARD, field, "a finite number", |_| {
        true
    })
}

fn tolerance(
    stream: &mut TokenStream,
    line: usize,
    params: &ParamContext,
    field: &'static str,
) -> Result<Value, ParseError> {
    card_number(
        stream,
        line,
        params,
        CARD,
        field,
        "a positive tolerance",
        |v| v > 0.0,
    )
}

/// One sideband, `(k1,k2,...)`, with a coordinate for each of at least two
/// tones.
fn sideband(
    stream: &mut TokenStream,
    line: usize,
    params: &ParamContext,
    field: &'static str,
) -> Result<Vec<i32>, ParseError> {
    let tuple = card_list(stream, line, CARD, |s| {
        card_signed(s, line, params, CARD, field, i32::MIN)
    })?;
    if tuple.len() < 2 {
        return Err(error(
            line,
            format!("{field}= needs one coordinate per .QPSS tone, at least two"),
        ));
    }
    Ok(tuple)
}

pub(super) fn parse(
    stream: &mut TokenStream,
    line: usize,
    params: &ParamContext,
) -> Result<AnalysisCommand, ParseError> {
    let sweep = if at_keyword(stream) {
        if take_keyword(stream).as_deref() != Some("LIST") {
            return Err(error(line, "expected LIN, DEC, OCT or LIST=(...)"));
        }
        let values = card_list(stream, line, CARD, |s| number(s, line, params, "LIST"))?;
        if values.iter().any(|value| *value < 0.0) {
            return Err(error(
                line,
                "LIST frequencies must not be negative, as for .SP; remove the negative ones",
            ));
        }
        if values.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(error(
                line,
                "LIST frequencies must be strictly increasing; sort them and remove repeats",
            ));
        }
        QpacSweep::Explicit(values)
    } else {
        let variation = match expect_ident(stream, line)?.to_ascii_uppercase().as_str() {
            "LIN" => FreqVariation::Lin,
            "DEC" => FreqVariation::Dec,
            "OCT" => FreqVariation::Oct,
            _ => return Err(error(line, "expected LIN, DEC, OCT or LIST=(...)")),
        };
        let points = card_count(stream, line, params, CARD, "points", 1)?;
        let start_freq = number(stream, line, params, "start frequency")?;
        let stop_freq = number(stream, line, params, "stop frequency")?;
        if stop_freq < start_freq {
            return Err(error(
                line,
                "the stop frequency is below the start frequency; swap them",
            ));
        }
        if start_freq < 0.0 || (variation != FreqVariation::Lin && start_freq <= 0.0) {
            return Err(error(
                line,
                "the start frequency must be positive for DEC and OCT and not negative for LIN, \
                 as for .SP; raise it",
            ));
        }
        QpacSweep::Generated(PeriodicSweep {
            variation,
            points,
            start_freq,
            stop_freq,
        })
    };
    let mut card = QpspCard {
        sweep,
        ..Default::default()
    };
    let mut ports = None;
    let mut lattices = None;
    let mut from: Option<String> = None;
    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        let keyword = take_keyword(stream).ok_or_else(|| error(line, "expected KEY=VALUE"))?;
        match keyword.as_str() {
            "PORTS" => {
                let numbers = card_list(stream, line, CARD, |s| {
                    card_count(s, line, params, CARD, "PORTS", 1)
                })?;
                if let Some(repeated) = numbers
                    .iter()
                    .enumerate()
                    .find(|(index, number)| numbers[..*index].contains(number))
                    .map(|(_, number)| *number)
                {
                    return Err(error(
                        line,
                        format!("port {repeated} is listed twice in PORTS=; list each port once"),
                    ));
                }
                bind_once(&mut ports, numbers, CARD, line, "PORTS")?;
            }
            "LATTICES" => {
                let selected = if matches!(stream.peek().kind, TokenKind::LParen) {
                    QpspCardLattices::Listed(card_list(stream, line, CARD, |s| {
                        card_list(s, line, CARD, |s| {
                            card_signed(s, line, params, CARD, "LATTICES", i32::MIN)
                        })
                    })?)
                } else {
                    card_choice(stream, line, CARD, "LATTICES", &["ALL"])?;
                    QpspCardLattices::All
                };
                bind_once(&mut lattices, selected, CARD, line, "LATTICES")?;
            }
            "MIXEDMODE" => bind_once(
                &mut card.mixed_mode,
                card_bool(stream, line, CARD, "MIXEDMODE")?,
                CARD,
                line,
                "MIXEDMODE",
            )?,
            "DONOISE" => bind_once(
                &mut card.donoise,
                card_bool(stream, line, CARD, "DONOISE")?,
                CARD,
                line,
                "DONOISE",
            )?,
            "NOISEIN" => bind_once(
                &mut card.noise_input_port,
                card_count(stream, line, params, CARD, "NOISEIN", 1)?,
                CARD,
                line,
                "NOISEIN",
            )?,
            "NOISEOUT" => bind_once(
                &mut card.noise_output_port,
                card_count(stream, line, params, CARD, "NOISEOUT", 1)?,
                CARD,
                line,
                "NOISEOUT",
            )?,
            "NOISEINLATTICE" => bind_once(
                &mut card.noise_input_lattice,
                sideband(stream, line, params, "NOISEINLATTICE")?,
                CARD,
                line,
                "NOISEINLATTICE",
            )?,
            "NOISEOUTLATTICE" => bind_once(
                &mut card.noise_output_lattice,
                sideband(stream, line, params, "NOISEOUTLATTICE")?,
                CARD,
                line,
                "NOISEOUTLATTICE",
            )?,
            "IMAGELATTICE" => bind_once(
                &mut card.image_lattice,
                sideband(stream, line, params, "IMAGELATTICE")?,
                CARD,
                line,
                "IMAGELATTICE",
            )?,
            "TREF" => bind_once(
                &mut card.reference_temperature,
                card_number(
                    stream,
                    line,
                    params,
                    CARD,
                    "TREF",
                    "a positive temperature in kelvin",
                    |v| v > 0.0,
                )?,
                CARD,
                line,
                "TREF",
            )?,
            // Each other channel's termination at its own port's noise
            // temperature, the load silent.
            "TUNUSED"
                if matches!(&stream.peek().kind,
                    TokenKind::Ident(word) if word.eq_ignore_ascii_case("PORTS")) =>
            {
                stream.advance();
                bind_once(&mut card.unused_at_ports, true, CARD, line, "TUNUSED")?
            }
            "TUNUSED" => bind_once(
                &mut card.unused_temperature,
                card_number(
                    stream,
                    line,
                    params,
                    CARD,
                    "TUNUSED",
                    "a temperature in kelvin, zero or above",
                    |v| v >= 0.0,
                )?,
                CARD,
                line,
                "TUNUSED",
            )?,
            "SOLVER" => bind_once(
                &mut card.linear_solver,
                card_choice(stream, line, CARD, "SOLVER", &["AUTO", "DIRECT", "KRYLOV"])?,
                CARD,
                line,
                "SOLVER",
            )?,
            "KRYLOVRESTART" => bind_once(
                &mut card.krylov_restart,
                card_count(stream, line, params, CARD, "KRYLOVRESTART", 1)?,
                CARD,
                line,
                "KRYLOVRESTART",
            )?,
            "KRYLOVCYCLES" => bind_once(
                &mut card.krylov_cycles,
                card_count(stream, line, params, CARD, "KRYLOVCYCLES", 1)?,
                CARD,
                line,
                "KRYLOVCYCLES",
            )?,
            "LINEARTOL" | "RELTOL" => bind_once(
                &mut card.linear_tolerance,
                card_number(
                    stream,
                    line,
                    params,
                    CARD,
                    "LINEARTOL",
                    "a tolerance between zero and one",
                    |v| v > 0.0 && v < 1.0,
                )?,
                CARD,
                line,
                "LINEARTOL",
            )?,
            "IABSTOL" | "ABSTOL" => bind_once(
                &mut card.current_absolute_tolerance,
                tolerance(stream, line, params, "IABSTOL")?,
                CARD,
                line,
                "IABSTOL",
            )?,
            "VABSTOL" => bind_once(
                &mut card.voltage_absolute_tolerance,
                tolerance(stream, line, params, "VABSTOL")?,
                CARD,
                line,
                "VABSTOL",
            )?,
            "FROM" => bind_once(
                &mut from,
                card_choice(stream, line, CARD, "FROM", &["QPSS"])?,
                CARD,
                line,
                "FROM",
            )?,
            _ => {
                return Err(card_error(
                    CARD,
                    line,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }
    card.ports = ports.unwrap_or_default();
    card.lattices = lattices.unwrap_or_default();
    let parameters = card.noise_input_lattice.is_some()
        || card.noise_output_lattice.is_some()
        || card.image_lattice.is_some()
        || card.reference_temperature.is_some()
        || card.unused_temperature.is_some()
        || card.unused_at_ports.is_some();
    if card.unused_temperature.is_some() && card.unused_at_ports.is_some() {
        return Err(error(
            line,
            "TUNUSED= is given twice, as a temperature and as PORTS; give one",
        ));
    }
    if (parameters || card.noise_input_port.is_some() || card.noise_output_port.is_some())
        && (card.noise_input_port.is_none() || card.noise_output_port.is_none())
    {
        return Err(error(
            line,
            "noise parameters are read between the channels NOISEIN= and NOISEOUT= name; give \
             both",
        ));
    }
    // The list reader refuses an empty list, so a listed selection has a first sideband.
    if let QpspCardLattices::Listed(tuples) = &card.lattices
        && let Some(first) = tuples.first()
    {
        if first.len() < 2 || tuples.iter().any(|tuple| tuple.len() != first.len()) {
            return Err(error(
                line,
                "every sideband in LATTICES= needs one coordinate per .QPSS tone, at least two, \
                 and the same number in each",
            ));
        }
        if let Some(repeated) = tuples
            .iter()
            .enumerate()
            .find(|(index, tuple)| tuples[..*index].contains(tuple))
            .map(|(_, tuple)| tuple)
        {
            return Err(error(
                line,
                format!(
                    "sideband ({}) is listed twice in LATTICES=; list each sideband once",
                    repeated
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            ));
        }
    }
    Ok(AnalysisCommand::Qpsp(Box::new(card)))
}

#[cfg(test)]
mod tests;
