//! Stage analysis cards and their effects before changing parser-owned state.
use super::*;
use crate::netlist::{SmallSignalStateRequest, SmallSignalStateSource};

mod plan;
pub(in crate::netlist::parser) use plan::AnalysisCardPlan;

#[derive(Clone, Copy)]
pub(in crate::netlist::parser) struct AnalysisCardContext<'a> {
    pub(super) line_num: usize,
    pub(super) logical_line: &'a str,
    pub(super) params: &'a ParamContext,
    pub(super) origin: &'a NetlistSourceLocation,
    pub(super) spice_dialect: crate::config::SpiceDialect,
    pub(super) lin_exists: bool,
    pub(super) current_noise: Option<TransientNoiseConfig>,
}

pub(in crate::netlist::parser) struct AnalysisCardSink<'a> {
    pub(in crate::netlist::parser) analyses: &'a mut Vec<AnalysisCommand>,
    pub(in crate::netlist::parser) monte_carlo_source_cards:
        &'a mut Vec<monte_carlo_identity::SourceCard>,
    pub(in crate::netlist::parser) lin_analysis: &'a mut Option<LinAnalysis>,
    pub(in crate::netlist::parser) fft_analyses: &'a mut Vec<FftAnalysis>,
    pub(in crate::netlist::parser) output_requests: &'a mut Vec<OutputRequest>,
    pub(in crate::netlist::parser) diagnostics: &'a mut Vec<ParseDiagnostic>,
    pub(in crate::netlist::parser) options: &'a mut SimulationOptions,
}

/// How long LTspice's `.TRAN ... STARTUP` takes to bring a DC source from
/// zero to its value: LTspice 26.1.1 reaches it at exactly 20 us, with a time
/// point there.
const LTSPICE_STARTUP_RAMP: Value = 20e-6;

#[derive(Debug)]
pub(super) struct ParsedAnalysisCard {
    analysis: Option<AnalysisCommand>,
    /// The studies after the first that one card authors: each further
    /// objective of a Xyce `.SENS`.
    further_analyses: Vec<AnalysisCommand>,
    lin_analysis: Option<LinAnalysis>,
    fft_analysis: Option<FftAnalysis>,
    monte_carlo_source_card: Option<monte_carlo_identity::SourceCard>,
    output_request: Option<OutputRequest>,
    transient_noise: Option<TransientNoiseConfig>,
    /// LTspice's bare words on a `.TRAN` card.
    transient_words: TransientCardWords,
    /// The points of a `.AC` or `.NOISE` card's `LIST`.
    frequency_list: Option<Vec<Value>>,
    /// The card's `ACTIMES=`/`CHECKPOINT=` state, with its line.
    small_signal_state: Option<(usize, SmallSignalStateSource)>,
    /// The card's line when the deck is read as Xyce, whose repeated
    /// top-level analysis cards of one kind make one analysis.
    xyce_line: Option<usize>,
    diagnostics: Vec<ParseDiagnostic>,
}

/// A card's small-signal state request, held with the line that authored it
/// until the whole deck is read and the `.TRAN` window it needs is known.
#[derive(Debug)]
pub(in crate::netlist::parser) struct StagedSmallSignalState {
    line: usize,
    request: SmallSignalStateRequest,
}

/// Check every staged state request against the finished deck and release
/// the requests.
///
/// `ACTIMES=` runs the deck's first `.TRAN` card, so that card must exist and
/// every requested time must lie inside its `[0, TSTOP]` window.
pub(in crate::netlist::parser) fn validate_small_signal_states(
    staged: Vec<StagedSmallSignalState>,
    analyses: &[AnalysisCommand],
) -> Result<Vec<SmallSignalStateRequest>, ParseError> {
    let transient_stop = analyses.iter().find_map(|analysis| match analysis {
        AnalysisCommand::Tran { stop, .. } => Some(*stop),
        _ => None,
    });
    let mut requests = Vec::with_capacity(staged.len());
    for StagedSmallSignalState { line, request } in staged {
        if let SmallSignalStateSource::TransientTimes(times) = &request.source {
            let Some(stop) = transient_stop else {
                return Err(ParseError::Syntax {
                    line,
                    message: "ACTIMES= linearizes around the state the deck's .TRAN card \
                              reaches, and this deck has no .TRAN card"
                        .to_owned(),
                });
            };
            if let Some(time) = times.iter().find(|time| **time > stop) {
                return Err(ParseError::Syntax {
                    line,
                    message: format!(
                        "ACTIMES={time:e} lies past the .TRAN stop time {stop:e}; the \
                         transient never reaches it"
                    ),
                });
            }
        }
        requests.push(request);
    }
    Ok(requests)
}

#[derive(Debug, Clone, Copy)]
enum AnalysisHead {
    Op,
    Dc,
    Ac,
    Lin,
    Qpnoise,
    Qpxf,
    Qpac,
    Qpsp,
    Psp,
    Hbsp,
    Qpss,
    Hb,
    Pss,
    Pac,
    Pxf,
    Pnoise,
    Pstb,
    Envelope,
    Sp,
    Stb,
    Disto,
    Tran,
    Step,
    MonteCarlo,
    Temp,
    Four,
    Fft,
    Noise,
    Sensitivity,
    PoleZero,
    Transfer,
    DcMatch,
    AcMatch,
}

impl AnalysisHead {
    fn parse(command: &str) -> Option<Self> {
        analysis_keyword(command).map(|card| card.head)
    }
}

/// An analysis card the parser reads: how its first word may be written,
/// the fields after it, and what it runs. The parser reads the spellings to
/// know the card; an editor reads the row to offer it.
#[derive(Debug, Clone, Copy)]
pub struct AnalysisKeyword {
    head: AnalysisHead,
    /// Every spelling of the card's first word, the usual one first.
    pub spellings: &'static [&'static str],
    /// The fields after the first word, as its signature.
    pub signature: &'static str,
    /// What the card runs, in a sentence.
    pub description: &'static str,
}

const fn card(
    head: AnalysisHead,
    spellings: &'static [&'static str],
    signature: &'static str,
    description: &'static str,
) -> AnalysisKeyword {
    AnalysisKeyword {
        head,
        spellings,
        signature,
        description,
    }
}

