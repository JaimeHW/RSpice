//! Authored cards for the periodic large-signal analysis family:
//! `.PSS`, `.PAC`, `.PXF`, `.PNOISE`, `.PSTB` and `.ENVELOPE`.
//!
//! Every card is fully validated here, so the analysis layer converts the AST
//! rather than re-deriving what the deck asked for. A field another simulator
//! accepts but RSpice cannot honour is refused with a source-located
//! [`AnalysisCardError`] rather than parsed and dropped. The field shapes
//! every keyword card shares live in [`super::analysis_card_scan`]; this
//! module adds the ones only the periodic family defines.

use super::analysis_card_scan::{
    at_card_end, at_keyword, bind_once, card_bool, card_choice, card_count, card_error, card_list,
    card_name, card_number, card_output_probe, card_signed, take_keyword,
};
use super::*;
use crate::netlist::{HbxfCard, HbxfFrequencyAxis, HbxfOutput, HbxfSidebands, HbxfSources};

mod sampling;

/// Read the shared `DEC|LIN|OCT np fstart fstop` sweep spec.
pub(super) fn card_sweep(
    stream: &mut TokenStream,
    line: usize,
    params: &ParamContext,
    card: AnalysisCard,
) -> Result<PeriodicSweep, ParseError> {
    let spelling = expect_ident(stream, line).map_err(|_| {
        card_error(
            card,
            line,
            AnalysisCardIssue::MissingField { field: "variation" },
        )
    })?;
    let variation = match spelling.to_ascii_uppercase().as_str() {
        "LIN" => FreqVariation::Lin,
        "OCT" => FreqVariation::Oct,
        "DEC" => FreqVariation::Dec,
        _ => {
            return Err(card_error(
                card,
                line,
                AnalysisCardIssue::InvalidChoice {
                    field: "variation",
                    value: spelling,
                    expected: "DEC, LIN or OCT",
                },
            ));
        }
    };
    let points = card_count(stream, line, params, card, "np", 1)?;
    let start_freq = card_number(
        stream,
        line,
        params,
        card,
        "fstart",
        "a positive frequency in Hz",
        |value| value > 0.0,
    )?;
    let stop_freq = card_number(
        stream,
        line,
        params,
        card,
        "fstop",
        "a positive frequency in Hz",
        |value| value > 0.0,
    )?;
    if stop_freq < start_freq {
        return Err(card_error(
            card,
            line,
            AnalysisCardIssue::InvalidNumber {
                field: "fstop",
                value: stop_freq,
                expected: "a frequency at or above fstart",
            },
        ));
    }
    Ok(PeriodicSweep {
        variation,
        points,
        start_freq,
        stop_freq,
    })
}

/// Read `NOISEREF=OUTPUT|INPUT|PHASE`.
fn card_noise_reference(
    stream: &mut TokenStream,
    line: usize,
    card: AnalysisCard,
) -> Result<PnoiseReference, ParseError> {
    let spelling = card_name(stream, line, card, "NOISEREF")?;
    match spelling.to_ascii_uppercase().as_str() {
        "OUTPUT" | "OUT" => Ok(PnoiseReference::Output),
        "INPUT" | "IN" => Ok(PnoiseReference::Input),
        "PHASE" | "PM" => Ok(PnoiseReference::Phase),
        _ => Err(card_error(
            card,
            line,
            AnalysisCardIssue::InvalidChoice {
                field: "NOISEREF",
                value: spelling,
                expected: "OUTPUT, INPUT or PHASE",
            },
        )),
    }
}

/// Read `FROM=PSS|HB`.
fn card_source_selector(
    stream: &mut TokenStream,
    line: usize,
    card: AnalysisCard,
) -> Result<PeriodicSourceSelector, ParseError> {
    let spelling = card_name(stream, line, card, "FROM")?;
    match spelling.to_ascii_uppercase().as_str() {
        "PSS" => Ok(PeriodicSourceSelector::Pss),
        "HB" => Ok(PeriodicSourceSelector::Hb),
        _ => Err(card_error(
            card,
            line,
            AnalysisCardIssue::InvalidChoice {
                field: "FROM",
                value: spelling,
                expected: "PSS or HB",
            },
        )),
    }
}

//=============================================================================
// .PSS
//=============================================================================

/// Parse `.PSS`.
///
/// Two disjoint forms are accepted:
///
/// * ngspice's positional oscillator form
///   `.PSS gfreq tstab oscnode psspoints harms sciter [KEY=VALUE ...]`
/// * a pure keyword form `.PSS KEY=VALUE ...`
///
/// ngspice's trailing `steadycoeff` and `uic` fields are refused: RSpice's
/// shooting solver has neither an ngspice steady-coefficient threshold nor a
/// user-initial-condition startup mode, and accepting them would silently
/// change what the deck asked for.
pub(super) fn parse_pss_command(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<AnalysisCommand, ParseError> {
    const CARD: AnalysisCard = AnalysisCard::Pss;

    let positional = !at_card_end(stream) && !at_keyword(stream);
    let mut positional_fields: Vec<&'static str> = Vec::new();
    let mut card = if positional {
        let gfreq = card_number(
            stream,
            line_num,
            params,
            CARD,
            "gfreq",
            "a positive frequency in Hz",
            |value| value > 0.0,
        )?;
        let tstab = card_number(
            stream,
            line_num,
            params,
            CARD,
            "tstab",
            "a non-negative time in seconds",
            |value| value >= 0.0,
        )?;
        let oscnode = card_name(stream, line_num, CARD, "oscnode")?;
        let points = card_count(stream, line_num, params, CARD, "psspoints", 16)?;
        let harmonics = card_count(stream, line_num, params, CARD, "harms", 1)?;
        let iterations = card_count(stream, line_num, params, CARD, "sciter", 1)?;

        // The positional form is ngspice's autonomous oscillator card: it
        // names the node the period is detected on, so period detection is on.
        let mut card = PssCard::autonomous();
        card.fundamental_freq = gfreq;
        card.period_guess = 1.0 / gfreq;
        card.tstab = tstab;
        card.points_per_period = points;
        card.num_harmonics = harmonics;
        card.max_iterations = iterations;
        card.oscillator_node = Some(oscnode);
        positional_fields.extend([
            "FUND",
            "PERIODGUESS",
            "TSTAB",
            "OSCNODE",
            "POINTS",
            "HARMS",
            "MAXITER",
            "AUTONOMOUS",
        ]);
        card
    } else {
        // Replaced below once the keywords say whether the card is driven.
        PssCard::driven(0.0)
    };

    let mut fund = None;
    let mut period_guess = None;
    let mut autonomous = None;
    let mut oscillator_node = None;
    let mut harmonics = None;
    let mut tstab = None;
    let mut tstab_periods = None;
    let mut max_iterations = None;
    let mut tolerance = None;
    let mut abstol = None;
    let mut damping = None;
    let mut max_period_change = None;
    let mut points = None;
    let mut method = None;
    let mut verbose = None;

    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        let Some(keyword) = take_keyword(stream) else {
            return Err(unhonourable_pss_tail(stream, line_num, positional));
        };
        if let Some(field) = positional_fields
            .iter()
            .find(|field| **field == keyword.as_str())
        {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::ConflictingFields {
                    first: "the positional field list",
                    second: field,
                },
            ));
        }
        match keyword.as_str() {
            "FUND" => bind_once(
                &mut fund,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "FUND",
                    "a positive frequency in Hz",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "FUND",
            )?,
            "PERIODGUESS" => bind_once(
                &mut period_guess,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "PERIODGUESS",
                    "a positive period in seconds",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "PERIODGUESS",
            )?,
            "AUTONOMOUS" => bind_once(
                &mut autonomous,
                card_bool(stream, line_num, CARD, "AUTONOMOUS")?,
                CARD,
                line_num,
                "AUTONOMOUS",
            )?,
            "OSCNODE" => bind_once(
                &mut oscillator_node,
                card_name(stream, line_num, CARD, "OSCNODE")?,
                CARD,
                line_num,
                "OSCNODE",
            )?,
            "HARMS" => bind_once(
                &mut harmonics,
                card_count(stream, line_num, params, CARD, "HARMS", 1)?,
                CARD,
                line_num,
                "HARMS",
            )?,
            "TSTAB" => bind_once(
                &mut tstab,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "TSTAB",
                    "a non-negative time in seconds",
                    |value| value >= 0.0,
                )?,
                CARD,
                line_num,
                "TSTAB",
            )?,
            "TSTABPERIODS" => bind_once(
                &mut tstab_periods,
                card_count(stream, line_num, params, CARD, "TSTABPERIODS", 0)?,
                CARD,
                line_num,
                "TSTABPERIODS",
            )?,
            "MAXITER" => bind_once(
                &mut max_iterations,
                card_count(stream, line_num, params, CARD, "MAXITER", 1)?,
                CARD,
                line_num,
                "MAXITER",
            )?,
            "TOL" => bind_once(
                &mut tolerance,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "TOL",
                    "a positive relative tolerance",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "TOL",
            )?,
            "ABSTOL" => bind_once(
                &mut abstol,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "ABSTOL",
                    "a positive absolute tolerance",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "ABSTOL",
            )?,
            "DAMPING" => bind_once(
                &mut damping,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "DAMPING",
                    "a Newton damping factor in [0.1, 1.0]",
                    |value| (0.1..=1.0).contains(&value),
                )?,
                CARD,
                line_num,
                "DAMPING",
            )?,
            "MAXPERIODCHANGE" => bind_once(
                &mut max_period_change,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "MAXPERIODCHANGE",
                    "a positive relative period bound",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "MAXPERIODCHANGE",
            )?,
            "POINTS" => bind_once(
                &mut points,
                card_count(stream, line_num, params, CARD, "POINTS", 16)?,
                CARD,
                line_num,
                "POINTS",
            )?,
            "METHOD" => {
                let spelling = card_name(stream, line_num, CARD, "METHOD")?;
                let decoded = crate::numerics::integration::parse_integration_method(&spelling)
                    .ok_or_else(|| {
                        card_error(
                            CARD,
                            line_num,
                            AnalysisCardIssue::InvalidChoice {
                                field: "METHOD",
                                value: spelling.clone(),
                                expected: "TRAP, GEAR, EULER or TRAPGEAR",
                            },
                        )
                    })?;
                bind_once(&mut method, decoded, CARD, line_num, "METHOD")?
            }
            "VERBOSE" => bind_once(
                &mut verbose,
                card_bool(stream, line_num, CARD, "VERBOSE")?,
                CARD,
                line_num,
                "VERBOSE",
            )?,
            _ => {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }

    if fund.is_some() && period_guess.is_some() {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::ConflictingFields {
                first: "FUND",
                second: "PERIODGUESS",
            },
        ));
    }

    if !positional {
        let is_autonomous = autonomous.unwrap_or(false) || oscillator_node.is_some();
        if autonomous == Some(false) && oscillator_node.is_some() {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::ConflictingFields {
                    first: "OSCNODE",
                    second: "AUTONOMOUS=FALSE",
                },
            ));
        }
        card = if is_autonomous {
            let mut card = PssCard::autonomous();
            if let Some(period) = period_guess {
                card.period_guess = period;
                card.fundamental_freq = 1.0 / period;
            } else if let Some(frequency) = fund {
                card.period_guess = 1.0 / frequency;
                card.fundamental_freq = frequency;
            }
            card
        } else {
            if period_guess.is_some() {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::ConflictingFields {
                        first: "PERIODGUESS",
                        second: "the driven form; author AUTONOMOUS=TRUE",
                    },
                ));
            }
            let Some(frequency) = fund else {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::MissingField { field: "FUND" },
                ));
            };
            PssCard::driven(frequency)
        };
        card.auto_period = is_autonomous;
        card.oscillator_node = oscillator_node;
    }

    if let Some(value) = harmonics {
        card.num_harmonics = value;
    }
    if let Some(value) = tstab {
        card.tstab = value;
    }
    if let Some(value) = tstab_periods {
        card.tstab_periods = value;
    }
    if let Some(value) = max_iterations {
        card.max_iterations = value;
    }
    if let Some(value) = tolerance {
        card.tolerance = value;
    }
    if let Some(value) = abstol {
        card.abstol = value;
    }
    if let Some(value) = damping {
        card.damping_factor = value;
    }
    if let Some(value) = max_period_change {
        card.max_period_change = value;
    }
    if let Some(value) = points {
        card.points_per_period = value;
    }
    if let Some(value) = method {
        card.integration_method = Some(value);
    }
    if let Some(value) = verbose {
        card.verbose = value;
    }

    // Both remaining rules span two fields, so they cannot be checked while
    // reading one. Every other constraint the shooting configuration states is
    // per-field and was enforced as each field was read.
    if card
        .num_harmonics
        .checked_mul(2)
        .is_none_or(|samples| samples > card.points_per_period)
    {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::InvalidNumber {
                field: "POINTS",
                value: card.points_per_period as Value,
                expected: "at least twice HARMS, so the retained harmonics do not alias",
            },
        ));
    }
    if !card.effective_tstab().is_finite() {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::InvalidNumber {
                field: "TSTABPERIODS",
                value: card.tstab_periods as Value,
                expected: "small enough that TSTABPERIODS periods is a finite time",
            },
        ));
    }

    Ok(AnalysisCommand::Pss(Box::new(card)))
}

