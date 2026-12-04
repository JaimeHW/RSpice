//! `.PSP` and `.HBSP LIN|DEC|OCT np start stop`, then `[PORTS=(n,...)]
//! [MAXSIDEBAND=k] [RELTOL=r] [ABSTOL=a]`, the port-noise keywords
//! `[DONOISE=YES] [NOISEIN=n NOISEOUT=n] [NOISEINSIDEBAND=k]
//! [NOISEOUTSIDEBAND=k] [IMAGESIDEBAND=k] [TREF=K] [TUNUSED=K|PORTS]`, and
//! the `FROM=` naming the steady state each card reads.
use super::analysis_card_scan::{
    at_card_end, bind_once, card_bool, card_choice, card_count, card_error, card_list, card_number,
    card_signed, take_keyword,
};
use super::*;
use crate::netlist::{PspCard, PspCarrier};

pub(super) fn parse(
    stream: &mut TokenStream,
    line: usize,
    params: &ParamContext,
    carrier: PspCarrier,
) -> Result<AnalysisCommand, ParseError> {
    let card_kind = match carrier {
        PspCarrier::Shooting => AnalysisCard::Psp,
        PspCarrier::HarmonicBalance => AnalysisCard::Hbsp,
    };
    let sweep = periodic_cards::card_sweep(stream, line, params, card_kind)?;
    let mut ports = None;
    let mut max_sideband = None;
    let mut reltol = None;
    let mut abstol = None;
    let mut from: Option<String> = None;
    let mut donoise = None;
    let mut noise_input_port = None;
    let mut noise_output_port = None;
    let mut noise_input_sideband = None;
    let mut noise_output_sideband = None;
    let mut image_sideband = None;
    let mut reference_temperature = None;
    let mut unused_temperature = None;
    let mut unused_at_ports = None;
    let syntax = |message: &str| ParseError::Syntax {
        line,
        message: format!("{card_kind}: {message}"),
    };
    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        let Some(keyword) = take_keyword(stream) else {
            return Err(card_error(
                card_kind,
                line,
                AnalysisCardIssue::TrailingToken {
                    token: stream.peek().lexeme.clone(),
                },
            ));
        };
        match keyword.as_str() {
            "PORTS" => {
                let numbers = card_list(stream, line, card_kind, |s| {
                    card_count(s, line, params, card_kind, "PORTS", 1)
                })?;
                if let Some(repeated) = numbers
                    .iter()
                    .enumerate()
                    .find(|(index, number)| numbers[..*index].contains(number))
                    .map(|(_, number)| *number)
                {
                    return Err(ParseError::Syntax {
                        line,
                        message: format!(
                            "{card_kind}: port {repeated} is listed twice in PORTS=; list each \
                             port once"
                        ),
                    });
                }
                bind_once(&mut ports, numbers, card_kind, line, "PORTS")?;
            }
            // A zero window reads each port at the swept frequency alone.
            "MAXSIDEBAND" => bind_once(
                &mut max_sideband,
                card_signed(stream, line, params, card_kind, "MAXSIDEBAND", 0)?.unsigned_abs(),
                card_kind,
                line,
                "MAXSIDEBAND",
            )?,
            "RELTOL" => bind_once(
                &mut reltol,
                card_number(
                    stream,
                    line,
                    params,
                    card_kind,
                    "RELTOL",
                    "a positive relative tolerance",
                    |value| value > 0.0,
                )?,
                card_kind,
                line,
                "RELTOL",
            )?,
            "ABSTOL" => bind_once(
                &mut abstol,
                card_number(
                    stream,
                    line,
                    params,
                    card_kind,
                    "ABSTOL",
                    "a positive absolute tolerance",
                    |value| value > 0.0,
                )?,
                card_kind,
                line,
                "ABSTOL",
            )?,
            "FROM" => bind_once(
                &mut from,
                card_choice(stream, line, card_kind, "FROM", &[carrier.selector()])?,
                card_kind,
                line,
                "FROM",
            )?,
            "DONOISE" => bind_once(
                &mut donoise,
                card_bool(stream, line, card_kind, "DONOISE")?,
                card_kind,
                line,
                "DONOISE",
            )?,
            "NOISEIN" => bind_once(
                &mut noise_input_port,
                card_count(stream, line, params, card_kind, "NOISEIN", 1)?,
                card_kind,
                line,
                "NOISEIN",
            )?,
            "NOISEOUT" => bind_once(
                &mut noise_output_port,
                card_count(stream, line, params, card_kind, "NOISEOUT", 1)?,
                card_kind,
                line,
                "NOISEOUT",
            )?,
            "NOISEINSIDEBAND" => bind_once(
                &mut noise_input_sideband,
                card_signed(stream, line, params, card_kind, "NOISEINSIDEBAND", i32::MIN)?,
                card_kind,
                line,
                "NOISEINSIDEBAND",
            )?,
            "NOISEOUTSIDEBAND" => bind_once(
                &mut noise_output_sideband,
                card_signed(
                    stream,
                    line,
                    params,
                    card_kind,
                    "NOISEOUTSIDEBAND",
                    i32::MIN,
                )?,
                card_kind,
                line,
                "NOISEOUTSIDEBAND",
            )?,
            "IMAGESIDEBAND" => bind_once(
                &mut image_sideband,
                card_signed(stream, line, params, card_kind, "IMAGESIDEBAND", i32::MIN)?,
                card_kind,
                line,
                "IMAGESIDEBAND",
            )?,
            "TREF" => bind_once(
                &mut reference_temperature,
                card_number(
                    stream,
                    line,
                    params,
                    card_kind,
                    "TREF",
                    "a positive temperature in kelvin",
                    |value| value > 0.0,
                )?,
                card_kind,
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
                bind_once(&mut unused_at_ports, true, card_kind, line, "TUNUSED")?
            }
            "TUNUSED" => bind_once(
                &mut unused_temperature,
                card_number(
                    stream,
                    line,
                    params,
                    card_kind,
                    "TUNUSED",
                    "a temperature in kelvin, zero or above",
                    |value| value >= 0.0,
                )?,
                card_kind,
                line,
                "TUNUSED",
            )?,
            _ => {
                return Err(card_error(
                    card_kind,
                    line,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }
    if unused_temperature.is_some() && unused_at_ports.is_some() {
        return Err(syntax(
            "TUNUSED= is given twice, as a temperature and as PORTS; give one",
        ));
    }
    let parameters = noise_input_sideband.is_some()
        || noise_output_sideband.is_some()
        || image_sideband.is_some()
        || reference_temperature.is_some()
        || unused_temperature.is_some()
        || unused_at_ports.is_some();
    if (parameters || noise_input_port.is_some() || noise_output_port.is_some())
        && (noise_input_port.is_none() || noise_output_port.is_none())
    {
        return Err(syntax(
            "noise parameters are read between the channels NOISEIN= and NOISEOUT= name; give \
             both",
        ));
    }
    Ok(AnalysisCommand::Psp(Box::new(PspCard {
        carrier,
        sweep,
        ports: ports.unwrap_or_default(),
        max_sideband: max_sideband.unwrap_or(PspCard::DEFAULT_MAX_SIDEBAND),
        reltol: reltol.unwrap_or(PspCard::DEFAULT_RELTOL),
        abstol: abstol.unwrap_or(PspCard::DEFAULT_ABSTOL),
        donoise,
        noise_input_port,
        noise_output_port,
        noise_input_sideband,
        noise_output_sideband,
        image_sideband,
        reference_temperature,
        unused_temperature,
        unused_at_ports,
    })))
}

#[cfg(test)]
mod tests;