/// Every analysis card the parser reads, the ones most decks run first.
pub static ANALYSIS_KEYWORDS: &[AnalysisKeyword] = &[
    card(
        AnalysisHead::Tran,
        &[".tran", ".tr"],
        "<step> <stop> [start [maxstep]] [uic]",
        "Transient analysis.",
    ),
    card(
        AnalysisHead::Ac,
        &[".ac"],
        "dec|oct|lin <points> <fstart> <fstop>",
        "Small-signal frequency sweep.",
    ),
    card(
        AnalysisHead::Dc,
        &[".dc"],
        "<source> <start> <stop> <step> [<source2> …]",
        "DC transfer sweep.",
    ),
    card(AnalysisHead::Op, &[".op"], "", "DC operating point."),
    card(
        AnalysisHead::Noise,
        &[".noise"],
        "v(<out>) <source> dec|oct|lin <points> <fstart> <fstop>",
        "Output-referred noise analysis.",
    ),
    card(
        AnalysisHead::Transfer,
        &[".tf"],
        "v(<out>) <source>",
        "DC transfer function and input/output resistance.",
    ),
    card(
        AnalysisHead::Sensitivity,
        &[".sens"],
        "v(<out>) [ac …]",
        "Sensitivity of an output.",
    ),
    card(
        AnalysisHead::PoleZero,
        &[".pz"],
        "<in+> <in-> <out+> <out-> vol|cur pol|zer|pz",
        "Pole-zero analysis.",
    ),
    card(
        AnalysisHead::Step,
        &[".step"],
        "param <name> <start> <stop> <step>",
        "Repeat the analyses over a parameter.",
    ),
    card(
        AnalysisHead::Temp,
        &[".temp"],
        "<celsius> …",
        "Simulation temperature; several repeat the analyses at each.",
    ),
    card(
        AnalysisHead::Four,
        &[".four", ".fourier"],
        "<freq> <signal> …",
        "Fourier analysis of a transient.",
    ),
    card(
        AnalysisHead::Fft,
        &[".fft"],
        "<signal> [<key>=<value> …]",
        "Spectrum of a transient signal.",
    ),
    card(
        AnalysisHead::MonteCarlo,
        &[".mc"],
        "<runs> [<key> <value> …]",
        "Monte Carlo runs of the analyses.",
    ),
    card(
        AnalysisHead::Disto,
        &[".disto"],
        "dec|oct|lin <points> <fstart> <fstop> [f2overf1]",
        "Small-signal distortion.",
    ),
    card(
        AnalysisHead::Sp,
        &[".sp"],
        "dec|oct|lin <points> <fstart> <fstop> [donoise] [port<k>=(…) …]",
        "S-parameter analysis.",
    ),
    card(
        AnalysisHead::Stb,
        &[".stb"],
        "dec|oct|lin <points> <fstart> <fstop> probe=<source> [nyquist=yes|no] [from=hb]",
        "Loop stability.",
    ),
    card(
        AnalysisHead::Hb,
        &[".hb"],
        "<f1> [<f2> …] [harms=<n>] [<key>=<value> …]",
        "Harmonic balance.",
    ),
    card(
        AnalysisHead::Pss,
        &[".pss"],
        "[<gfreq> <tstab> <oscnode> <points> <harms> <sciter>] [<key>=<value> …]",
        "Periodic steady state.",
    ),
    card(
        AnalysisHead::Pac,
        &[".pac"],
        "dec|oct|lin <points> <fstart> <fstop> <key>=<value> …",
        "Periodic small-signal analysis.",
    ),
    card(
        AnalysisHead::Pxf,
        &[".pxf"],
        "dec|oct|lin <points> <fstart> <fstop> <key>=<value> …",
        "Periodic transfer functions.",
    ),
    card(
        AnalysisHead::Pnoise,
        &[".pnoise"],
        "dec|oct|lin <points> <fstart> <fstop> <key>=<value> …",
        "Periodic noise.",
    ),
    card(
        AnalysisHead::Pstb,
        &[".pstb"],
        "probe=<instance> [<key>=<value> …]",
        "Floquet stability.",
    ),
    card(
        AnalysisHead::Envelope,
        &[".envelope"],
        "tstop=<t> [maxstep=<t>] [freeze=(<source>,…)]",
        "Envelope following.",
    ),
    card(
        AnalysisHead::Qpss,
        &[".qpss"],
        "<f1> <f2> … harms=(…) [<key>=<value> …]",
        "Quasi-periodic steady state.",
    ),
    card(
        AnalysisHead::Qpac,
        &[".qpac"],
        "lin|dec|oct <points> <start> <stop> | list=(<offset>,…)",
        "Quasi-periodic small-signal analysis.",
    ),
    card(
        AnalysisHead::Qpxf,
        &[".qpxf"],
        "lin|dec|oct <points> <start> <stop> [<key>=<value> …]",
        "Quasi-periodic transfer functions.",
    ),
    card(
        AnalysisHead::Qpnoise,
        &[".qpnoise"],
        "lin|dec|oct <points> <start> <stop> [<key>=<value> …]",
        "Quasi-periodic noise.",
    ),
    card(
        AnalysisHead::Qpsp,
        &[".qpsp"],
        "lin|dec|oct <points> <start> <stop> | list=(<offset>,…) [ports=(…)] [lattices=(…)|all]",
        "Quasi-periodic S-parameters.",
    ),
    card(
        AnalysisHead::Psp,
        &[".psp"],
        "lin|dec|oct <points> <start> <stop> [ports=(…)] [maxsideband=<k>]",
        "Periodic S-parameters around a .pss.",
    ),
    card(
        AnalysisHead::Hbsp,
        &[".hbsp"],
        "lin|dec|oct <points> <start> <stop> [ports=(…)] [maxsideband=<k>]",
        "Periodic S-parameters around an .hb.",
    ),
    card(
        AnalysisHead::Lin,
        &[".lin"],
        "[sparcalc=<0|1>] [<key>=<value> …]",
        "Linear network parameters of the circuit's ports.",
    ),
    card(
        AnalysisHead::DcMatch,
        &[".dcmatch"],
        "out=v(<node>)|i(<element>) [<key>=<value> …]",
        "DC mismatch analysis.",
    ),
    card(
        AnalysisHead::AcMatch,
        &[".acmatch"],
        "dec|oct|lin <points> <fstart> <fstop> out=v(<node>)|i(<element>) [<key>=<value> …]",
        "AC mismatch analysis.",
    ),
];

/// The analysis whose card's first word `keyword` spells, in any case.
pub fn analysis_keyword(keyword: &str) -> Option<&'static AnalysisKeyword> {
    ANALYSIS_KEYWORDS.iter().find(|card| {
        card.spellings
            .iter()
            .any(|spelling| spelling.eq_ignore_ascii_case(keyword))
    })
}