/// Diagnose the ngspice `.pss` tail fields RSpice cannot honour.
fn unhonourable_pss_tail(stream: &TokenStream, line_num: usize, positional: bool) -> ParseError {
    match &stream.peek().kind {
        // Only the positional form has a seventh field, so only there is a
        // stray number ngspice's steady coefficient rather than a typo.
        TokenKind::Number(_) if positional => card_error(
            AnalysisCard::Pss,
            line_num,
            AnalysisCardIssue::UnhonourableField {
                field: "steadycoeff",
                detail: "the shooting solver converges on a relative periodicity norm, \
                         not an ngspice per-node steady coefficient; author TOL= and ABSTOL= instead",
            },
        ),
        TokenKind::Ident(name) if name.eq_ignore_ascii_case("uic") => card_error(
            AnalysisCard::Pss,
            line_num,
            AnalysisCardIssue::UnhonourableField {
                field: "uic",
                detail: "the shooting solver always starts its stabilization run from the \
                         operating point; author TSTAB= or TSTABPERIODS= instead",
            },
        ),
        _ => card_error(
            AnalysisCard::Pss,
            line_num,
            AnalysisCardIssue::TrailingToken {
                token: stream.peek().lexeme.clone(),
            },
        ),
    }
}

//=============================================================================
// .PAC
//=============================================================================

/// Parse `.PAC DEC|LIN|OCT np fstart fstop KEY=VALUE ...`.
///
/// `INPUT=` is required and `OUT=` is not: the run reports every node's
/// sidebands, and an output names where the conversion matrix is read.
pub(super) fn parse_pac_command(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<AnalysisCommand, ParseError> {
    const CARD: AnalysisCard = AnalysisCard::Pac;

    let sweep = card_sweep(stream, line_num, params, CARD)?;

    let mut input_source = None;
    let mut output = None;
    let mut max_sideband = None;
    let mut sideband_min = None;
    let mut sideband_max = None;
    let mut reltol = None;
    let mut abstol = None;
    let mut pac_magnitude = None;
    let mut include_dc = None;
    let mut source = None;
    let mut relative = None;
    let mut relative_harmonic = None;

    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        let Some(keyword) = take_keyword(stream) else {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::TrailingToken {
                    token: stream.peek().lexeme.clone(),
                },
            ));
        };
        match keyword.as_str() {
            "INPUT" => bind_once(
                &mut input_source,
                card_name(stream, line_num, CARD, "INPUT")?,
                CARD,
                line_num,
                "INPUT",
            )?,
            "OUT" => bind_once(
                &mut output,
                card_output_probe(stream, line_num, CARD)?,
                CARD,
                line_num,
                "OUT",
            )?,
            "SWEEPTYPE" => {
                let value = card_name(stream, line_num, CARD, "SWEEPTYPE")?;
                let is_relative = match value.to_ascii_uppercase().as_str() {
                    "ABSOLUTE" => false,
                    "RELATIVE" => true,
                    _ => {
                        return Err(card_error(
                            CARD,
                            line_num,
                            AnalysisCardIssue::InvalidChoice {
                                field: "SWEEPTYPE",
                                value,
                                expected: "ABSOLUTE or RELATIVE",
                            },
                        ));
                    }
                };
                bind_once(&mut relative, is_relative, CARD, line_num, "SWEEPTYPE")?;
            }
            "RELHARMNUM" => bind_once(
                &mut relative_harmonic,
                card_signed(stream, line_num, params, CARD, "RELHARMNUM", 0)?.unsigned_abs(),
                CARD,
                line_num,
                "RELHARMNUM",
            )?,
            // A zero span measures the central conversion channel.
            "MAXSIDEBAND" => bind_once(
                &mut max_sideband,
                card_signed(stream, line_num, params, CARD, "MAXSIDEBAND", 0)?,
                CARD,
                line_num,
                "MAXSIDEBAND",
            )?,
            "SIDEBANDMIN" => bind_once(
                &mut sideband_min,
                card_signed(stream, line_num, params, CARD, "SIDEBANDMIN", i32::MIN)?,
                CARD,
                line_num,
                "SIDEBANDMIN",
            )?,
            "SIDEBANDMAX" => bind_once(
                &mut sideband_max,
                card_signed(stream, line_num, params, CARD, "SIDEBANDMAX", i32::MIN)?,
                CARD,
                line_num,
                "SIDEBANDMAX",
            )?,
            "RELTOL" => bind_once(
                &mut reltol,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "RELTOL",
                    "a positive relative tolerance",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "RELTOL",
            )?,
            "ABSTOL" => bind_once(
                &mut abstol,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "ABSTOL",
                    "a positive absolute tolerance",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "ABSTOL",
            )?,
            "PACMAG" => bind_once(
                &mut pac_magnitude,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "PACMAG",
                    "a positive small-signal drive amplitude",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "PACMAG",
            )?,
            "INCLUDEDC" => bind_once(
                &mut include_dc,
                card_bool(stream, line_num, CARD, "INCLUDEDC")?,
                CARD,
                line_num,
                "INCLUDEDC",
            )?,
            "FROM" => bind_once(
                &mut source,
                card_source_selector(stream, line_num, CARD)?,
                CARD,
                line_num,
                "FROM",
            )?,
            _ => {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }

    if max_sideband.is_some() && (sideband_min.is_some() || sideband_max.is_some()) {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::ConflictingFields {
                first: "MAXSIDEBAND",
                second: "SIDEBANDMIN/SIDEBANDMAX",
            },
        ));
    }
    let Some(input_source) = input_source else {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::MissingField { field: "INPUT" },
        ));
    };
    // `OUT=` is optional: every node's sideband spectra are reported either
    // way, as Spectre's pac reports them, and a named output adds the
    // conversion matrix read there.
    let (output_node, output_ref) = match output {
        Some((node, reference)) => (Some(node), reference),
        None => (None, None),
    };

    let (sideband_min, sideband_max) = match max_sideband {
        Some(bound) => (-bound, bound),
        None => (
            sideband_min.unwrap_or(PacCard::DEFAULT_SIDEBAND_MIN),
            sideband_max.unwrap_or(PacCard::DEFAULT_SIDEBAND_MAX),
        ),
    };
    if sideband_min > sideband_max {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::ConflictingFields {
                first: "SIDEBANDMIN",
                second: "SIDEBANDMAX",
            },
        ));
    }

    // A relative sweep counts from the first harmonic unless it names
    // another; a harmonic named for an absolute sweep would be dropped.
    let relative_harmonic = match (relative.unwrap_or(false), relative_harmonic) {
        (true, harmonic) => Some(harmonic.unwrap_or(1)),
        (false, None) => None,
        (false, Some(_)) => {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::RequiresSetting {
                    field: "RELHARMNUM",
                    setting: "SWEEPTYPE=RELATIVE",
                },
            ));
        }
    };

    let include_dc = include_dc.unwrap_or(PacCard::DEFAULT_INCLUDE_DC);
    // A card that both withholds sideband zero and analyses no other sideband
    // states a run with nothing to publish, so it is refused where it is
    // written rather than at the end of a solve.
    if !include_dc && sideband_min == 0 && sideband_max == 0 {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::ConflictingFields {
                first: "INCLUDEDC",
                second: "MAXSIDEBAND",
            },
        ));
    }

    Ok(AnalysisCommand::Pac(Box::new(PacCard {
        sweep,
        input_source: input_source.to_ascii_uppercase(),
        output_node: output_node.map(|node| node.to_ascii_uppercase()),
        output_ref: output_ref.map(|node| node.to_ascii_uppercase()),
        sideband_min,
        sideband_max,
        reltol: reltol.unwrap_or(PacCard::DEFAULT_RELTOL),
        abstol: abstol.unwrap_or(PacCard::DEFAULT_ABSTOL),
        pac_magnitude: pac_magnitude.unwrap_or(PacCard::DEFAULT_PAC_MAGNITUDE),
        include_dc,
        source: source.unwrap_or_default(),
        relative_harmonic,
    })))
}

//=============================================================================
// .PXF
//=============================================================================

