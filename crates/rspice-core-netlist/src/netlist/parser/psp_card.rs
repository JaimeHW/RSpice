//! `.PSP` and `.HBSP LIN|DEC|OCT np start stop`, then `[PORTS=(n,...)]
//! [MAXSIDEBAND=k] [RELTOL=r] [ABSTOL=a]` and the `FROM=` naming the steady
//! state each card reads.
use super::analysis_card_scan::{
    at_card_end, bind_once, card_choice, card_count, card_error, card_list, card_number,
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
            _ => {
                return Err(card_error(
                    card_kind,
                    line,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }
    Ok(AnalysisCommand::Psp(Box::new(PspCard {
        carrier,
        sweep,
        ports: ports.unwrap_or_default(),
        max_sideband: max_sideband.unwrap_or(PspCard::DEFAULT_MAX_SIDEBAND),
        reltol: reltol.unwrap_or(PspCard::DEFAULT_RELTOL),
        abstol: abstol.unwrap_or(PspCard::DEFAULT_ABSTOL),
    })))
}

#[cfg(test)]
mod tests;