/// Whether `keyword`, a dot card's first word as written (`.tran`, `.TR`),
/// is one this parser reads as an analysis: a card that asks for a study of
/// the circuit rather than describing it.
pub fn is_analysis_directive(keyword: &str) -> bool {
    analysis_keyword(keyword).is_some()
}

impl ParsedAnalysisCard {
    pub(super) fn parse(
        command: &str,
        stream: &mut TokenStream,
        context: AnalysisCardContext<'_>,
    ) -> Result<Option<Self>, ParseError> {
        let Some(head) = AnalysisHead::parse(command) else {
            return Ok(None);
        };
        // The full card, including trailing fields and cross-card constraints,
        // must succeed before any live statistical draws or effects are kept.
        if card_values_may_sample(stream) {
            let isolated = context.params.isolated_random_clone();
            Self::stage(
                head,
                command,
                &mut stream.clone(),
                AnalysisCardContext {
                    params: &isolated,
                    ..context
                },
            )?;
        }
        Self::stage(head, command, stream, context).map(Some)
    }

    fn stage(
        head: AnalysisHead,
        command: &str,
        stream: &mut TokenStream,
        context: AnalysisCardContext<'_>,
    ) -> Result<Self, ParseError> {
        // Only numeric operand readers apply this policy; names and output
        // expressions retain their own grammar. The flag survives deferred
        // binding and staged retries through TokenStream's owned state.
        stream.require_real_numeric_values();
        let result = Self::read_fields(head, command, stream, context);
        if matches!(result, Err(ParseError::ResourceLimit(_))) {
            return result;
        }
        if let Some(error) = stream.take_optional_numeric_failure() {
            return Err(error);
        }
        result
    }