/// Parse `.PXF DEC|LIN|OCT np fstart fstop KEY=VALUE ...`.
///
/// Two forms share the card. `INPUT=` reads one conversion path: the sweep
/// is the offset grid `.PAC` sweeps, because that run is one element of the
/// conversion matrix a `.PAC` solve fills. `SOURCES=` reads every source at
/// every input sideband into one output read at the swept frequency, as
/// Spectre's pxf and hbxf do, so the keywords that place a single path
/// (`INPUTSIDEBAND=`, `OUTSIDEBAND=`) are refused there, and the ones only
/// that form reads (`SIDEBANDS=`, `SWEEPTYPE=`, `RELHARMNUM=`, `FREQAXIS=`,
/// `OUT=I(...)`) are refused on a single path.
///
/// `RELTOL=`/`ABSTOL=` follow `.PAC`: they govern the periodic operating
/// point, and the Studio's writer omits them because its Solver options
/// channel owns them.
pub(super) fn parse_pxf_command(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<AnalysisCommand, ParseError> {
    const CARD: AnalysisCard = AnalysisCard::Pxf;

    let sweep = card_sweep(stream, line_num, params, CARD)?;

    let mut input_source = None;
    let mut input_sideband = None;
    let mut output = None;
    let mut output_sideband = None;
    let mut max_sideband = None;
    let mut reltol = None;
    let mut abstol = None;
    let mut source = None;
    let mut sources = None;
    let mut listed_sidebands: Option<Vec<i32>> = None;
    let mut relative = None;
    let mut relative_harmonic = None;
    let mut frequency_axis = None;

    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        let Some(keyword) = take_keyword(stream) else {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::TrailingToken {
                    token: stream.peek().lexeme.clone(),
                },
            ));
        };
        match keyword.as_str() {
            "INPUT" => bind_once(
                &mut input_source,
                card_name(stream, line_num, CARD, "INPUT")?,
                CARD,
                line_num,
                "INPUT",
            )?,
            "OUT" => bind_once(
                &mut output,
                pxf_output(stream, line_num)?,
                CARD,
                line_num,
                "OUT",
            )?,
            "SOURCES" => {
                let selected = if stream.check(&TokenKind::LParen) {
                    HbxfSources::Named(card_list(stream, line_num, CARD, |stream| {
                        card_name(stream, line_num, CARD, "SOURCES")
                            .map(|name| name.to_ascii_uppercase())
                    })?)
                } else {
                    let value = card_name(stream, line_num, CARD, "SOURCES")?;
                    if !value.eq_ignore_ascii_case("ALL") {
                        return Err(card_error(
                            CARD,
                            line_num,
                            AnalysisCardIssue::InvalidChoice {
                                field: "SOURCES",
                                value,
                                expected: "ALL or a parenthesized list of source names",
                            },
                        ));
                    }
                    HbxfSources::All
                };
                bind_once(&mut sources, selected, CARD, line_num, "SOURCES")?;
            }
            "SIDEBANDS" => bind_once(
                &mut listed_sidebands,
                card_list(stream, line_num, CARD, |stream| {
                    card_signed(stream, line_num, params, CARD, "SIDEBANDS", i32::MIN)
                })?,
                CARD,
                line_num,
                "SIDEBANDS",
            )?,
            "SWEEPTYPE" => {
                let value = card_choice(
                    stream,
                    line_num,
                    CARD,
                    "SWEEPTYPE",
                    &["ABSOLUTE", "RELATIVE"],
                )?;
                bind_once(
                    &mut relative,
                    value == "RELATIVE",
                    CARD,
                    line_num,
                    "SWEEPTYPE",
                )?;
            }
            "RELHARMNUM" => bind_once(
                &mut relative_harmonic,
                card_signed(stream, line_num, params, CARD, "RELHARMNUM", 0)?.unsigned_abs(),
                CARD,
                line_num,
                "RELHARMNUM",
            )?,
            "FREQAXIS" => {
                let value =
                    card_choice(stream, line_num, CARD, "FREQAXIS", &["ABSIN", "IN", "OUT"])?;
                let axis = match value.as_str() {
                    "IN" => HbxfFrequencyAxis::Input,
                    "OUT" => HbxfFrequencyAxis::Output,
                    _ => HbxfFrequencyAxis::AbsoluteInput,
                };
                bind_once(&mut frequency_axis, axis, CARD, line_num, "FREQAXIS")?;
            }
            "INPUTSIDEBAND" => bind_once(
                &mut input_sideband,
                card_signed(stream, line_num, params, CARD, "INPUTSIDEBAND", i32::MIN)?,
                CARD,
                line_num,
                "INPUTSIDEBAND",
            )?,
            "OUTSIDEBAND" => bind_once(
                &mut output_sideband,
                card_signed(stream, line_num, params, CARD, "OUTSIDEBAND", i32::MIN)?,
                CARD,
                line_num,
                "OUTSIDEBAND",
            )?,
            // Zero is admissible, as it is for `.PAC`: a `.PXF` reading
            // sideband 0 to sideband 0 is the ordinary small-signal response
            // at the drive frequency, with no conversion at all.
            "MAXSIDEBAND" => bind_once(
                &mut max_sideband,
                card_signed(stream, line_num, params, CARD, "MAXSIDEBAND", 0)?,
                CARD,
                line_num,
                "MAXSIDEBAND",
            )?,
            "RELTOL" => bind_once(
                &mut reltol,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "RELTOL",
                    "a positive relative tolerance",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "RELTOL",
            )?,
            "ABSTOL" => bind_once(
                &mut abstol,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "ABSTOL",
                    "a positive absolute tolerance",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "ABSTOL",
            )?,
            "FROM" => bind_once(
                &mut source,
                card_source_selector(stream, line_num, CARD)?,
                CARD,
                line_num,
                "FROM",
            )?,
            _ => {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }

    let Some(output) = output else {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::MissingField { field: "OUT" },
        ));
    };
    if let HbxfOutput::Voltage {
        node,
        reference: Some(reference),
    } = &output
        && reference.eq_ignore_ascii_case(node)
    {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::ConflictingFields {
                first: "OUT node",
                second: "OUT reference",
            },
        ));
    }
    let reltol = reltol.unwrap_or(PxfCard::DEFAULT_RELTOL);
    let abstol = abstol.unwrap_or(PxfCard::DEFAULT_ABSTOL);
    let source = source.unwrap_or_default();

    if let Some(sources) = sources {
        if input_source.is_some() {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::ConflictingFields {
                    first: "SOURCES",
                    second: "INPUT",
                },
            ));
        }
        for (field, given) in [
            ("INPUTSIDEBAND", input_sideband.is_some()),
            ("OUTSIDEBAND", output_sideband.is_some()),
        ] {
            if given {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::Inapplicable {
                        field,
                        reason: "does not apply with SOURCES=, which reads every input sideband \
                                 into the output at the swept frequency; remove it, and state an \
                                 output harmonic with SWEEPTYPE=RELATIVE and RELHARMNUM= instead",
                    },
                ));
            }
        }
        if let HbxfSources::Named(names) = &sources {
            let mut sorted = names.iter().collect::<Vec<_>>();
            sorted.sort_unstable();
            if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::Inapplicable {
                        field: "SOURCES",
                        reason: "names a source more than once; list each source once",
                    },
                ));
            }
        }
        let sidebands = match (max_sideband, listed_sidebands) {
            (Some(_), Some(_)) => {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::ConflictingFields {
                        first: "MAXSIDEBAND",
                        second: "SIDEBANDS",
                    },
                ));
            }
            (Some(bound), None) => HbxfSidebands::Max(bound.unsigned_abs()),
            (None, Some(mut listed)) => {
                listed.sort_unstable();
                if listed.windows(2).any(|pair| pair[0] == pair[1]) {
                    return Err(card_error(
                        CARD,
                        line_num,
                        AnalysisCardIssue::Inapplicable {
                            field: "SIDEBANDS",
                            reason: "names a sideband more than once; list each sideband once",
                        },
                    ));
                }
                HbxfSidebands::Listed(listed)
            }
            (None, None) => HbxfSidebands::Widest,
        };
        let relative_harmonic = match (relative.unwrap_or(false), relative_harmonic) {
            (true, harmonic) => Some(harmonic.unwrap_or(1)),
            (false, None) => None,
            (false, Some(_)) => {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::RequiresSetting {
                        field: "RELHARMNUM",
                        setting: "SWEEPTYPE=RELATIVE",
                    },
                ));
            }
        };
        return Ok(AnalysisCommand::Hbxf(Box::new(HbxfCard {
            sweep,
            output,
            sources,
            sidebands,
            relative_harmonic,
            frequency_axis: frequency_axis.unwrap_or_default(),
            reltol,
            abstol,
            source,
        })));
    }

    // The keywords only the every-source form reads.
    for (field, given) in [
        ("SIDEBANDS", listed_sidebands.is_some()),
        ("SWEEPTYPE", relative.is_some()),
        ("RELHARMNUM", relative_harmonic.is_some()),
        ("FREQAXIS", frequency_axis.is_some()),
        ("OUT=I(...)", matches!(output, HbxfOutput::Current { .. })),
    ] {
        if given {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::RequiresSetting {
                    field,
                    setting: "SOURCES=",
                },
            ));
        }
    }
    let Some(input_source) = input_source else {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::MissingField { field: "INPUT" },
        ));
    };
    let HbxfOutput::Voltage {
        node: output_node,
        reference: output_ref,
    } = output
    else {
        unreachable!("a current output was refused above");
    };

    let input_sideband = input_sideband.unwrap_or(PxfCard::DEFAULT_INPUT_SIDEBAND);
    let output_sideband = output_sideband.unwrap_or(PxfCard::DEFAULT_OUTPUT_SIDEBAND);
    let max_sideband = max_sideband.unwrap_or(PxfCard::DEFAULT_MAX_SIDEBAND);
    // A card that states a conversion depth and then measures outside it
    // contradicts itself: the transfer it names is not an element the solve it
    // asked for would contain. Refused where it is written rather than widened
    // silently, which is also what the studio's reader does with the same line.
    for (field, sideband) in [
        ("INPUTSIDEBAND", input_sideband),
        ("OUTSIDEBAND", output_sideband),
    ] {
        if sideband.saturating_abs() > max_sideband {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::ConflictingFields {
                    first: field,
                    second: "MAXSIDEBAND",
                },
            ));
        }
    }

    Ok(AnalysisCommand::Pxf(Box::new(PxfCard {
        sweep,
        input_source: input_source.to_ascii_uppercase(),
        input_sideband,
        output_node,
        output_ref,
        output_sideband,
        max_sideband,
        reltol,
        abstol,
        source,
    })))
}

/// Read `.PXF`'s `OUT=`: `V(node[,ref])`, a bare node, or `I(Vname)` for the
/// current through a voltage source. Names are upper-cased as every periodic
/// card stores them.
fn pxf_output(stream: &mut TokenStream, line: usize) -> Result<HbxfOutput, ParseError> {
    const CARD: AnalysisCard = AnalysisCard::Pxf;
    let current = matches!(&stream.peek().kind, TokenKind::Ident(name) if name.eq_ignore_ascii_case("I"))
        && stream.peek_n(1).kind == TokenKind::LParen;
    if !current {
        let (node, reference) = card_output_probe(stream, line, CARD)?;
        return Ok(HbxfOutput::Voltage {
            node: node.to_ascii_uppercase(),
            reference: reference.map(|reference| reference.to_ascii_uppercase()),
        });
    }
    stream.advance();
    stream.advance();
    let source = card_name(stream, line, CARD, "OUT")?;
    if !stream.consume(&TokenKind::RParen) {
        return Err(card_error(
            CARD,
            line,
            AnalysisCardIssue::InvalidChoice {
                field: "OUT",
                value: stream.peek().lexeme.clone(),
                expected: "V(node), V(node,ref), a bare node name or I(Vname)",
            },
        ));
    }
    Ok(HbxfOutput::Current {
        source: source.to_ascii_uppercase(),
    })
}

//=============================================================================
// .PNOISE
//=============================================================================

/// Default folded sideband bound, matching the direct periodic-noise API.
const PNOISE_DEFAULT_MAX_SIDEBAND: i32 = 6;

/// Parse `.PNOISE DEC|LIN|OCT np fstart fstop KEY=VALUE ...`.
///
/// The sweep is the offset-frequency grid; the folded sideband bound and the
/// output probe follow the driven periodic-noise entry point.
pub(super) fn parse_pnoise_command(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<AnalysisCommand, ParseError> {
    const CARD: AnalysisCard = AnalysisCard::Pnoise;

    let sweep = card_sweep(stream, line_num, params, CARD)?;

    let mut sampling = sampling::SamplingFields::default();

    let mut output = None;
    let mut input_source = None;
    let mut max_sideband = None;
    let mut input_sideband = None;
    let mut output_sideband = None;
    let mut noise_reference = None;
    let mut integrated_noise = None;
    let mut noise_summary = None;
    let mut source = None;

    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        let Some(keyword) = take_keyword(stream) else {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::TrailingToken {
                    token: stream.peek().lexeme.clone(),
                },
            ));
        };
        if sampling.read(&keyword, stream, line_num, params)? {
            continue;
        }
        match keyword.as_str() {
            "OUT" => bind_once(
                &mut output,
                card_output_probe(stream, line_num, CARD)?,
                CARD,
                line_num,
                "OUT",
            )?,
            "INPUT" => bind_once(
                &mut input_source,
                card_name(stream, line_num, CARD, "INPUT")?,
                CARD,
                line_num,
                "INPUT",
            )?,
            "MAXSIDEBAND" => bind_once(
                &mut max_sideband,
                card_signed(stream, line_num, params, CARD, "MAXSIDEBAND", 0)?,
                CARD,
                line_num,
                "MAXSIDEBAND",
            )?,
            "INPUTSIDEBAND" => bind_once(
                &mut input_sideband,
                card_signed(stream, line_num, params, CARD, "INPUTSIDEBAND", i32::MIN)?,
                CARD,
                line_num,
                "INPUTSIDEBAND",
            )?,
            "OUTSIDEBAND" => bind_once(
                &mut output_sideband,
                card_signed(stream, line_num, params, CARD, "OUTSIDEBAND", i32::MIN)?,
                CARD,
                line_num,
                "OUTSIDEBAND",
            )?,
            "NOISEREF" => bind_once(
                &mut noise_reference,
                card_noise_reference(stream, line_num, CARD)?,
                CARD,
                line_num,
                "NOISEREF",
            )?,
            "INTEGRATEDNOISE" => bind_once(
                &mut integrated_noise,
                card_bool(stream, line_num, CARD, "INTEGRATEDNOISE")?,
                CARD,
                line_num,
                "INTEGRATEDNOISE",
            )?,
            "NOISESUMMARY" => bind_once(
                &mut noise_summary,
                card_bool(stream, line_num, CARD, "NOISESUMMARY")?,
                CARD,
                line_num,
                "NOISESUMMARY",
            )?,
            "FROM" => bind_once(
                &mut source,
                card_source_selector(stream, line_num, CARD)?,
                CARD,
                line_num,
                "FROM",
            )?,
            _ => {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }

    let Some((output_node, reference_node)) = output else {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::MissingField { field: "OUT" },
        ));
    };

    // `INPUT=` on its own asked for input-referred noise before `NOISEREF=`
    // existed, and still does; `NOISEREF=` states the same thing outright.
    // The two must agree, so a card that names a source and then measures
    // something else is refused rather than quietly dropping the source.
    let noise_reference = match (noise_reference, input_source.is_some()) {
        (Some(PnoiseReference::Input), false) => {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::MissingField { field: "INPUT" },
            ));
        }
        (Some(reference), true) if reference != PnoiseReference::Input => {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::ConflictingFields {
                    first: "NOISEREF",
                    second: "INPUT",
                },
            ));
        }
        (Some(reference), _) => reference,
        (None, true) => PnoiseReference::Input,
        (None, false) => PnoiseReference::default(),
    };

    let max_sideband = max_sideband.unwrap_or(PNOISE_DEFAULT_MAX_SIDEBAND);
    let input_sideband = input_sideband.unwrap_or(0);
    let output_sideband = output_sideband.unwrap_or(0);
    for (field, sideband) in [
        ("INPUTSIDEBAND", input_sideband),
        ("OUTSIDEBAND", output_sideband),
    ] {
        if sideband.unsigned_abs() > max_sideband as u32 {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::ConflictingFields {
                    first: field,
                    second: "MAXSIDEBAND",
                },
            ));
        }
    }
    if input_sideband != 0 && noise_reference != PnoiseReference::Input {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::ConflictingFields {
                first: "INPUTSIDEBAND",
                second: "NOISEREF",
            },
        ));
    }
    if output_sideband != 0 && noise_reference == PnoiseReference::Phase {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::ConflictingFields {
                first: "OUTSIDEBAND",
                second: "NOISEREF",
            },
        ));
    }
    let sampling = sampling.build(line_num)?;
    if sampling.is_some() && (noise_reference == PnoiseReference::Phase || output_sideband != 0) {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::ConflictingFields {
                first: "SAMPLING",
                second: "NOISEREF=PHASE or OUTSIDEBAND",
            },
        ));
    }
    Ok(AnalysisCommand::Pnoise(Box::new(PnoiseCard {
        sampling,
        input_sideband,
        output_sideband,
        sweep,
        output_node: output_node.to_ascii_uppercase(),
        reference_node: reference_node.map(|node| node.to_ascii_uppercase()),
        input_source: input_source.map(|name| name.to_ascii_uppercase()),
        max_sideband,
        noise_reference,
        integrated_noise: integrated_noise.unwrap_or(PnoiseCard::DEFAULT_INTEGRATED_NOISE),
        noise_summary: noise_summary.unwrap_or(PnoiseCard::DEFAULT_NOISE_SUMMARY),
        source: source.unwrap_or_default(),
    })))
}

//=============================================================================
// .PSTB
//=============================================================================

/// Parse `.PSTB PROBE=<instance> KEY=VALUE ...`.
///
/// There is no sweep and no `FROM=`. The study is the Floquet spectrum of one
/// monodromy matrix, and only a shooting `.PSS` produces one, so the carrier is
/// not a choice the card gets to make; a deck whose only carrier is `.HB` is
/// refused when it is planned.
///
/// The key set and every default is what the Studio's `.PSTB` dialog writes
/// and its manual-deck reader already applies, so a line authored in the GUI
/// parses here unchanged.
pub(super) fn parse_pstb_command(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<AnalysisCommand, ParseError> {
    const CARD: AnalysisCard = AnalysisCard::Pstb;

    let mut probe_instance = None;
    let mut max_harmonics = None;
    let mut retired_multiplier_count = None;
    let mut stability_threshold = None;
    let mut detect_subharmonics = None;
    let mut retired_eigenvalue_tolerance = None;

    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        let Some(keyword) = take_keyword(stream) else {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::TrailingToken {
                    token: stream.peek().lexeme.clone(),
                },
            ));
        };
        match keyword.as_str() {
            "PROBE" => bind_once(
                &mut probe_instance,
                card_name(stream, line_num, CARD, "PROBE")?,
                CARD,
                line_num,
                "PROBE",
            )?,
            "MAXHARM" => bind_once(
                &mut max_harmonics,
                card_count(stream, line_num, params, CARD, "MAXHARM", 1)?,
                CARD,
                line_num,
                "MAXHARM",
            )?,
            // Retired. The spectrum is always published whole, and a count
            // only ever trimmed the Studio's plots. Every line the Studio
            // wrote states it, so it is still read and checked, then dropped.
            "NMULTS" => bind_once(
                &mut retired_multiplier_count,
                card_count(stream, line_num, params, CARD, "NMULTS", 1)?,
                CARD,
                line_num,
                "NMULTS",
            )?,
            // At least one. The physical boundary is `|lambda| = 1`, and a
            // threshold below it would call a mode that sits exactly on the
            // unit circle unstable while the analyzer refuses the run outright.
            "STABILITYTHRESHOLD" => bind_once(
                &mut stability_threshold,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "STABILITYTHRESHOLD",
                    "a magnitude of at least one",
                    |value| value >= 1.0,
                )?,
                CARD,
                line_num,
                "STABILITYTHRESHOLD",
            )?,
            "DETECTSUBHARMONICS" => bind_once(
                &mut detect_subharmonics,
                card_bool(stream, line_num, CARD, "DETECTSUBHARMONICS")?,
                CARD,
                line_num,
                "DETECTSUBHARMONICS",
            )?,
            // Retired. The Floquet spectrum comes from a direct Schur solve
            // whose residual bound is derived from the matrix order, so a
            // tolerance has nothing to set. Every line the Studio wrote
            // states it, so it is still read and checked, then dropped.
            "EIGENTOL" => bind_once(
                &mut retired_eigenvalue_tolerance,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "EIGENTOL",
                    "a positive tolerance",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "EIGENTOL",
            )?,
            _ => {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }

    let Some(probe_instance) = probe_instance else {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::MissingField { field: "PROBE" },
        ));
    };

    Ok(AnalysisCommand::Pstb(Box::new(PstbCard {
        probe_instance: probe_instance.to_ascii_uppercase(),
        max_harmonics: max_harmonics.unwrap_or(PstbCard::DEFAULT_MAX_HARMONICS),
        stability_threshold: stability_threshold.unwrap_or(PstbCard::DEFAULT_STABILITY_THRESHOLD),
        detect_subharmonics: detect_subharmonics.unwrap_or(PstbCard::DEFAULT_DETECT_SUBHARMONICS),
    })))
}

//=============================================================================
// .ENVELOPE
//=============================================================================

/// Divisor the continuation entry points use when no maximum step is authored.
const ENVELOPE_DEFAULT_STEP_DIVISOR: Value = 50.0;

/// Parse `.ENVELOPE TSTOP=<t> [MAXSTEP=<t>] [FREEZE=(<src>[,<src>...])]`.
pub(super) fn parse_envelope_command(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<AnalysisCommand, ParseError> {
    const CARD: AnalysisCard = AnalysisCard::Envelope;

    let mut duration = None;
    let mut max_step = None;
    let mut frozen_sources = None;

    loop {
        skip_commas(stream);
        if at_card_end(stream) {
            break;
        }
        let Some(keyword) = take_keyword(stream) else {
            return Err(card_error(
                CARD,
                line_num,
                AnalysisCardIssue::TrailingToken {
                    token: stream.peek().lexeme.clone(),
                },
            ));
        };
        match keyword.as_str() {
            "TSTOP" => bind_once(
                &mut duration,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "TSTOP",
                    "a positive continuation length in seconds",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "TSTOP",
            )?,
            "MAXSTEP" => bind_once(
                &mut max_step,
                card_number(
                    stream,
                    line_num,
                    params,
                    CARD,
                    "MAXSTEP",
                    "a positive timestep in seconds",
                    |value| value > 0.0,
                )?,
                CARD,
                line_num,
                "MAXSTEP",
            )?,
            "FREEZE" => bind_once(
                &mut frozen_sources,
                card_source_list(stream, line_num, CARD)?,
                CARD,
                line_num,
                "FREEZE",
            )?,
            _ => {
                return Err(card_error(
                    CARD,
                    line_num,
                    AnalysisCardIssue::UnknownKeyword { keyword },
                ));
            }
        }
    }

    let Some(duration) = duration else {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::MissingField { field: "TSTOP" },
        ));
    };
    let max_step = max_step.unwrap_or(duration / ENVELOPE_DEFAULT_STEP_DIVISOR);
    if !max_step.is_finite() || max_step <= 0.0 {
        return Err(card_error(
            CARD,
            line_num,
            AnalysisCardIssue::InvalidNumber {
                field: "MAXSTEP",
                value: max_step,
                expected: "a positive timestep in seconds",
            },
        ));
    }

    Ok(AnalysisCommand::Envelope(Box::new(EnvelopeCard {
        duration,
        max_step,
        frozen_sources: frozen_sources.unwrap_or_default(),
    })))
}