    fn read_fields(
        head: AnalysisHead,
        command: &str,
        stream: &mut TokenStream,
        context: AnalysisCardContext<'_>,
    ) -> Result<Self, ParseError> {
        let AnalysisCardContext {
            line_num,
            logical_line,
            params,
            origin,
            spice_dialect,
            lin_exists,
            current_noise,
        } = context;
        let mut analysis = None;
        let mut further_analyses = Vec::new();
        let mut lin_analysis = None;
        let mut fft_analysis = None;
        let mut monte_carlo_source_card = None;
        let mut output_request = None;
        let mut transient_noise = None;
        let mut transient_words = TransientCardWords::default();
        let mut frequency_list = None;
        let mut collected_diagnostics = Vec::new();
        let diagnostics = &mut collected_diagnostics;
        match head {
            AnalysisHead::Op => {
                analysis = Some(AnalysisCommand::Op);
            }
            AnalysisHead::Dc => {
                let (source, spec) = parse_dc_sweep_spec(stream, line_num, params)?;

                push_xyce_inconsistent_dc_sweep_warning(
                    params,
                    diagnostics,
                    origin,
                    &source,
                    &spec,
                );

                // Optional outer sources, each sweeping the ones before it
                // at every value: .DC V1 a b s V2 a2 b2 s2 [V3 a3 b3 s3 ...]
                skip_commas(stream);
                let mut restart = take_dc_restart_option(stream, line_num, None)?;
                let mut outer = Vec::new();
                while restart.is_none() && matches!(stream.peek().kind, TokenKind::Ident(_)) {
                    let (source_n, spec_n) = parse_dc_sweep_spec(stream, line_num, params)?;
                    push_xyce_inconsistent_dc_sweep_warning(
                        params,
                        diagnostics,
                        origin,
                        &source_n,
                        &spec_n,
                    );
                    outer.push(crate::netlist::DcSecondSweep {
                        source: source_n,
                        start: spec_n.start,
                        stop: spec_n.stop,
                        step: spec_n.step,
                        mode: spec_n.mode,
                    });
                    skip_commas(stream);
                    restart = take_dc_restart_option(stream, line_num, None)?;
                }
                skip_commas(stream);
                restart = take_dc_restart_option(stream, line_num, restart)?;
                let mut outer = outer.into_iter();
                let sweep2 = outer.next();

                analysis = Some(AnalysisCommand::Dc {
                    source,
                    start: spec.start,
                    stop: spec.stop,
                    step: spec.step,
                    mode: spec.mode,
                    sweep2,
                    further_sweeps: outer.collect(),
                    restart: restart.unwrap_or(false),
                });
            }
            AnalysisHead::Ac => {
                let var_str = expect_ident(stream, line_num)?;
                if var_str.eq_ignore_ascii_case("DATA") {
                    if !stream.consume(&TokenKind::Equals) {
                        return Err(ParseError::Syntax {
                            line: line_num,
                            message: ".AC DATA requires DATA=<table-name>".to_string(),
                        });
                    }
                    let table_name = expect_ident(stream, line_num)?;
                    analysis = Some(AnalysisCommand::AcData { table_name });
                } else if var_str.eq_ignore_ascii_case("LIST") {
                    frequency_list = Some(parse_frequency_list(stream, line_num, params, ".AC")?);
                    analysis = Some(AnalysisCommand::AcData {
                        table_name: String::new(),
                    });
                } else {
                    let variation = match var_str.as_str() {
                        "LIN" => FreqVariation::Lin,
                        "OCT" => FreqVariation::Oct,
                        "DEC" => FreqVariation::Dec,
                        _ => {
                            return Err(ParseError::Syntax {
                                line: line_num,
                                message: format!("Unknown frequency variation: {}", var_str),
                            });
                        }
                    };
                    let points =
                        expect_positive_usize_value(stream, line_num, params, ".AC point count")?;
                    let start_freq = expect_value(stream, line_num, params)?;
                    let stop_freq = expect_value(stream, line_num, params)?;

                    analysis = Some(AnalysisCommand::Ac {
                        variation,
                        points,
                        start_freq,
                        stop_freq,
                    });
                }
            }
            AnalysisHead::Lin => {
                lin_analysis = Some(parse_lin_command(stream, line_num, params)?);
            }
            AnalysisHead::Qpnoise => {
                analysis = Some(qpnoise_card::parse(stream, line_num, params)?);
            }
            AnalysisHead::Qpxf => {
                analysis = Some(qpxf_card::parse(stream, line_num, params)?);
            }
            AnalysisHead::Qpac => {
                analysis = Some(qpac_card::parse(stream, line_num, params)?);
            }
            AnalysisHead::Qpsp => {
                analysis = Some(qpsp_card::parse(stream, line_num, params)?);
            }
            AnalysisHead::Psp => {
                analysis = Some(psp_card::parse(
                    stream,
                    line_num,
                    params,
                    crate::netlist::PspCarrier::Shooting,
                )?);
            }
            AnalysisHead::Hbsp => {
                analysis = Some(psp_card::parse(
                    stream,
                    line_num,
                    params,
                    crate::netlist::PspCarrier::HarmonicBalance,
                )?);
            }
            AnalysisHead::Qpss => {
                analysis = Some(qpss_card::parse(stream, line_num, params)?);
            }
            AnalysisHead::Hb => {
                analysis = Some(hb_card::parse_hb_command(stream, line_num, params)?);
            }
            AnalysisHead::Pss => {
                analysis = Some(periodic_cards::parse_pss_command(stream, line_num, params)?);
            }
            AnalysisHead::Pac => {
                analysis = Some(periodic_cards::parse_pac_command(stream, line_num, params)?);
            }
            AnalysisHead::Pxf => {
                analysis = Some(periodic_cards::parse_pxf_command(stream, line_num, params)?);
            }
            AnalysisHead::Pnoise => {
                analysis = Some(periodic_cards::parse_pnoise_command(
                    stream, line_num, params,
                )?);
            }
            AnalysisHead::Pstb => {
                analysis = Some(periodic_cards::parse_pstb_command(
                    stream, line_num, params,
                )?);
            }
            AnalysisHead::Envelope => {
                analysis = Some(periodic_cards::parse_envelope_command(
                    stream, line_num, params,
                )?);
            }
            AnalysisHead::Sp => {
                let sp = parse_sp_command(stream, line_num, params)?;
                analysis = Some(sp);
            }
            AnalysisHead::Stb => {
                analysis = Some(parse_stb_command(stream, line_num, params)?);
            }
            AnalysisHead::Disto => {
                let disto = parse_disto_command(stream, line_num, params)?;
                analysis = Some(disto);
            }
            AnalysisHead::Tran => {
                let first = expect_value(stream, line_num, params)?;
                let lone_field = match &stream.peek().kind {
                    TokenKind::Newline | TokenKind::Eof => true,
                    TokenKind::Ident(word) => {
                        word.eq_ignore_ascii_case("UIC")
                            || matches!(stream.peek_n(1).kind, TokenKind::Equals)
                            || transient_card_word_follows(stream)
                    }
                    _ => false,
                };
                // LTspice reads a lone field as `.tran 0 <Tstop>`; ngspice
                // and Xyce refuse the card, and so does a deck read with
                // Xyce expressions.
                let (step, stop) = if !lone_field {
                    (first, expect_value(stream, line_num, params)?)
                } else if spice_dialect == crate::config::SpiceDialect::BestAvailable
                    && params.expression_dialect() != crate::config::ExpressionDialect::Xyce
                {
                    (0.0, first)
                } else {
                    return Err(ParseError::Syntax {
                    line: line_num,
                    message: ".TRAN line has an unexpected number of fields\nUnrecognized dot line will be ignored"
                        .to_string(),
                });
                };
                // TSTEP=0 leaves the step to the simulator in LTspice and
                // Xyce; ngspice refuses it (transetp.c).
                if spice_dialect == crate::config::SpiceDialect::Ngspice
                    && (step.is_nan() || step <= 0.0)
                {
                    return Err(ParseError::Syntax {
                        line: line_num,
                        message: "TSTEP is invalid, must be greater than zero.".to_string(),
                    });
                }
                // A `KEY=VALUE` tail is never a positional field, so the optional
                // positionals stop at the first keyword pair rather than letting
                // a keyword whose name also parses as a value be eaten as tstart.
                let start = try_positional_transient_value(stream, params);
                let max_step = try_positional_transient_value(stream, params);
                let mut uic = consume_uic_keyword(stream);
                transient_noise = parse_transient_noise_keywords(
                    stream,
                    line_num,
                    params,
                    &mut uic,
                    &mut transient_words,
                )?;

                analysis = Some(AnalysisCommand::Tran {
                    step,
                    stop,
                    start,
                    max_step,
                    uic,
                });
            }
            AnalysisHead::Step => {
                let step_cmd = parse_step_command(stream, line_num, params)?;
                analysis = Some(AnalysisCommand::Step(step_cmd));
            }
            AnalysisHead::MonteCarlo => {
                let mut report_spans = Vec::new();
                let mc_cmd = parse_mc_command(stream, line_num, params, &mut report_spans)?;
                monte_carlo_source_card = Some(monte_carlo_identity::SourceCard::new(
                    origin,
                    logical_line,
                    &report_spans,
                ));
                analysis = Some(AnalysisCommand::MonteCarlo(mc_cmd));
            }
            AnalysisHead::Temp => {
                let temperatures = parse_temp_command(stream, line_num, params)?;
                analysis = Some(AnalysisCommand::Temp { temperatures });
            }
            AnalysisHead::Four => {
                let authored_source = remaining_command_source(stream);
                let card = parse_four_command(stream, line_num, params)?;
                output_request = Some(OutputRequest::from_four(
                    card.outputs.as_slice(),
                    origin.clone(),
                    &authored_source,
                ));
                analysis = Some(AnalysisCommand::Four {
                    fundamental: card.fundamental,
                    outputs: card.outputs,
                    num_harmonics: card.num_harmonics,
                    periods: card.periods,
                    window_from: card.window_from,
                    window_to: card.window_to,
                });
            }
            AnalysisHead::Fft => {
                let analysis = parse_fft_command(stream, line_num, params, diagnostics)?;
                output_request = Some(OutputRequest::from_fft(&analysis, origin.clone()));
                fft_analysis = Some(analysis);
            }
            AnalysisHead::Noise => {
                let noise = parse_noise_command(stream, line_num, params, &mut frequency_list)?;
                analysis = Some(noise);
            }
            AnalysisHead::Sensitivity
                if spice_dialect == crate::config::SpiceDialect::Xyce
                    && starts_xyce_sens_fields(stream) =>
            {
                let card = parse_xyce_sens_command(stream);
                for message in card.warnings {
                    diagnostics.push(ParseDiagnostic::warning_at(
                        origin.clone(),
                        "xyce-sens-field",
                        message,
                    ));
                }
                let mut objectives = card.objectives.into_iter();
                analysis = objectives.next();
                further_analyses.extend(objectives);
                if analysis.is_none() {
                    diagnostics.push(ParseDiagnostic::warning_at(
                        origin.clone(),
                        "xyce-sens-no-objective",
                        ".SENS names no OBJFUNC objective (OBJVARS and ACOBJFUNC select AC \
                         sensitivity outputs), so no DC sensitivity is computed"
                            .to_string(),
                    ));
                }
            }
            AnalysisHead::Sensitivity => {
                let sens = parse_sens_command(stream, line_num, params)?;
                analysis = Some(sens);
            }
            AnalysisHead::PoleZero => {
                let pz = parse_pz_command(stream, line_num)?;
                analysis = Some(pz);
            }
            AnalysisHead::Transfer => {
                analysis = Some(parse_tf_command(stream, line_num, params)?);
            }
            AnalysisHead::DcMatch => {
                analysis = Some(dcmatch_card::parse_dcmatch_command(
                    stream, line_num, params,
                )?);
            }
            AnalysisHead::AcMatch => {
                analysis = Some(acmatch_card::parse_acmatch_command(
                    stream, line_num, params,
                )?);
            }
        }
        let small_signal_state = if head.takes_small_signal_state() {
            let state = parse_small_signal_state(stream, line_num, params, command)?;
            if state.is_some()
                && matches!(
                    analysis,
                    Some(AnalysisCommand::AcData { .. } | AnalysisCommand::NoiseData { .. })
                )
            {
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        "{command} DATA= and LIST solve one table row per point and take no \
                         ACTIMES= or CHECKPOINT="
                    ),
                });
            }
            if let (
                Some(_),
                Some(AnalysisCommand::Stb {
                    carrier:
                        carrier @ (crate::netlist::StbCarrier::HarmonicBalance
                        | crate::netlist::StbCarrier::Shooting),
                    ..
                }),
            ) = (&state, &analysis)
            {
                let (from, steady_state) = match carrier {
                    crate::netlist::StbCarrier::Shooting => ("PSS", "shooting"),
                    _ => ("HB", "harmonic-balance"),
                };
                return Err(ParseError::Syntax {
                    line: line_num,
                    message: format!(
                        ".STB FROM={from} measures loop gain around the {steady_state} steady \
                         state and takes no ACTIMES= or CHECKPOINT="
                    ),
                });
            }
            state.map(|state| (line_num, state))
        } else {
            None
        };
        reject_unconsumed_command_tokens(stream, line_num, command)?;
        source_map_diagnostics(&mut collected_diagnostics, origin);
        let card = Self {
            analysis,
            further_analyses,
            lin_analysis,
            fft_analysis,
            monte_carlo_source_card,
            output_request,
            transient_noise,
            transient_words,
            frequency_list,
            small_signal_state,
            xyce_line: (params.expression_dialect() == crate::config::ExpressionDialect::Xyce)
                .then_some(line_num),
            diagnostics: collected_diagnostics,
        };
        card.validate_constraints(line_num, lin_exists, current_noise)?;
        Ok(card)
    }

    /// The table a `.AC` or `.NOISE` card's `LIST` reads, named by `ordinal`
    /// among the deck's lists.
    pub(super) fn take_frequency_table(&mut self, ordinal: usize) -> Option<DataTable> {
        let frequencies = self.frequency_list.take()?;
        let name = format!("LIST@{}", ordinal + 1);
        if let Some(
            AnalysisCommand::AcData { table_name } | AnalysisCommand::NoiseData { table_name, .. },
        ) = &mut self.analysis
        {
            table_name.clone_from(&name);
        }
        Some(DataTable {
            name,
            params: vec!["FREQ".to_string()],
            rows: frequencies
                .into_iter()
                .map(|frequency| vec![frequency])
                .collect(),
        })
    }

    fn validate_constraints(
        &self,
        line_num: usize,
        lin_exists: bool,
        current_noise: Option<TransientNoiseConfig>,
    ) -> Result<(), ParseError> {
        if lin_exists && self.lin_analysis.is_some() {
            return Err(ParseError::Syntax {
                line: line_num,
                message: ".LIN may appear only once in a netlist".into(),
            });
        }
        if let (Some(existing), Some(selected)) = (current_noise, self.transient_noise)
            && existing != selected
        {
            return Err(ParseError::Syntax {
                line: line_num,
                message: "this deck's .TRAN cards request different transient-noise settings; one deck plays one noise realization".into(),
            });
        }
        Ok(())
    }

    /// Publish the card's effects. A card that linearizes around a transient
    /// state returns that request, naming the card by the index it was given.
    /// `xyce_deck` is the deck's top-level Xyce analyses, for a card in the
    /// deck's top-level scope.
    pub(super) fn publish(
        self,
        sink: AnalysisCardSink<'_>,
        xyce_deck: Option<&mut XyceDeckAnalyses>,
    ) -> Option<StagedSmallSignalState> {
        let analysis_index = sink.analyses.len();
        let small_signal_state = self.small_signal_state.and_then(|(line, source)| {
            self.analysis.is_some().then_some(StagedSmallSignalState {
                line,
                request: SmallSignalStateRequest {
                    analysis_index,
                    source,
                },
            })
        });
        if let Some(analysis) = self.analysis {
            let analysis = match xyce_deck.filter(|_| self.xyce_line.is_some()) {
                Some(deck) => deck.place(sink.analyses, analysis),
                None => Some(analysis),
            };
            sink.analyses.extend(analysis);
        }
        sink.analyses.extend(self.further_analyses);
        if let Some(lin) = self.lin_analysis {
            *sink.lin_analysis = Some(lin);
        }
        if let Some(fft) = self.fft_analysis {
            sink.fft_analyses.push(fft);
        }
        if let Some(card) = self.monte_carlo_source_card {
            sink.monte_carlo_source_cards.push(card);
        }
        if let Some(request) = self.output_request {
            sink.output_requests.push(request);
        }
        if let Some(noise) = self.transient_noise {
            sink.options.transient_noise = Some(noise);
        }
        if self.transient_words.startup {
            sink.options.transient_startup_ramp = Some(LTSPICE_STARTUP_RAMP);
        }
        sink.options.steady_state.requested |= self.transient_words.steady;
        sink.options.steady_state.keep_startup |= self.transient_words.nodiscard;
        sink.diagnostics.extend(self.diagnostics);
        small_signal_state
    }
}