/// Read `(<name>[,<name>...])` or a single bare `<name>`.
fn card_source_list(
    stream: &mut TokenStream,
    line: usize,
    card: AnalysisCard,
) -> Result<Vec<String>, ParseError> {
    let mut names = Vec::new();
    if !stream.consume(&TokenKind::LParen) {
        names.push(card_name(stream, line, card, "FREEZE")?);
    } else {
        loop {
            names.push(card_name(stream, line, card, "FREEZE")?);
            if stream.consume(&TokenKind::RParen) {
                break;
            }
            if !stream.consume(&TokenKind::Comma) {
                return Err(card_error(
                    card,
                    line,
                    AnalysisCardIssue::TrailingToken {
                        token: stream.peek().lexeme.clone(),
                    },
                ));
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    for name in &names {
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(card_error(
                card,
                line,
                AnalysisCardIssue::InvalidName {
                    field: "FREEZE",
                    value: name.clone(),
                },
            ));
        }
    }
    Ok(names)
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use crate::netlist::{
        AnalysisCard, AnalysisCardIssue, AnalysisCommand, EnvelopeCard, FreqVariation, HbxfCard,
        HbxfFrequencyAxis, HbxfOutput, HbxfSidebands, HbxfSources, Netlist, PacCard, ParseError,
        PeriodicSourceSelector, PeriodicSweep, PnoiseCard, PnoiseReference, PssCard, PstbCard,
        PxfCard,
    };

    const CIRCUIT: &str = "periodic card parser\n\
                           V1 in 0 SIN(0 1 1G)\n\
                           R1 in out 1k\n\
                           C1 out 0 1p\n";

    fn deck(card: &str) -> String {
        format!("{CIRCUIT}{card}\n.END\n")
    }

    fn parse_one(card: &str) -> AnalysisCommand {
        let netlist = Netlist::parse(&deck(card)).expect("card parses");
        let mut analyses = netlist.analyses;
        assert_eq!(analyses.len(), 1, "expected one analysis: {analyses:?}");
        analyses.remove(0)
    }

    fn card_failure(card: &str) -> (AnalysisCard, usize, AnalysisCardIssue) {
        let error = Netlist::parse(&deck(card)).expect_err("malformed card must be refused");
        match error {
            ParseError::AnalysisCard(error) => (error.card, error.line, error.issue.clone()),
            other => panic!("expected a typed analysis-card error, got {other:?}"),
        }
    }

    fn pss(card: &str) -> Box<PssCard> {
        match parse_one(card) {
            AnalysisCommand::Pss(card) => card,
            other => panic!("expected .PSS, got {other:?}"),
        }
    }

    fn pac(card: &str) -> Box<PacCard> {
        let netlist = Netlist::parse(&deck(card)).expect("card parses");
        match netlist.analyses.into_iter().next_back() {
            Some(AnalysisCommand::Pac(card)) => card,
            other => panic!("expected .PAC, got {other:?}"),
        }
    }

    fn hbxf(card: &str) -> Box<HbxfCard> {
        let netlist = Netlist::parse(&deck(card)).expect("card parses");
        match netlist.analyses.into_iter().next_back() {
            Some(AnalysisCommand::Hbxf(card)) => card,
            other => panic!("expected an every-source .PXF, got {other:?}"),
        }
    }

    fn pxf(card: &str) -> Box<PxfCard> {
        let netlist = Netlist::parse(&deck(card)).expect("card parses");
        match netlist.analyses.into_iter().next_back() {
            Some(AnalysisCommand::Pxf(card)) => card,
            other => panic!("expected .PXF, got {other:?}"),
        }
    }

    fn pnoise(card: &str) -> Box<PnoiseCard> {
        let netlist = Netlist::parse(&deck(card)).expect("card parses");
        match netlist.analyses.into_iter().next_back() {
            Some(AnalysisCommand::Pnoise(card)) => card,
            other => panic!("expected .PNOISE, got {other:?}"),
        }
    }

    #[test]
    fn sampled_pnoise_card_accepts_all_controls_and_refuses_inapplicable_fields() {
        use crate::netlist::{PeriodicNoiseEdgeDirection, PeriodicNoiseSampling};
        let card = pnoise(
            ".pnoise dec 10 1 100 out=out sampling=delay threshold=0.3 direction=falling occurrence=2 phasetol=1u minslew=2k refout=V(clk,vss) refthreshold=0.7 refdirection=either refoccurrence=3 refphasetol=2u refminslew=3k periods=4",
        );
        let Some(PeriodicNoiseSampling::Delay {
            edge,
            reference_node,
            reference_ref,
            reference_edge,
            periods,
        }) = card.sampling
        else {
            panic!()
        };
        assert_eq!(edge.direction, PeriodicNoiseEdgeDirection::Falling);
        assert_eq!(edge.threshold_volts, 0.3);
        assert_eq!(edge.occurrence, 2);
        assert_eq!(edge.phase_tolerance_degrees, 1e-6);
        assert_eq!(edge.minimum_slew_volts_per_second, 2e3);
        assert_eq!(
            (reference_node.as_str(), reference_ref.as_deref()),
            ("CLK", Some("VSS"))
        );
        assert_eq!(reference_edge.direction, PeriodicNoiseEdgeDirection::Either);
        assert_eq!(reference_edge.threshold_volts, 0.7);
        assert_eq!(reference_edge.occurrence, 3);
        assert_eq!(reference_edge.phase_tolerance_degrees, 2e-6);
        assert_eq!(reference_edge.minimum_slew_volts_per_second, 3e3);
        assert_eq!(periods, 4);
        assert_eq!(
            pnoise(".pnoise dec 10 1 100 out=out sampling=phase samplephase=-37").sampling,
            Some(PeriodicNoiseSampling::Phase {
                phase_degrees: -37.0
            })
        );
        for options in [
            "samplephase=0",
            "threshold=0",
            "sampling=phase direction=rising",
            "sampling=edge samplephase=0",
            "sampling=edge periods=0",
            "sampling=delay",
            "sampling=phase sampling=edge",
            "sampling=edge threshold=0 threshold=1",
            "sampling=edge direction=up",
            "sampling=edge occurrence=0",
            "sampling=edge phasetol=2",
            "sampling=edge minslew=-1",
            "sampling=delay refout=clk periods=4294967296",
            "sampling=edge noiseref=phase",
            "sampling=phase outsideband=1",
        ] {
            card_failure(&format!(".pnoise dec 10 1 100 out=out {options}"));
        }
    }

    fn pstb(card: &str) -> Box<PstbCard> {
        let netlist = Netlist::parse(&deck(card)).expect("card parses");
        match netlist.analyses.into_iter().next_back() {
            Some(AnalysisCommand::Pstb(card)) => card,
            other => panic!("expected .PSTB, got {other:?}"),
        }
    }

    fn envelope(card: &str) -> Box<EnvelopeCard> {
        let netlist = Netlist::parse(&deck(card)).expect("card parses");
        match netlist.analyses.into_iter().next_back() {
            Some(AnalysisCommand::Envelope(card)) => card,
            other => panic!("expected .ENVELOPE, got {other:?}"),
        }
    }

    //-------------------------------------------------------------------------
    // .PSS
    //-------------------------------------------------------------------------

    #[test]
    fn pss_positional_form_binds_every_ngspice_field() {
        // ngspice's own oscillator card shape, minus the fields RSpice refuses.
        let card = pss(".pss 3.1e6 500e-6 out 256 10 50");
        assert_eq!(card.fundamental_freq, 3.1e6);
        assert_eq!(card.period_guess, 1.0 / 3.1e6);
        assert_eq!(card.tstab, 500e-6);
        assert_eq!(card.oscillator_node.as_deref(), Some("OUT"));
        assert_eq!(card.points_per_period, 256);
        assert_eq!(card.num_harmonics, 10);
        assert_eq!(card.max_iterations, 50);
        assert!(card.auto_period, "the positional form is autonomous");
        assert_eq!(
            card.tstab_periods,
            PssCard::DEFAULT_AUTONOMOUS_TSTAB_PERIODS
        );
    }

    #[test]
    fn pss_positional_form_accepts_rspice_only_keywords_after_the_fields() {
        let card = pss(".PSS 1e6 0 osc 512 8 40 TOL=1e-9 ABSTOL=1e-14 DAMPING=0.5 METHOD=GEAR");
        assert_eq!(card.tolerance, 1e-9);
        assert_eq!(card.abstol, 1e-14);
        assert_eq!(card.damping_factor, 0.5);
        assert_eq!(
            card.integration_method,
            Some(crate::numerics::integration::IntegrationMethod::Gear2)
        );
    }

    #[test]
    fn pss_keyword_form_defaults_every_optional_field() {
        assert_eq!(*pss(".PSS FUND=1G"), PssCard::driven(1.0e9));
    }

    #[test]
    fn pss_keyword_form_binds_every_configuration_field() {
        let card = pss(
            ".pss fund=2.5g harms=15 tstab=3n tstabperiods=7 maxiter=250 tol=1e-8 \
             abstol=1e-15 damping=0.75 maxperiodchange=0.25 points=1024 method=trap verbose=true",
        );
        assert_eq!(card.fundamental_freq, 2.5e9);
        assert_eq!(card.num_harmonics, 15);
        assert!(
            (card.tstab - 3e-9).abs() <= 1e-24,
            "tstab was {}",
            card.tstab
        );
        assert_eq!(card.tstab_periods, 7);
        assert_eq!(card.max_iterations, 250);
        assert_eq!(card.tolerance, 1e-8);
        assert_eq!(card.abstol, 1e-15);
        assert_eq!(card.damping_factor, 0.75);
        assert_eq!(card.max_period_change, 0.25);
        assert_eq!(card.points_per_period, 1024);
        assert_eq!(
            card.integration_method,
            Some(crate::numerics::integration::IntegrationMethod::Trapezoidal)
        );
        assert!(card.verbose);
        assert!(!card.auto_period);
    }

    #[test]
    fn pss_autonomous_keyword_form_seeds_the_period_from_its_guess() {
        let card = pss(".PSS AUTONOMOUS=TRUE PERIODGUESS=1n OSCNODE=OUT HARMS=12");
        assert!(card.auto_period);
        assert_eq!(card.period_guess, 1e-9);
        assert_eq!(card.fundamental_freq, 1.0 / 1e-9);
        assert_eq!(card.oscillator_node.as_deref(), Some("OUT"));
        assert_eq!(card.num_harmonics, 12);
        assert_eq!(
            card.tstab_periods,
            PssCard::DEFAULT_AUTONOMOUS_TSTAB_PERIODS
        );
    }

    #[test]
    fn pss_oscnode_alone_selects_period_detection() {
        assert!(pss(".PSS OSCNODE=out FUND=1G").auto_period);
    }

    #[test]
    fn pss_continuation_lines_join_into_one_card() {
        let source = format!("{CIRCUIT}.PSS FUND=1G\n+ HARMS=11\n+ TOL=1e-7\n.END\n");
        let netlist = Netlist::parse(&source).expect("continued .PSS parses");
        let [AnalysisCommand::Pss(card)] = netlist.analyses.as_slice() else {
            panic!("expected one .PSS, got {:?}", netlist.analyses);
        };
        assert_eq!(card.num_harmonics, 11);
        assert_eq!(card.tolerance, 1e-7);
    }

    #[test]
    fn pss_refuses_ngspice_fields_rspice_cannot_honour() {
        let (card, line, issue) = card_failure(".pss 3.1e6 500e-6 out 256 10 50 5e-3");
        assert_eq!(card, AnalysisCard::Pss);
        assert_eq!(line, 5);
        assert!(
            matches!(
                issue,
                AnalysisCardIssue::UnhonourableField {
                    field: "steadycoeff",
                    ..
                }
            ),
            "unexpected issue: {issue:?}"
        );

        let (_, _, issue) = card_failure(".pss 3.1e6 500e-6 out 256 10 50 uic");
        assert!(
            matches!(
                issue,
                AnalysisCardIssue::UnhonourableField { field: "uic", .. }
            ),
            "unexpected issue: {issue:?}"
        );
    }

    #[test]
    fn pss_refuses_missing_incomplete_and_duplicated_fields() {
        assert!(matches!(
            card_failure(".PSS").2,
            AnalysisCardIssue::MissingField { field: "FUND" }
        ));
        assert!(matches!(
            card_failure(".PSS HARMS=9").2,
            AnalysisCardIssue::MissingField { field: "FUND" }
        ));
        assert!(matches!(
            card_failure(".PSS 1e6 0 osc 512").2,
            AnalysisCardIssue::MissingField { field: "harms" }
        ));
        assert!(matches!(
            card_failure(".PSS FUND=1G HARMS=9 HARMS=11").2,
            AnalysisCardIssue::DuplicateKeyword { keyword: "HARMS" }
        ));
    }

    #[test]
    fn pss_refuses_unknown_keywords_and_trailing_tokens() {
        assert!(matches!(
            card_failure(".PSS FUND=1G ERRPRESET=conservative").2,
            AnalysisCardIssue::UnknownKeyword { ref keyword } if keyword == "ERRPRESET"
        ));
        assert!(matches!(
            card_failure(".PSS FUND=1G junk").2,
            AnalysisCardIssue::TrailingToken { ref token } if token == "junk"
        ));
        // A keyword without its value is a stray token, not a silent default.
        assert!(matches!(
            card_failure(".PSS FUND=1G HARMS").2,
            AnalysisCardIssue::TrailingToken { ref token } if token.eq_ignore_ascii_case("HARMS")
        ));
        // The keyword form has no seventh positional field, so a stray number
        // there is a typo rather than ngspice's steady coefficient.
        assert!(matches!(
            card_failure(".PSS FUND=1G 5e-3").2,
            AnalysisCardIssue::TrailingToken { .. }
        ));
        // `uic` is an ngspice spelling in either form.
        assert!(matches!(
            card_failure(".PSS FUND=1G uic").2,
            AnalysisCardIssue::UnhonourableField { field: "uic", .. }
        ));
    }

    #[test]
    fn pss_refuses_non_finite_and_out_of_range_numbers() {
        for (card, field) in [
            (".PSS FUND=-1G", "FUND"),
            (".PSS FUND=0", "FUND"),
            (".PSS FUND=1G TSTAB=-1n", "TSTAB"),
            (".PSS FUND=1G TOL=0", "TOL"),
            (".PSS FUND=1G ABSTOL=-1e-12", "ABSTOL"),
            (".PSS FUND=1G DAMPING=2", "DAMPING"),
            (".PSS FUND=1G HARMS=0", "HARMS"),
            (".PSS FUND=1G POINTS=8", "POINTS"),
            (".PSS FUND=1G MAXITER=0", "MAXITER"),
            (".PSS 1e6 0 osc 512 8 0", "sciter"),
        ] {
            let issue = card_failure(card).2;
            assert!(
                matches!(issue, AnalysisCardIssue::InvalidNumber { field: bad, .. } if bad == field),
                "expected {field} to be refused on '{card}', got {issue:?}"
            );
        }
    }

    #[test]
    fn pss_refuses_forms_that_would_bind_one_quantity_twice() {
        assert!(matches!(
            card_failure(".PSS FUND=1G PERIODGUESS=1n").2,
            AnalysisCardIssue::ConflictingFields {
                first: "FUND",
                second: "PERIODGUESS"
            }
        ));
        assert!(matches!(
            card_failure(".PSS OSCNODE=out AUTONOMOUS=FALSE").2,
            AnalysisCardIssue::ConflictingFields {
                first: "OSCNODE",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".PSS 1e6 0 osc 512 8 40 HARMS=9").2,
            AnalysisCardIssue::ConflictingFields {
                second: "HARMS",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".PSS PERIODGUESS=1n").2,
            AnalysisCardIssue::ConflictingFields {
                first: "PERIODGUESS",
                ..
            }
        ));
    }

    #[test]
    fn pss_refuses_a_harmonic_bandwidth_its_sampling_would_alias() {
        // Nine harmonics need at least eighteen samples per period, whether
        // the samples are authored or defaulted.
        assert!(matches!(
            card_failure(".PSS FUND=1G HARMS=9 POINTS=16").2,
            AnalysisCardIssue::InvalidNumber {
                field: "POINTS",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".PSS FUND=1G HARMS=200").2,
            AnalysisCardIssue::InvalidNumber {
                field: "POINTS",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".pss 1e6 0 osc 16 9 40").2,
            AnalysisCardIssue::InvalidNumber {
                field: "POINTS",
                ..
            }
        ));
    }

    #[test]
    fn pss_refuses_a_stabilization_window_that_is_not_a_finite_time() {
        assert!(matches!(
            card_failure(".PSS AUTONOMOUS=TRUE PERIODGUESS=1e300 TSTABPERIODS=1000000000000").2,
            AnalysisCardIssue::InvalidNumber {
                field: "TSTABPERIODS",
                ..
            }
        ));
    }

    #[test]
    fn pss_refuses_an_unknown_integration_method() {
        assert!(matches!(
            card_failure(".PSS FUND=1G METHOD=simpson").2,
            AnalysisCardIssue::InvalidChoice {
                field: "METHOD",
                ..
            }
        ));
    }

    //-------------------------------------------------------------------------
    // .PAC
    //-------------------------------------------------------------------------

    #[test]
    fn pac_defaults_every_optional_field() {
        let card = pac(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=V(out)");
        assert_eq!(card.sweep.variation, FreqVariation::Dec);
        assert_eq!(card.sweep.points, 10);
        assert_eq!(card.sweep.start_freq, 1.0e3);
        assert_eq!(card.sweep.stop_freq, 1.0e9);
        assert_eq!(card.sideband_min, PacCard::DEFAULT_SIDEBAND_MIN);
        assert_eq!(card.sideband_max, PacCard::DEFAULT_SIDEBAND_MAX);
        assert_eq!(card.reltol, PacCard::DEFAULT_RELTOL);
        assert_eq!(card.abstol, PacCard::DEFAULT_ABSTOL);
        assert_eq!(card.input_source, "VRF");
        assert_eq!(card.output_node.as_deref(), Some("OUT"));
        assert_eq!(card.output_ref, None);
        assert_eq!(card.pac_magnitude, PacCard::DEFAULT_PAC_MAGNITUDE);
        assert_eq!(card.include_dc, PacCard::DEFAULT_INCLUDE_DC);
        assert_eq!(card.source, PeriodicSourceSelector::Preceding);
    }

    #[test]
    fn pac_binds_the_drive_amplitude_and_the_sideband_zero_selection() {
        let card = pac(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out PACMAG=25m INCLUDEDC=no");
        assert!(
            (card.pac_magnitude - 25e-3).abs() <= 1e-18,
            "pacmag was {}",
            card.pac_magnitude
        );
        assert!(!card.include_dc);
    }

    #[test]
    fn pac_refuses_a_drive_amplitude_that_is_not_a_positive_number() {
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out PACMAG=0").2,
            AnalysisCardIssue::InvalidNumber {
                field: "PACMAG",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out PACMAG=-1").2,
            AnalysisCardIssue::InvalidNumber {
                field: "PACMAG",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out PACMAG=1 PACMAG=2").2,
            AnalysisCardIssue::DuplicateKeyword { keyword: "PACMAG" }
        ));
    }

    #[test]
    fn pac_refuses_withholding_the_only_sideband_it_analyses() {
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out MAXSIDEBAND=0 INCLUDEDC=NO")
                .2,
            AnalysisCardIssue::ConflictingFields {
                first: "INCLUDEDC",
                second: "MAXSIDEBAND"
            }
        ));
        // One other sideband is enough for the card to publish something.
        assert!(
            !pac(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out MAXSIDEBAND=1 INCLUDEDC=NO")
                .include_dc
        );
    }

    #[test]
    fn pac_sweeps_relative_to_the_first_harmonic_unless_it_names_another() {
        let card = |keywords: &str| {
            pac(&format!(
                ".HB 1G\n.PAC LIN 5 10k 50k INPUT=VRF OUT=out {keywords}"
            ))
            .relative_harmonic
        };
        assert_eq!(card(""), None);
        assert_eq!(card("SWEEPTYPE=ABSOLUTE"), None);
        assert_eq!(card("SWEEPTYPE=RELATIVE"), Some(1));
        assert_eq!(card("sweeptype=relative relharmnum=2"), Some(2));
        assert_eq!(card("RELHARMNUM=0 SWEEPTYPE=RELATIVE"), Some(0));
    }

    #[test]
    fn pac_refuses_a_relative_sweep_it_cannot_read_with_what_to_change() {
        let issue = |keywords: &str| {
            card_failure(&format!(
                ".HB 1G\n.PAC LIN 5 10k 50k INPUT=VRF OUT=out {keywords}"
            ))
            .2
            .to_string()
        };
        assert_eq!(
            issue("RELHARMNUM=2"),
            "RELHARMNUM only applies with SWEEPTYPE=RELATIVE; add SWEEPTYPE=RELATIVE or \
             remove RELHARMNUM"
        );
        assert_eq!(
            issue("SWEEPTYPE=ABSOLUTE RELHARMNUM=2"),
            "RELHARMNUM only applies with SWEEPTYPE=RELATIVE; add SWEEPTYPE=RELATIVE or \
             remove RELHARMNUM"
        );
        assert_eq!(
            issue("SWEEPTYPE=SIDEWAYS"),
            "SWEEPTYPE must be ABSOLUTE or RELATIVE, got 'SIDEWAYS'"
        );
        assert!(issue("SWEEPTYPE=RELATIVE RELHARMNUM=-1").starts_with("RELHARMNUM must be"));
        assert_eq!(
            issue("SWEEPTYPE=RELATIVE SWEEPTYPE=ABSOLUTE"),
            "keyword SWEEPTYPE authored more than once"
        );
    }

    #[test]
    fn pac_refuses_a_sweep_with_no_points_or_no_positive_range() {
        let issue = |sweep: &str| {
            card_failure(&format!(".HB 1G\n.PAC {sweep} INPUT=VRF OUT=out"))
                .2
                .to_string()
        };
        assert_eq!(
            issue("LIN 0 1k 2k"),
            "np must be a whole number >= 1, got 0"
        );
        assert_eq!(
            issue("LIN 5 2k 1k"),
            "fstop must be a frequency at or above fstart, got 1000"
        );
        assert_eq!(
            issue("LIN 5 0 1k"),
            "fstart must be a positive frequency in Hz, got 0"
        );
    }

    #[test]
    fn pac_binds_every_authorable_field() {
        let card = pac(
            ".hb 1G\n.pac lin 21 1meg 5meg input=vrf out=v(out,ref) sidebandmin=-3 \
             sidebandmax=7 reltol=1e-5 abstol=1e-15 from=hb",
        );
        assert_eq!(card.sweep.variation, FreqVariation::Lin);
        assert_eq!(card.sweep.points, 21);
        assert_eq!(card.sweep.start_freq, 1.0e6);
        assert_eq!(card.sweep.stop_freq, 5.0e6);
        assert_eq!(card.sideband_min, -3);
        assert_eq!(card.sideband_max, 7);
        assert_eq!(card.reltol, 1e-5);
        assert_eq!(card.abstol, 1e-15);
        assert_eq!(card.output_node.as_deref(), Some("OUT"));
        assert_eq!(card.output_ref.as_deref(), Some("REF"));
        assert_eq!(card.source, PeriodicSourceSelector::Hb);
    }

    #[test]
    fn pac_without_an_output_reads_no_conversion_probe() {
        let card = pac(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF");
        assert_eq!(card.output_node, None);
        assert_eq!(card.output_ref, None);
        assert_eq!(card.input_source, "VRF");
    }

    #[test]
    fn pac_maxsideband_sets_a_symmetric_range() {
        let card = pac(".HB 1G\n.PAC OCT 4 1k 1meg INPUT=VRF OUT=out MAXSIDEBAND=3");
        assert_eq!(card.sideband_min, -3);
        assert_eq!(card.sideband_max, 3);
        assert_eq!(card.sweep.variation, FreqVariation::Oct);
    }

    #[test]
    fn pac_refuses_missing_required_and_conflicting_sideband_forms() {
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G OUT=V(out)").2,
            AnalysisCardIssue::MissingField { field: "INPUT" }
        ));
        assert!(matches!(
            card_failure(
                ".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out MAXSIDEBAND=2 SIDEBANDMIN=-1"
            )
            .2,
            AnalysisCardIssue::ConflictingFields {
                first: "MAXSIDEBAND",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out SIDEBANDMIN=4 SIDEBANDMAX=1")
                .2,
            AnalysisCardIssue::ConflictingFields {
                first: "SIDEBANDMIN",
                second: "SIDEBANDMAX"
            }
        ));
    }

    #[test]
    fn pac_refuses_malformed_sweeps_keywords_and_selectors() {
        assert!(matches!(
            card_failure(".HB 1G\n.PAC LOG 10 1k 1G INPUT=VRF OUT=out").2,
            AnalysisCardIssue::InvalidChoice {
                field: "variation",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 0 1G INPUT=VRF OUT=out").2,
            AnalysisCardIssue::InvalidNumber {
                field: "fstart",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1G 1k INPUT=VRF OUT=out").2,
            AnalysisCardIssue::InvalidNumber { field: "fstop", .. }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF INPUT=VLO OUT=out").2,
            AnalysisCardIssue::DuplicateKeyword { keyword: "INPUT" }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out SIDEBANDS=3").2,
            AnalysisCardIssue::UnknownKeyword { ref keyword } if keyword == "SIDEBANDS"
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out trailing").2,
            AnalysisCardIssue::TrailingToken { .. }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PAC DEC 10 1k 1G INPUT=VRF OUT=out FROM=TRAN").2,
            AnalysisCardIssue::InvalidChoice { field: "FROM", .. }
        ));
    }

    //-------------------------------------------------------------------------
    // .PXF
    //-------------------------------------------------------------------------

    #[test]
    fn pxf_defaults_every_optional_field() {
        let card = pxf(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=V(out)");
        assert_eq!(card.sweep.variation, FreqVariation::Dec);
        assert_eq!(card.sweep.points, 10);
        assert_eq!(card.sweep.start_freq, 1.0e3);
        assert_eq!(card.sweep.stop_freq, 1.0e9);
        assert_eq!(card.input_source, "VRF");
        assert_eq!(card.output_node, "OUT");
        assert_eq!(card.output_ref, None);
        // The defaults the studio's manual-deck reader has always applied.
        assert_eq!(card.input_sideband, 1);
        assert_eq!(card.output_sideband, 1);
        assert_eq!(card.max_sideband, 5);
        assert_eq!(card.reltol, PacCard::DEFAULT_RELTOL);
        assert_eq!(card.abstol, PacCard::DEFAULT_ABSTOL);
        assert_eq!(card.source, PeriodicSourceSelector::Preceding);
    }

    #[test]
    fn pxf_accepts_the_line_the_studios_dialog_writes_today() {
        // `PxfConfig::to_spice` emits exactly this shape, keys in this order.
        let card = pxf(".HB 1G\n.pxf dec 10 1k 1G out=VOUT outsideband=1 input=VIN maxsideband=5");
        assert_eq!(card.input_source, "VIN");
        assert_eq!(card.output_node, "VOUT");
        assert_eq!(card.output_sideband, 1);
        assert_eq!(card.max_sideband, 5);
        // And the differential probe spelling the same writer emits.
        let differential =
            pxf(".HB 1G\n.pxf dec 10 1k 1G out=V(VOUT,VREF) outsideband=1 input=VIN maxsideband=5");
        assert_eq!(differential.output_node, "VOUT");
        assert_eq!(differential.output_ref.as_deref(), Some("VREF"));
    }

    #[test]
    fn pxf_binds_every_authored_field() {
        let card = pxf(
            ".HB 1G\n.PXF LIN 21 1meg 5meg INPUT=vrf OUT=v(out,ref) INPUTSIDEBAND=-1 \
             OUTSIDEBAND=2 MAXSIDEBAND=3 RELTOL=1e-5 ABSTOL=1e-15 FROM=HB",
        );
        assert_eq!(card.sweep.variation, FreqVariation::Lin);
        assert_eq!(card.sweep.points, 21);
        assert_eq!(card.sweep.start_freq, 1.0e6);
        assert_eq!(card.sweep.stop_freq, 5.0e6);
        assert_eq!(card.input_source, "VRF");
        assert_eq!(card.output_node, "OUT");
        assert_eq!(card.output_ref.as_deref(), Some("REF"));
        assert_eq!(card.input_sideband, -1);
        assert_eq!(card.output_sideband, 2);
        assert_eq!(card.max_sideband, 3);
        assert_eq!(card.reltol, 1e-5);
        assert_eq!(card.abstol, 1e-15);
        assert_eq!(card.source, PeriodicSourceSelector::Hb);
    }

    #[test]
    fn pxf_requires_both_ends_of_the_path_it_measures() {
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G OUT=V(out)").2,
            AnalysisCardIssue::MissingField { field: "INPUT" }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF").2,
            AnalysisCardIssue::MissingField { field: "OUT" }
        ));
    }

    #[test]
    fn pxf_refuses_a_sideband_outside_the_depth_it_states() {
        // The transfer would not be an element of the matrix the stated depth
        // produces, so the card contradicts itself.
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=out MAXSIDEBAND=1 OUTSIDEBAND=3")
                .2,
            AnalysisCardIssue::ConflictingFields {
                first: "OUTSIDEBAND",
                second: "MAXSIDEBAND"
            }
        ));
        assert!(matches!(
            card_failure(
                ".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=out MAXSIDEBAND=1 INPUTSIDEBAND=-4"
            )
            .2,
            AnalysisCardIssue::ConflictingFields {
                first: "INPUTSIDEBAND",
                second: "MAXSIDEBAND"
            }
        ));
        // Zero depth is admissible where the path stays on the drive itself.
        let baseband = pxf(
            ".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=out MAXSIDEBAND=0 INPUTSIDEBAND=0 OUTSIDEBAND=0",
        );
        assert_eq!(baseband.max_sideband, 0);
    }

    #[test]
    fn pxf_refuses_a_probe_measured_against_itself() {
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=V(out,out)").2,
            AnalysisCardIssue::ConflictingFields {
                first: "OUT node",
                second: "OUT reference"
            }
        ));
    }

    #[test]
    fn pxf_refuses_unknown_duplicate_and_malformed_fields() {
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=out SIDEBANDMIN=-1").2,
            AnalysisCardIssue::UnknownKeyword { .. }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=out MAXSIDEBAND=-1").2,
            AnalysisCardIssue::InvalidNumber {
                field: "MAXSIDEBAND",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=out RELTOL=0").2,
            AnalysisCardIssue::InvalidNumber {
                field: "RELTOL",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF INPUT=VLO OUT=out").2,
            AnalysisCardIssue::DuplicateKeyword { keyword: "INPUT" }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=out FROM=TRAN").2,
            AnalysisCardIssue::InvalidChoice { field: "FROM", .. }
        ));
    }

    #[test]
    fn every_source_pxf_defaults_every_optional_field() {
        let card = hbxf(".HB 1G\n.PXF DEC 10 1k 1G OUT=V(out) SOURCES=ALL");
        assert_eq!(
            *card,
            HbxfCard {
                sweep: PeriodicSweep {
                    variation: FreqVariation::Dec,
                    points: 10,
                    start_freq: 1.0e3,
                    stop_freq: 1.0e9,
                },
                output: HbxfOutput::Voltage {
                    node: "OUT".into(),
                    reference: None,
                },
                sources: HbxfSources::All,
                sidebands: HbxfSidebands::Widest,
                relative_harmonic: None,
                frequency_axis: HbxfFrequencyAxis::AbsoluteInput,
                reltol: PacCard::DEFAULT_RELTOL,
                abstol: PacCard::DEFAULT_ABSTOL,
                source: PeriodicSourceSelector::Preceding,
            }
        );
    }

    #[test]
    fn every_source_pxf_binds_every_authored_field() {
        let card = hbxf(
            ".HB 1G\n.pxf lin 5 1k 5k out=i(vprobe) sources=(vdd,iin) sidebands=(1,-2,0) \
             sweeptype=relative relharmnum=2 freqaxis=out reltol=1e-6 abstol=1e-14 from=hb",
        );
        assert_eq!(
            card.output,
            HbxfOutput::Current {
                source: "VPROBE".into()
            }
        );
        assert_eq!(
            card.sources,
            HbxfSources::Named(vec!["VDD".into(), "IIN".into()])
        );
        assert_eq!(card.sidebands, HbxfSidebands::Listed(vec![-2, 0, 1]));
        assert_eq!(card.relative_harmonic, Some(2));
        assert_eq!(card.frequency_axis, HbxfFrequencyAxis::Output);
        assert_eq!((card.reltol, card.abstol), (1e-6, 1e-14));
        assert_eq!(card.source, PeriodicSourceSelector::Hb);
        // A relative sweep counts from the first harmonic unless told otherwise.
        let first = hbxf(".HB 1G\n.PXF LIN 2 1k 2k OUT=V(out,ref) SOURCES=ALL SWEEPTYPE=RELATIVE");
        assert_eq!(first.relative_harmonic, Some(1));
        assert_eq!(
            first.output,
            HbxfOutput::Voltage {
                node: "OUT".into(),
                reference: Some("REF".into())
            }
        );
        let bounded = hbxf(".HB 1G\n.PXF LIN 2 1k 2k OUT=out SOURCES=ALL MAXSIDEBAND=3");
        assert_eq!(bounded.sidebands, HbxfSidebands::Max(3));
        let absolute = hbxf(".HB 1G\n.PXF LIN 2 1k 2k OUT=out SOURCES=ALL SWEEPTYPE=ABSOLUTE");
        assert_eq!(absolute.relative_harmonic, None);
    }

    #[test]
    fn every_source_pxf_reads_back_the_line_it_writes() {
        for line in [
            ".PXF DEC 10 1k 1G OUT=V(out) SOURCES=ALL",
            ".PXF LIN 3 1k 3k OUT=V(out,ref) SOURCES=(VDD,IIN) MAXSIDEBAND=2 FREQAXIS=IN FROM=HB",
            ".PXF OCT 4 10 1meg OUT=I(VPROBE) SOURCES=ALL SIDEBANDS=(-3,0,2) SWEEPTYPE=RELATIVE \
             RELHARMNUM=2 FREQAXIS=OUT RELTOL=1e-7 ABSTOL=1e-15",
        ] {
            let card = hbxf(&format!(".HB 1G\n{line}"));
            let written = card.to_spice();
            assert_eq!(
                hbxf(&format!(".HB 1G\n{written}")),
                card,
                "{line} wrote {written}"
            );
        }
        assert_eq!(
            hbxf(".HB 1G\n.PXF LIN 3 1k 3k OUT=V(out) SOURCES=(VDD,IIN) SIDEBANDS=(1,-1) FROM=HB")
                .to_spice(),
            ".PXF LIN 3 1000 3000 OUT=V(OUT) SOURCES=(VDD,IIN) SIDEBANDS=(-1,1) RELTOL=0.001 \
             ABSTOL=0.000000000001 FROM=HB"
        );
    }

    #[test]
    fn every_source_pxf_refuses_the_single_path_fields_with_what_to_write() {
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G OUT=out SOURCES=ALL INPUT=VRF").2,
            AnalysisCardIssue::ConflictingFields {
                first: "SOURCES",
                second: "INPUT"
            }
        ));
        for field in ["INPUTSIDEBAND", "OUTSIDEBAND"] {
            let issue = card_failure(&format!(
                ".HB 1G\n.PXF DEC 10 1k 1G OUT=out SOURCES=ALL {field}=1"
            ))
            .2;
            assert_eq!(
                issue.to_string(),
                format!(
                    "{field} does not apply with SOURCES=, which reads every input sideband into \
                     the output at the swept frequency; remove it, and state an output harmonic \
                     with SWEEPTYPE=RELATIVE and RELHARMNUM= instead"
                )
            );
        }
    }

    #[test]
    fn every_source_pxf_refuses_a_card_that_contradicts_itself() {
        assert!(matches!(
            card_failure(
                ".HB 1G\n.PXF DEC 10 1k 1G OUT=out SOURCES=ALL MAXSIDEBAND=2 SIDEBANDS=(1)"
            )
            .2,
            AnalysisCardIssue::ConflictingFields {
                first: "MAXSIDEBAND",
                second: "SIDEBANDS"
            }
        ));
        assert_eq!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G OUT=out SOURCES=ALL SIDEBANDS=(1,-1,1)")
                .2
                .to_string(),
            "SIDEBANDS names a sideband more than once; list each sideband once"
        );
        assert_eq!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G OUT=out SOURCES=(vdd,VDD)")
                .2
                .to_string(),
            "SOURCES names a source more than once; list each source once"
        );
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G OUT=out SOURCES=ALL RELHARMNUM=2").2,
            AnalysisCardIssue::RequiresSetting {
                field: "RELHARMNUM",
                setting: "SWEEPTYPE=RELATIVE"
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G OUT=V(out,OUT) SOURCES=ALL").2,
            AnalysisCardIssue::ConflictingFields {
                first: "OUT node",
                second: "OUT reference"
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G OUT=out SOURCES=SOME").2,
            AnalysisCardIssue::InvalidChoice {
                field: "SOURCES",
                ..
            }
        ));
    }

    #[test]
    fn single_path_pxf_refuses_the_fields_only_the_every_source_form_reads() {
        for (extra, field) in [
            ("SIDEBANDS=(1)", "SIDEBANDS"),
            ("SWEEPTYPE=RELATIVE", "SWEEPTYPE"),
            ("RELHARMNUM=1", "RELHARMNUM"),
            ("FREQAXIS=OUT", "FREQAXIS"),
        ] {
            assert_eq!(
                card_failure(&format!(
                    ".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=out {extra}"
                ))
                .2,
                AnalysisCardIssue::RequiresSetting {
                    field,
                    setting: "SOURCES="
                },
                "{extra}"
            );
        }
        assert_eq!(
            card_failure(".HB 1G\n.PXF DEC 10 1k 1G INPUT=VRF OUT=I(VPROBE)").2,
            AnalysisCardIssue::RequiresSetting {
                field: "OUT=I(...)",
                setting: "SOURCES="
            }
        );
    }

    //-------------------------------------------------------------------------
    // .PNOISE
    //-------------------------------------------------------------------------

    #[test]
    fn pnoise_defaults_every_optional_field() {
        let card = pnoise(".HB 1G\n.PNOISE DEC 10 1 1meg OUT=V(out)");
        assert_eq!(card.sweep.variation, FreqVariation::Dec);
        assert_eq!(card.sweep.points, 10);
        assert_eq!(card.sweep.start_freq, 1.0);
        assert_eq!(card.sweep.stop_freq, 1.0e6);
        assert_eq!(card.output_node, "OUT");
        assert_eq!(card.reference_node, None);
        assert_eq!(card.input_source, None);
        assert_eq!(card.max_sideband, 6);
        assert_eq!(card.noise_reference, PnoiseReference::Output);
        assert_eq!(card.integrated_noise, PnoiseCard::DEFAULT_INTEGRATED_NOISE);
        assert_eq!(card.noise_summary, PnoiseCard::DEFAULT_NOISE_SUMMARY);
        assert_eq!(card.source, PeriodicSourceSelector::Preceding);
    }

    #[test]
    fn pnoise_binds_every_authorable_field() {
        let card = pnoise(
            ".pss fund=1g\n.pnoise lin 32 10 1k out=v(out,ref) input=vrf maxsideband=9 from=pss",
        );
        assert_eq!(card.sweep.variation, FreqVariation::Lin);
        assert_eq!(card.sweep.points, 32);
        assert_eq!(card.output_node, "OUT");
        assert_eq!(card.reference_node.as_deref(), Some("REF"));
        assert_eq!(card.input_source.as_deref(), Some("VRF"));
        assert_eq!(card.max_sideband, 9);
        assert_eq!(card.source, PeriodicSourceSelector::Pss);
    }

    #[test]
    fn pnoise_naming_an_input_source_is_asking_for_input_referred_noise() {
        // The spelling that predates NOISEREF=, and the spelling beside it,
        // are the same card.
        let implied = pnoise(".pss fund=1g\n.pnoise dec 10 1 1meg out=out input=vin");
        assert_eq!(implied.noise_reference, PnoiseReference::Input);
        let stated = pnoise(".pss fund=1g\n.pnoise dec 10 1 1meg out=out input=vin noiseref=input");
        assert_eq!(implied, stated);
    }

    #[test]
    fn pnoise_binds_phase_noise_and_the_reporting_switches() {
        let card = pnoise(
            ".pss fund=1g autonomous=yes oscnode=out\n\
             .pnoise dec 10 1 1meg out=out noiseref=phase integratednoise=yes noisesummary=no",
        );
        assert_eq!(card.noise_reference, PnoiseReference::Phase);
        assert!(card.integrated_noise);
        assert!(!card.noise_summary);
    }

    #[test]
    fn pnoise_refuses_a_noise_reference_that_disagrees_with_its_input_source() {
        assert!(matches!(
            card_failure(".pss fund=1g\n.PNOISE DEC 10 1 1meg OUT=out NOISEREF=input").2,
            AnalysisCardIssue::MissingField { field: "INPUT" }
        ));
        assert!(matches!(
            card_failure(".pss fund=1g\n.PNOISE DEC 10 1 1meg OUT=out INPUT=vin NOISEREF=output").2,
            AnalysisCardIssue::ConflictingFields {
                first: "NOISEREF",
                second: "INPUT"
            }
        ));
        assert!(matches!(
            card_failure(".pss fund=1g\n.PNOISE DEC 10 1 1meg OUT=out INPUT=vin NOISEREF=phase").2,
            AnalysisCardIssue::ConflictingFields {
                first: "NOISEREF",
                second: "INPUT"
            }
        ));
    }

    #[test]
    fn pnoise_refuses_a_noise_reference_it_cannot_measure() {
        assert!(matches!(
            card_failure(".pss fund=1g\n.PNOISE DEC 10 1 1meg OUT=out NOISEREF=amplitude").2,
            AnalysisCardIssue::InvalidChoice {
                field: "NOISEREF",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".pss fund=1g\n.PNOISE DEC 10 1 1meg OUT=out NOISESUMMARY=maybe").2,
            AnalysisCardIssue::InvalidChoice {
                field: "NOISESUMMARY",
                ..
            }
        ));
    }

    #[test]
    fn pnoise_refuses_missing_output_and_malformed_keywords() {
        assert!(matches!(
            card_failure(".HB 1G\n.PNOISE DEC 10 1 1meg").2,
            AnalysisCardIssue::MissingField { field: "OUT" }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PNOISE DEC 10 1 1meg OUT=out MAXSIDEBAND=-1").2,
            AnalysisCardIssue::InvalidNumber {
                field: "MAXSIDEBAND",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PNOISE DEC 10 1 1meg OUT=out OUT=other").2,
            AnalysisCardIssue::DuplicateKeyword { keyword: "OUT" }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.PNOISE DEC 10 1 1meg OUT=out NOISETYPE=pm").2,
            AnalysisCardIssue::UnknownKeyword { ref keyword } if keyword == "NOISETYPE"
        ));
    }

    #[test]
    fn pnoise_conversion_channels_validate_their_folding_window_and_reference() {
        let central = pnoise(".HB 1Meg\n.PNOISE LIN 2 1k 10k OUT=out MAXSIDEBAND=0");
        assert_eq!(
            (
                central.input_sideband,
                central.output_sideband,
                central.max_sideband
            ),
            (0, 0, 0)
        );
        let converted = pnoise(
            ".HB 1Meg\n.PNOISE LIN 2 1k 10k OUT=out INPUT=VIN INPUTSIDEBAND=-1 OUTSIDEBAND=2 MAXSIDEBAND=2",
        );
        assert_eq!(
            (converted.input_sideband, converted.output_sideband),
            (-1, 2)
        );
        for fields in [
            "OUTSIDEBAND=3 MAXSIDEBAND=2",
            "INPUT=VIN INPUTSIDEBAND=-3 MAXSIDEBAND=2",
            "INPUT=VIN INPUTSIDEBAND=-2147483648 MAXSIDEBAND=2147483647",
            "INPUTSIDEBAND=1",
            "NOISEREF=PHASE OUTSIDEBAND=1",
        ] {
            assert!(
                matches!(
                    card_failure(&format!(".HB 1Meg\n.PNOISE LIN 2 1k 10k OUT=out {fields}")).2,
                    AnalysisCardIssue::ConflictingFields { .. }
                ),
                "{fields}"
            );
        }
    }

    //-------------------------------------------------------------------------
    // .PSTB
    //-------------------------------------------------------------------------

    #[test]
    fn pstb_defaults_every_optional_field() {
        let card = pstb(".PSS FUND=1G\n.PSTB PROBE=lprobe");
        assert_eq!(card.probe_instance, "LPROBE");
        assert_eq!(card.max_harmonics, 10);
        assert_eq!(card.stability_threshold, 1.0 + 1e-6);
        assert!(card.detect_subharmonics);
    }

    #[test]
    fn pstb_accepts_the_line_the_studios_dialog_writes_today() {
        let card = pstb(
            ".PSS FUND=1G\n.pstb probe=LPROBE maxharm=12 stabilitythreshold=1.000001 \
             detectsubharmonics=yes",
        );
        assert_eq!(card.probe_instance, "LPROBE");
        assert_eq!(card.max_harmonics, 12);
        assert_eq!(card.stability_threshold, 1.000001);
        assert!(card.detect_subharmonics);
    }

    #[test]
    fn pstb_binds_every_authored_field() {
        let card = pstb(
            ".PSS FUND=1G\n.PSTB PROBE=l1 MAXHARM=6 STABILITYTHRESHOLD=1.5 \
             DETECTSUBHARMONICS=no",
        );
        assert_eq!(card.probe_instance, "L1");
        assert_eq!(card.max_harmonics, 6);
        assert_eq!(card.stability_threshold, 1.5);
        assert!(!card.detect_subharmonics);
    }

    /// Every line the Studio wrote states `EIGENTOL=` and `NMULTS=`. Each still
    /// parses, and parses to the card the line would be without it.
    #[test]
    fn pstb_retired_keywords_read_as_absent() {
        for retired in ["EIGENTOL=1e-12", "NMULTS=3"] {
            assert_eq!(
                pstb(&format!(".PSS FUND=1G\n.PSTB PROBE=l1 {retired}")),
                pstb(".PSS FUND=1G\n.PSTB PROBE=l1"),
                "{retired}"
            );
        }
    }

    #[test]
    fn pstb_requires_the_probe_it_reads_the_loop_at() {
        assert!(matches!(
            card_failure(".PSS FUND=1G\n.PSTB MAXHARM=6").2,
            AnalysisCardIssue::MissingField { field: "PROBE" }
        ));
    }

    #[test]
    fn pstb_refuses_a_boundary_inside_the_unit_circle() {
        // The physical boundary is |lambda| = 1. A threshold below it would
        // call a mode sitting exactly on the unit circle unstable, and the
        // analyzer refuses such a configuration outright -- so the card that
        // states it is refused where it is written.
        assert!(matches!(
            card_failure(".PSS FUND=1G\n.PSTB PROBE=l1 STABILITYTHRESHOLD=0.5").2,
            AnalysisCardIssue::InvalidNumber {
                field: "STABILITYTHRESHOLD",
                ..
            }
        ));
    }

    #[test]
    fn pstb_refuses_unknown_duplicate_and_malformed_fields() {
        assert!(matches!(
            card_failure(".PSS FUND=1G\n.PSTB PROBE=l1 SWEEPTYPE=dec").2,
            AnalysisCardIssue::UnknownKeyword { ref keyword } if keyword == "SWEEPTYPE"
        ));
        assert!(matches!(
            card_failure(".PSS FUND=1G\n.PSTB PROBE=l1 PROBE=l2").2,
            AnalysisCardIssue::DuplicateKeyword { keyword: "PROBE" }
        ));
        for card in [
            ".PSS FUND=1G\n.PSTB PROBE=l1 MAXHARM=0",
            ".PSS FUND=1G\n.PSTB PROBE=l1 NMULTS=0",
        ] {
            assert!(matches!(
                card_failure(card).2,
                AnalysisCardIssue::InvalidNumber { .. }
            ));
        }
        assert!(matches!(
            card_failure(".PSS FUND=1G\n.PSTB PROBE=l1 EIGENTOL=0").2,
            AnalysisCardIssue::InvalidNumber {
                field: "EIGENTOL",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".PSS FUND=1G\n.PSTB PROBE=l1 DETECTSUBHARMONICS=sometimes").2,
            AnalysisCardIssue::InvalidChoice {
                field: "DETECTSUBHARMONICS",
                ..
            }
        ));
        // There is no carrier selector: only a shooting PSS produces the
        // monodromy this card reads, so `FROM=` names a choice that does not
        // exist rather than one the parser silently ignores.
        assert!(matches!(
            card_failure(".PSS FUND=1G\n.PSTB PROBE=l1 FROM=HB").2,
            AnalysisCardIssue::UnknownKeyword { ref keyword } if keyword == "FROM"
        ));
        assert!(matches!(
            card_failure(".PSS FUND=1G\n.PSTB l1").2,
            AnalysisCardIssue::TrailingToken { .. }
        ));
    }

    //-------------------------------------------------------------------------
    // .ENVELOPE
    //-------------------------------------------------------------------------

    #[test]
    fn envelope_defaults_its_maximum_step_to_a_fiftieth_of_the_window() {
        let card = envelope(".HB 1G\n.ENVELOPE TSTOP=1u");
        assert_eq!(card.duration, 1e-6);
        assert_eq!(card.max_step, 1e-6 / 50.0);
        assert!(card.frozen_sources.is_empty());
    }

    #[test]
    fn envelope_binds_a_frozen_source_list() {
        let card = envelope(".HB 1G\n.envelope tstop=2u maxstep=5n freeze=(VMOD,VBIAS)");
        assert_eq!(card.duration, 2e-6);
        assert_eq!(card.max_step, 5e-9);
        assert_eq!(
            card.frozen_sources,
            vec!["VMOD".to_string(), "VBIAS".to_string()]
        );
    }

    #[test]
    fn envelope_accepts_a_single_unparenthesized_frozen_source() {
        assert_eq!(
            envelope(".HB 1G\n.ENVELOPE TSTOP=1u FREEZE=VMOD").frozen_sources,
            vec!["VMOD".to_string()]
        );
    }

    #[test]
    fn envelope_refuses_missing_duration_bad_steps_and_repeated_sources() {
        assert!(matches!(
            card_failure(".HB 1G\n.ENVELOPE MAXSTEP=1n").2,
            AnalysisCardIssue::MissingField { field: "TSTOP" }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.ENVELOPE TSTOP=0").2,
            AnalysisCardIssue::InvalidNumber { field: "TSTOP", .. }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.ENVELOPE TSTOP=1u MAXSTEP=-1n").2,
            AnalysisCardIssue::InvalidNumber {
                field: "MAXSTEP",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.ENVELOPE TSTOP=1u FREEZE=(VMOD,vmod)").2,
            AnalysisCardIssue::InvalidName {
                field: "FREEZE",
                ..
            }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.ENVELOPE TSTOP=1u TSTOP=2u").2,
            AnalysisCardIssue::DuplicateKeyword { keyword: "TSTOP" }
        ));
        assert!(matches!(
            card_failure(".HB 1G\n.ENVELOPE TSTOP=1u SOURCES=VMOD").2,
            AnalysisCardIssue::UnknownKeyword { ref keyword } if keyword == "SOURCES"
        ));
    }

    #[test]
    fn card_failures_report_their_authored_line() {
        let source = format!("{CIRCUIT}.OP\n.PSS FUND=1G HARMS=0\n.END\n");
        let error = Netlist::parse(&source).expect_err("invalid .PSS must be refused");
        let ParseError::AnalysisCard(error) = error else {
            panic!("expected a typed analysis-card error");
        };
        assert_eq!(error.card, AnalysisCard::Pss);
        assert_eq!(error.line, 6);
    }
}