/// Where a deck read as Xyce published its first top-level `.DC` and
/// `.TRAN` analyses, by index in its analysis list.
///
/// Xyce reads analysis cards only in the deck's top-level scope: of a
/// subcircuit's dot-command blocks it keeps only `.IC` and `.NODESET`
/// (N_IO_CircuitBlock.C, getICNodesetList). RSpice runs a subcircuit's
/// analysis cards as analyses of their own, so such a card neither folds
/// into a top-level card nor takes its place.
#[derive(Debug, Default)]
pub(in crate::netlist::parser) struct XyceDeckAnalyses {
    dc: Option<usize>,
    tran: Option<usize>,
}

impl XyceDeckAnalyses {
    /// Place a top-level card of a deck read as Xyce. The first `.DC` or
    /// `.TRAN` card is handed back to be published, and its index noted.
    ///
    /// Xyce makes one sweep of every `.DC` card in a deck: each card's
    /// sources sweep outside those of the cards before it, so the first card
    /// is innermost (N_ANP_DCSweep.C, DCSweepFactory: "Multiple DCSweep
    /// analysis options may be applied and each generates and additional
    /// dcsweep"). A later `.DC` card is folded into the first.
    ///
    /// Xyce keeps one transient analysis: a later `.TRAN` card's values
    /// overwrite an earlier one's (N_ANP_Transient.C, TransientFactory: "if
    /// more than one of the analysis and associated lines are parsed, the
    /// second options simply overwrite the previously parsed values"). The
    /// card takes the earlier one's place, which keeps every analysis index.
    /// Xyce says nothing of it, and neither does this.
    ///
    /// Any other card is handed back.
    fn place(
        &mut self,
        analyses: &mut [AnalysisCommand],
        card: AnalysisCommand,
    ) -> Option<AnalysisCommand> {
        let first = match card {
            AnalysisCommand::Dc { .. } => &mut self.dc,
            AnalysisCommand::Tran { .. } => &mut self.tran,
            _ => return Some(card),
        };
        let Some(index) = *first else {
            *first = Some(analyses.len());
            return Some(card);
        };
        match (&mut analyses[index], card) {
            (
                AnalysisCommand::Dc {
                    sweep2,
                    further_sweeps,
                    restart,
                    ..
                },
                AnalysisCommand::Dc {
                    source,
                    start,
                    stop,
                    step,
                    mode,
                    sweep2: card_sweep2,
                    further_sweeps: card_further,
                    restart: card_restart,
                },
            ) => {
                let mut added = std::iter::once(crate::netlist::DcSecondSweep {
                    source,
                    start,
                    stop,
                    step,
                    mode,
                })
                .chain(card_sweep2)
                .chain(card_further);
                if sweep2.is_none() {
                    *sweep2 = added.next();
                }
                further_sweeps.extend(added);
                *restart |= card_restart;
                None
            }
            (earlier @ AnalysisCommand::Tran { .. }, card @ AnalysisCommand::Tran { .. }) => {
                *earlier = card;
                None
            }
            (_, card) => Some(card),
        }
    }
}

impl AnalysisHead {
    /// The small-signal cards that may linearize around a transient state.
    const fn takes_small_signal_state(self) -> bool {
        matches!(
            self,
            Self::Ac
                | Self::Noise
                | Self::Transfer
                | Self::Sp
                | Self::Stb
                | Self::PoleZero
                | Self::Sensitivity
                | Self::Disto
        )
    }
}

/// Read `.DC`'s `RESTART=YES|NO` when it is the next token pair.
///
/// `previous` is a value an earlier position of the same card already read; a
/// second spelling of the keyword is refused rather than one silently winning.
fn take_dc_restart_option(
    stream: &mut TokenStream,
    line_num: usize,
    previous: Option<bool>,
) -> Result<Option<bool>, ParseError> {
    let is_restart = matches!(
        &stream.peek().kind,
        TokenKind::Ident(word) if word.eq_ignore_ascii_case("RESTART")
    ) && stream.peek_n(1).kind == TokenKind::Equals;
    if !is_restart {
        return Ok(previous);
    }
    if previous.is_some() {
        return Err(ParseError::Syntax {
            line: line_num,
            message: ".DC accepts RESTART= at most once".to_string(),
        });
    }
    stream.advance();
    stream.advance();
    let value = match &stream.peek().kind {
        TokenKind::Ident(word) if word.eq_ignore_ascii_case("YES") => true,
        TokenKind::Ident(word) if word.eq_ignore_ascii_case("NO") => false,
        TokenKind::Number(value) if *value == 1.0 => true,
        TokenKind::Number(value) if *value == 0.0 => false,
        _ => {
            return Err(ParseError::Syntax {
                line: line_num,
                message: ".DC RESTART= must be YES or NO".to_string(),
            });
        }
    };
    stream.advance();
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dc_restart(line: &str) -> Result<bool, ParseError> {
        let mut state = ParseState::new();
        parse(&mut state, line)?;
        match state.analyses.last() {
            Some(AnalysisCommand::Dc { restart, .. }) => Ok(*restart),
            other => panic!("expected a .DC card, got {other:?}"),
        }
    }

    #[test]
    fn dc_restart_parses_after_either_sweep_and_defaults_to_carry() {
        assert!(!dc_restart(".dc v1 0 1 0.1").unwrap());
        assert!(dc_restart(".dc v1 0 1 0.1 restart=yes").unwrap());
        assert!(!dc_restart(".dc v1 0 1 0.1 RESTART=NO").unwrap());
        assert!(dc_restart(".dc v1 0 1 0.1 v2 0 2 1 RESTART=YES").unwrap());
        assert!(dc_restart(".dc v1 0 1 0.1 restart=yes restart=no").is_err());
        assert!(dc_restart(".dc v1 0 1 0.1 restart=maybe").is_err());
        assert!(dc_restart(".dc v1 0 1 0.1 v2 0 2 1 v3 0 1 1 restart=yes").unwrap());
    }

    /// Xyce runs the last `.TRAN` card in the first one's place; every other
    /// dialect keeps both.
    #[test]
    fn xyce_runs_the_last_tran_card() {
        let mut state = ParseState::new();
        state
            .params
            .set_expression_dialect(crate::config::ExpressionDialect::Xyce);
        for card in [".tran 10ns 1us", ".op", ".tran 10ns 2us"] {
            parse(&mut state, card).unwrap();
        }
        assert!(
            matches!(
                state.analyses.as_slice(),
                [AnalysisCommand::Tran { stop, .. }, AnalysisCommand::Op] if *stop == 2e-6
            ),
            "{:?}",
            state.analyses
        );
        assert!(state.diagnostics.is_empty(), "{:?}", state.diagnostics);

        let mut state = ParseState::new();
        for card in [".tran 10ns 1us", ".tran 10ns 2us"] {
            parse(&mut state, card).unwrap();
        }
        assert_eq!(state.analyses.len(), 2);
    }

    /// Xyce reads analysis cards only at the top level. A subcircuit's
    /// `.DC` and `.TRAN` cards stay analyses of their own: the top-level
    /// cards fold into the first top-level card of their kind.
    #[test]
    fn xyce_folds_only_top_level_dc_and_tran_cards() {
        let deck = "Scopes\n.subckt cell p\n.DC V1 0 1 1\n.TRAN 1n 10n\n.ends\n\
                    .DC V2 0 1 1\n.TRAN 1n 20n\n.DC V3 0 2 1\n.TRAN 1n 30n\n.end\n";
        let netlist = crate::netlist::Netlist::parse_with_options(
            deck,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .unwrap();
        let shapes = netlist
            .analyses
            .iter()
            .map(|analysis| match analysis {
                AnalysisCommand::Dc {
                    source,
                    sweep2,
                    further_sweeps,
                    ..
                } => format!(
                    "DC {}{}",
                    source.to_ascii_uppercase(),
                    sweep2
                        .iter()
                        .chain(further_sweeps)
                        .map(|sweep| format!(" {}", sweep.source.to_ascii_uppercase()))
                        .collect::<String>()
                ),
                AnalysisCommand::Tran { stop, .. } => format!("TRAN {stop:e}"),
                other => panic!("unexpected analysis {other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(shapes, ["DC V1", "TRAN 1e-8", "DC V2 V3", "TRAN 3e-8"]);
    }

    /// Xyce nests each `.DC` card outside the ones before it; every other
    /// dialect keeps them as separate sweeps.
    #[test]
    fn xyce_nests_successive_dc_cards_with_the_first_innermost() {
        let cards = [".dc v4 0 3 3", ".dc v3 0 3 3 v2 0 3 3", ".dc v1 0 1 1"];
        let mut state = ParseState::new();
        state
            .params
            .set_expression_dialect(crate::config::ExpressionDialect::Xyce);
        for card in cards {
            parse(&mut state, card).unwrap();
        }
        let [
            AnalysisCommand::Dc {
                source,
                sweep2: Some(second),
                further_sweeps,
                ..
            },
        ] = state.analyses.as_slice()
        else {
            panic!("Xyce makes one sweep, got {:?}", state.analyses);
        };
        let outer = std::iter::once(second)
            .chain(further_sweeps)
            .map(|sweep| sweep.source.as_str())
            .collect::<Vec<_>>();
        assert_eq!((source.as_str(), outer), ("V4", vec!["V3", "V2", "V1"]));

        let mut state = ParseState::new();
        for card in cards {
            parse(&mut state, card).unwrap();
        }
        assert_eq!(state.analyses.len(), 3);
    }

    /// Xyce and LTspice nest any further sources on one card outside the
    /// second, in card order.
    #[test]
    fn a_dc_card_names_any_number_of_sources_each_outside_the_last() {
        let mut state = ParseState::new();
        parse(&mut state, ".dc v1 0 1 1 v2 0 2 1, v3 0 1 1 v4 list 1 2 3").unwrap();
        let [
            AnalysisCommand::Dc {
                source,
                sweep2: Some(second),
                further_sweeps,
                ..
            },
        ] = state.analyses.as_slice()
        else {
            panic!("expected one .DC card, got {:?}", state.analyses);
        };
        assert_eq!(source, "V1");
        assert_eq!(second.source, "V2");
        let further = further_sweeps
            .iter()
            .map(|sweep| (sweep.source.as_str(), sweep.spec().points()))
            .collect::<Vec<_>>();
        assert_eq!(
            further,
            [("V3", vec![0.0, 1.0]), ("V4", vec![1.0, 2.0, 3.0])]
        );

        let mut state = ParseState::new();
        parse(&mut state, ".dc v1 0 1 1 v2 0 2 1").unwrap();
        assert!(matches!(
            state.analyses.as_slice(),
            [AnalysisCommand::Dc { sweep2: Some(_), further_sweeps, .. }] if further_sweeps.is_empty()
        ));
        assert!(parse(&mut ParseState::new(), ".dc v1 0 1 1 v2 0 2 1 v3 0 1").is_err());
    }

    fn parse(state: &mut ParseState, line: &str) -> Result<(), ParseError> {
        let mut stream = TokenStream::new(tokenize(line).unwrap());
        let command = expect_ident(&mut stream, 7)?;
        let card = ParsedAnalysisCard::parse(
            &command,
            &mut stream,
            AnalysisCardContext {
                line_num: 7,
                logical_line: line,
                params: &state.params,
                origin: &NetlistSourceLocation::in_memory(7),
                spice_dialect: crate::config::SpiceDialect::BestAvailable,
                lin_exists: state.lin_analysis.is_some(),
                current_noise: state.options.transient_noise,
            },
        )?
        .unwrap();
        card.publish(
            AnalysisCardSink {
                analyses: &mut state.analyses,
                monte_carlo_source_cards: &mut state.monte_carlo_source_cards,
                lin_analysis: &mut state.lin_analysis,
                fft_analyses: &mut state.fft_analyses,
                output_requests: &mut state.output_requests,
                diagnostics: &mut state.diagnostics,
                options: &mut state.options,
            },
            Some(state.analysis_cards.xyce_deck()),
        );
        Ok(())
    }

    fn reference() -> ParamContext {
        let mut params = ParamContext::new();
        params.set_random_seed(37);
        params
    }

    #[test]
    fn late_card_failures_publish_no_analysis_or_auxiliary_effects() {
        for card in [
            ".OP extra",
            ".AC DATA=grid extra",
            ".DC V1 1 0 1 V2 0 {missing} 1",
            ".TRAN 1n 1u NOISEFMAX=1meg extra",
            ".FFT v(out) START=-1 NP=32 extra",
            ".MC 2 uniform .1 seed 37 extra",
        ] {
            let mut state = ParseState::new();
            state.params.set_expression_dialect(ExpressionDialect::Xyce);
            assert!(parse(&mut state, card).is_err(), "{card}");
            assert!(state.analyses.is_empty(), "{card}");
            assert!(state.diagnostics.is_empty(), "{card}");
            assert!(state.fft_analyses.is_empty(), "{card}");
            assert!(state.monte_carlo_source_cards.is_empty(), "{card}");
            assert!(state.output_requests.is_empty(), "{card}");
            assert!(state.lin_analysis.is_none(), "{card}");
            assert!(state.options.transient_noise.is_none(), "{card}");
        }
    }

    #[test]
    fn a_failed_sampled_card_retries_without_advancing_the_live_stream() {
        for expression in ["aunif(0,1)", "limit(0,1)", "sample(0)"] {
            let mut state = ParseState::new();
            state.params = reference();
            state
                .params
                .define_function("sample", vec!["X".into()], "x+aunif(0,1)");
            let expected = reference();
            let source = format!(".DC V1 {{{expression}}} {{stop}} 1");
            assert!(parse(&mut state, &source).is_err());
            assert!(state.analyses.is_empty());
            state.params.set("stop", 2.0);
            parse(&mut state, &source).unwrap();
            let sampled = eval_expression(
                if expression == "sample(0)" {
                    "aunif(0,1)"
                } else {
                    expression
                },
                &expected,
            )
            .unwrap();
            let AnalysisCommand::Dc { start, .. } = state.analyses[0] else {
                panic!("DC card")
            };
            assert_eq!(start, sampled);
            assert_eq!(
                eval_expression("aunif(0,1)", &state.params).unwrap(),
                eval_expression("aunif(0,1)", &expected).unwrap()
            );
        }
    }

    #[test]
    fn rejected_cross_card_noise_settings_keep_prior_state_and_random_position() {
        let mut state = ParseState::new();
        state.params = reference();
        parse(&mut state, ".TRAN 1n 1u NOISEFMAX=1meg").unwrap();
        let original = state.options.transient_noise;
        assert!(parse(&mut state, ".TR 1n 1u NOISEFMAX={aunif(2e6,1)}").is_err());
        assert_eq!(state.analyses.len(), 1);
        assert_eq!(state.options.transient_noise, original);
        assert_eq!(
            eval_expression("aunif(0,1)", &state.params).unwrap(),
            eval_expression("aunif(0,1)", &reference()).unwrap()
        );
    }

    #[test]
    fn duplicate_lin_failure_keeps_the_first_card() {
        let mut state = ParseState::new();
        parse(&mut state, ".LIN SPARCALC=0").unwrap();
        let error = parse(&mut state, ".LIN SPARCALC=0").unwrap_err();
        assert!(error.to_string().contains("only once"), "{error}");
        assert!(matches!(state.lin_analysis, Some(LinAnalysis::AcOnly)));
        assert!(state.analyses.is_empty());
    }

    #[test]
    fn completed_cards_keep_diagnostic_and_output_owner_order() {
        let mut state = ParseState::new();
        state.params.set_expression_dialect(ExpressionDialect::Xyce);
        parse(&mut state, ".DC V1 1 0 1 V2 2 0 1").unwrap();
        parse(&mut state, ".FOURIER 1k V(out)").unwrap();
        parse(&mut state, ".FFT V(out) START=-1 NP=32").unwrap();
        parse(&mut state, ".MC 2 uniform .1 seed 37").unwrap();
        assert_eq!(state.analyses.len(), 3);
        assert_eq!(state.monte_carlo_source_cards.len(), 1);
        assert_eq!(state.fft_analyses.len(), 1);
        assert_eq!(state.output_requests.len(), 2);
        assert_eq!(state.diagnostics.len(), 3);
        assert!(state.diagnostics[0].message.contains("V1"));
        assert!(state.diagnostics[1].message.contains("V2"));
        assert!(state.diagnostics[2].message.contains("START"));
    }

    /// A LIN sweep of N points is N points in every dialect, as Xyce,
    /// LTspice, QSPICE and ngspice's noise analysis step it. The analyses
    /// only ngspice runs keep its counts: `.SP LIN 2` is one point
    /// (span.c:417-428) and `.DISTO LIN N` is N + 2 (distoan.c:79-85).
    #[test]
    fn a_lin_sweep_keeps_each_analysis_point_count() {
        use crate::config::SpiceDialect;
        let points = |dialect: SpiceDialect, card: &str| {
            let netlist = crate::netlist::Netlist::parse_with_options(
                &format!(
                    "lin sweep\nV1 in 0 AC 1{}\nR1 in 0 1k\n{card}\n.end\n",
                    if card.starts_with(".SP") {
                        " PORTNUM 1 Z0 50"
                    } else {
                        ""
                    }
                ),
                crate::netlist::NetlistParseOptions {
                    spice_dialect: Some(dialect),
                    ..Default::default()
                },
            )
            .expect("sweep deck parses");
            match netlist.analyses.as_slice() {
                [AnalysisCommand::Ac { points, .. }]
                | [AnalysisCommand::Noise { points, .. }]
                | [AnalysisCommand::Sp { points, .. }]
                | [AnalysisCommand::Disto { points, .. }] => *points,
                other => panic!("expected one sweep, got {other:?}"),
            }
        };
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            assert_eq!(points(dialect, ".AC LIN 2 100 1k"), 2, "{dialect:?}");
            assert_eq!(points(dialect, ".AC LIN 3 100 1k"), 3, "{dialect:?}");
            assert_eq!(points(dialect, ".AC DEC 2 100 1k"), 2, "{dialect:?}");
            assert_eq!(
                points(dialect, ".NOISE V(in) V1 LIN 2 100 1k"),
                2,
                "{dialect:?}"
            );
            assert_eq!(points(dialect, ".SP LIN 2 100 1k"), 1, "{dialect:?}");
            assert_eq!(points(dialect, ".SP LIN 3 100 1k"), 3, "{dialect:?}");
            assert_eq!(points(dialect, ".DISTO LIN 2 1k 4k"), 4, "{dialect:?}");
            assert_eq!(points(dialect, ".DISTO LIN 3 1k 4k"), 5, "{dialect:?}");
            assert_eq!(points(dialect, ".DISTO DEC 2 1k 4k"), 2, "{dialect:?}");
        }
    }

    #[test]
    fn an_analysis_directive_is_a_card_the_parser_makes_a_study_of() {
        for keyword in [".tran", ".TR", ".ac", ".Op", ".noise", ".step", ".four"] {
            assert!(is_analysis_directive(keyword), "{keyword}");
        }
        for keyword in [
            ".nodeset", ".ic", ".param", ".options", ".model", "tran", "R1",
        ] {
            assert!(!is_analysis_directive(keyword), "{keyword}");
        }
    }

    #[test]
    fn each_analysis_spelling_is_one_card_s_and_written_as_a_deck_writes_it() {
        for card in ANALYSIS_KEYWORDS {
            assert!(!card.spellings.is_empty());
            for spelling in card.spellings {
                assert!(spelling.starts_with('.'), "{spelling}");
                assert_eq!(*spelling, spelling.to_ascii_lowercase());
                let reader =
                    analysis_keyword(&spelling.to_ascii_uppercase()).expect("its own card");
                assert!(
                    std::ptr::eq(reader, card),
                    "{spelling} is read as another card"
                );
            }
        }
    }
}
