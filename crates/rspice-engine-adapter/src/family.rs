//! Analysis families this executor runs, and how each authored card becomes
//! one shared [`AnalysisResultDocument`].
//!
//! The request names one family. The canonical [`DeckPlan`] names the authored
//! cards and their identities, and this module is the single place that turns
//! one materialized card into an engine call and a typed result projection.
//! Nothing here decides what a directive *means*: the configuration types, the
//! runners, and the result projections all belong to `rspice-core`.
//!
//! A card is not always one document: [`DirectiveProjection`] carries the
//! card's own result plus every document produced beside it, so `.SP DONOISE`
//! publishes its port-noise sweep and a transient publishes one Fourier
//! document per authored `.FOUR` operand and one spectrum per authored `.FFT`
//! card.
//!
//! A family the shared result contract cannot express is listed in
//! [`unmapped_deck_card`] with the exact core API that is missing, and is
//! refused before any solver work rather than executed into a lossy artifact.

use rspice_core::abort_signal::AbortSignal;
use rspice_core::analysis::{Distribution, HbConfig, PacConfig, PssConfig, StbConfig};
use rspice_core::engine::SensitivityCardResult;
use rspice_core::execution::result_document::{AxisValues, DcSweepAxisDocument};
use rspice_core::execution::{
    AnalysisInstanceId, AnalysisKind as PlannedAnalysisKind, AnalysisResultDocument,
    AnalysisResultDocumentBuilder, AnalysisResultKind, DeckPlan, MaterializedAnalysis, ResultAxis,
    ResultAxisKind, RunCoordinateId, SignalUnit,
};
use rspice_core::netlist::{
    AnalysisCommand, DcSecondSweep, DcSweepSpec, ElementKind, FftFormat, MonteCarloDistribution,
    PspCarrier, StbCarrier,
};
use rspice_core::{Engine, Netlist, SimulationError};

use crate::failure::{DirectiveFailure, check_abort, map_result_document_error};

/// Accepted samples one analysis may retain before the bounded resource
/// outcome replaces an unbounded waveform.
const MAX_SERIES_SAMPLES: usize = 2_000_000;

//=============================================================================
// Requested families
//=============================================================================

/// One analysis family the request may select, in its wire spelling.
///
/// The wire name selects a planned analysis kind; the plan, not this table,
/// decides which authored cards carry that kind and what identity each gets.
pub const REQUEST_KINDS: &[(&str, PlannedAnalysisKind)] = &[
    ("operating_point", PlannedAnalysisKind::Op),
    ("dc_sweep", PlannedAnalysisKind::Dc),
    ("ac_small_signal", PlannedAnalysisKind::Ac),
    ("transient", PlannedAnalysisKind::Tran),
    ("noise", PlannedAnalysisKind::Noise),
    ("distortion", PlannedAnalysisKind::Distortion),
    ("transfer_function", PlannedAnalysisKind::TransferFunction),
    ("stability", PlannedAnalysisKind::Stb),
    ("sensitivity", PlannedAnalysisKind::Sensitivity),
    ("pole_zero", PlannedAnalysisKind::PoleZero),
    ("monte_carlo", PlannedAnalysisKind::MonteCarlo),
    ("harmonic_balance", PlannedAnalysisKind::HarmonicBalance),
    ("pss", PlannedAnalysisKind::Pss),
    ("pac", PlannedAnalysisKind::Pac),
    ("pxf", PlannedAnalysisKind::Pxf),
    ("hbxf", PlannedAnalysisKind::Hbxf),
    ("psp", PlannedAnalysisKind::Psp),
    ("hbsp", PlannedAnalysisKind::Hbsp),
    ("pstb", PlannedAnalysisKind::Pstb),
    ("pnoise", PlannedAnalysisKind::PNoise),
    ("s_parameters", PlannedAnalysisKind::Sp),
    ("envelope", PlannedAnalysisKind::Envelope),
    ("dc_match", PlannedAnalysisKind::DcMatch),
    ("ac_match", PlannedAnalysisKind::AcMatch),
];

/// Wire spellings this build recognizes but deliberately does not run, each
/// with the reason an operator needs to act on it.
pub const REFUSED_REQUEST_KINDS: &[(&str, &str)] = &[
    ("mixed_signal", MIXED_SIGNAL_IS_TRANSIENT),
    ("qpss", QUASIPERIODIC_ADAPTER_UNAVAILABLE),
    ("qpac", QUASIPERIODIC_ADAPTER_UNAVAILABLE),
    ("qpxf", QUASIPERIODIC_ADAPTER_UNAVAILABLE),
    ("qpnoise", QUASIPERIODIC_ADAPTER_UNAVAILABLE),
    ("qpsp", QUASIPERIODIC_ADAPTER_UNAVAILABLE),
    ("port_noise", PORT_NOISE_IS_AN_SP_RESULT),
    ("fourier", POST_PROCESS_IS_A_TRANSIENT_RESULT),
    ("fft", POST_PROCESS_IS_A_TRANSIENT_RESULT),
];

const QUASIPERIODIC_ADAPTER_UNAVAILABLE: &str = "Quasiperiodic result documents are available in core, but this engine adapter has no quasiperiodic execution route.";

const MIXED_SIGNAL_IS_TRANSIENT: &str = "A mixed-signal deck is a transient: request the transient kind. This engine build has no \
     separate mixed-signal analysis, and running one under its own name would report an \
     analysis the deck never authored.";

/// Families whose result is a second document produced by another card.
///
/// These are published, but they are not analyses a request selects: the
/// canonical plan mints no analysis slot for them, so there is no directive in
/// the deck for a request of this kind to match. Requesting the parent family
/// runs the card that produces them and publishes them beside its own result.
const PORT_NOISE_IS_AN_SP_RESULT: &str = "Port noise is the .SP card's second result document, not an analysis of its own: request the \
     s_parameters kind and author DONOISE on the card. The port-noise document is then published \
     beside the scattering one under the same analysis identity.";

const POST_PROCESS_IS_A_TRANSIENT_RESULT: &str = "\
     .FOUR and .FFT post-process a transient rather than being analyses of their own: request the \
     transient kind and author the cards. Their documents are then published beside the \
     transient's, each under the identity the canonical plan minted for it.";

/// Resolve one wire analysis kind.
pub fn planned_kind_for_request(kind: &str) -> Option<PlannedAnalysisKind> {
    REQUEST_KINDS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, planned)| *planned)
}

/// The reason a recognized wire kind is refused, when it is.
pub fn refusal_for_request(kind: &str) -> Option<&'static str> {
    REFUSED_REQUEST_KINDS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, reason)| *reason)
}

/// Wire spelling of one planned analysis kind, for response labelling.
pub fn request_kind_name(kind: PlannedAnalysisKind) -> Option<&'static str> {
    let kind = if kind == PlannedAnalysisKind::ImplicitOp {
        PlannedAnalysisKind::Op
    } else {
        kind
    };
    REQUEST_KINDS
        .iter()
        .find(|(_, planned)| *planned == kind)
        .map(|(name, _)| *name)
}

/// Whether one planned analysis identity answers the requested family.
///
/// An implicit operating point is the deck's own OP when it authored none, so
/// an `operating_point` request selects it exactly as it selects `.OP`.
pub fn matches_request(requested: PlannedAnalysisKind, planned: PlannedAnalysisKind) -> bool {
    planned == requested
        || (requested == PlannedAnalysisKind::Op && planned == PlannedAnalysisKind::ImplicitOp)
}

/// A swept `.TF` card's result is a frequency response per source, which no
/// shared result document carries yet.
const SWEPT_TRANSFER_FUNCTION_UNMAPPED: &str = "This runner does not sweep a transfer \
     function; run the swept card from Simulate, or name an input source in place of the sweep.";

/// Dot-command spelling and refusal reason for an authored card this build has
/// no lossless result mapping for.
///
/// Quasiperiodic cards have shared documents but still need this surface's
/// carrier execution adapter. Refuse the deck before any solver work.
pub fn unmapped_deck_card(command: &AnalysisCommand) -> Option<(&'static str, &'static str)> {
    if let AnalysisCommand::Tf { sweep: Some(_), .. } = command {
        return Some((".TF", SWEPT_TRANSFER_FUNCTION_UNMAPPED));
    }
    let name = match command {
        AnalysisCommand::Qpss(_) => ".QPSS",
        AnalysisCommand::Qpac(_) => ".QPAC",
        AnalysisCommand::Qpxf(_) => ".QPXF",
        AnalysisCommand::Qpnoise(_) => ".QPNOISE",
        AnalysisCommand::Qpsp(_) => ".QPSP",
        _ => return None,
    };
    Some((name, QUASIPERIODIC_ADAPTER_UNAVAILABLE))
}

//=============================================================================
// Directive execution
//=============================================================================

/// One executed card's typed projection.
///
/// A card is not always one document. `.SP DONOISE` produces the scattering
/// sweep and the port-noise sweep, and a transient produces one Fourier
/// spectrum per authored `.FOUR` operand and one `.FFT` spectrum per authored
/// `.FFT` card. Each of those is a complete shared result document with its own
/// analysis identity, published beside the parent rather than folded into it,
/// so the whole set is staged in the one artifact transaction the parent's own
/// document is staged in.
pub(crate) struct DirectiveProjection {
    /// The card's own shared result document, with its family payload and
    /// series.
    pub(crate) builder: AnalysisResultDocumentBuilder,
    /// Documents this card produced beside its own, in publication order.
    pub(crate) children: Vec<ChildDocument>,
}

/// One shared result document published beside its parent card's.
pub(crate) struct ChildDocument {
    /// Artifact namespace component this document publishes under, appended to
    /// the parent's own artifact stem.
    ///
    /// A child with an analysis identity of its own uses that identity's tag;
    /// a child that shares its parent's identity — port noise is the `.SP`
    /// card's second result and carries the card's own identity — uses its
    /// result family, which is what distinguishes the two.
    pub(crate) namespace: String,
    pub(crate) builder: AnalysisResultDocumentBuilder,
}

impl From<AnalysisResultDocumentBuilder> for DirectiveProjection {
    fn from(builder: AnalysisResultDocumentBuilder) -> Self {
        Self {
            builder,
            children: Vec::new(),
        }
    }
}

/// Execute one materialized card and project its result.
///
/// `peers` are the other analyses materialized at the same coordinate; a
/// `.PAC` or `.ENVELOPE` card reads its upstream periodic card from them so
/// the large-signal operating point comes from the deck's own configuration
/// rather than from a re-derived default. `plan` is the deck's canonical plan,
/// which is what names the post-process documents a card publishes beside its
/// own.
#[allow(clippy::too_many_arguments)]
// Every argument is an independent input the projection needs, and moving the
// same list into a struct one call earlier would not reduce it.
pub(crate) fn run_directive(
    engine: &Engine,
    netlist: &Netlist,
    plan: &DeckPlan,
    analysis: &MaterializedAnalysis,
    peers: &[MaterializedAnalysis],
    coordinate: RunCoordinateId,
    abort: &dyn AbortSignal,
) -> Result<DirectiveProjection, DirectiveFailure> {
    check_abort(abort)?;
    let id = analysis.id();
    let Some(command) = analysis.command() else {
        if analysis.id().kind() != PlannedAnalysisKind::ImplicitOp {
            return Err(DirectiveFailure::ResultDocument(
                "the canonical materializer omitted a requested authored directive".to_owned(),
            ));
        }
        return operating_point(engine, netlist, id, abort).map(DirectiveProjection::from);
    };
    if let Some((card, reason)) = unmapped_deck_card(command) {
        return Err(DirectiveFailure::UnsupportedForm(format!(
            "The deck authors a {card} card ({id}). {reason}"
        )));
    }
    let sweep_frequencies = |variation, points, start, stop| {
        rspice_core::analysis::ac::AcSweepProfile::for_command(netlist, command)
            .frequencies(
                variation,
                points,
                start,
                stop,
                engine.config().resource_limits.max_result_values,
                abort,
            )
            .map_err(DirectiveFailure::FrequencyGrid)
    };
    let projection = match command {
        AnalysisCommand::Op => operating_point(engine, netlist, id, abort),
        AnalysisCommand::Dc {
            source,
            start,
            stop,
            step,
            mode,
            sweep2,
            further_sweeps,
            restart,
        } => {
            let primary = DcSweepSpec {
                start: *start,
                stop: *stop,
                step: *step,
                mode: mode.clone(),
                restart: *restart,
            };
            let outer = DcSecondSweep::nested(sweep2.as_ref(), further_sweeps);
            let points = engine.run_nested_dc_sweep_spec_with_report_and_abort(
                netlist, source, &primary, &outer, abort,
            )?;
            if points.len() > MAX_SERIES_SAMPLES {
                return Err(DirectiveFailure::SeriesBudget);
            }
            // Every authored sweep variable is declared, outermost first, so
            // the shared document keeps the outer sources instead of losing
            // them, and the core constructor checks the flattened grid
            // against the card.
            let mut axes = Vec::new();
            for outer in outer.iter().rev() {
                axes.push(DcSweepAxisDocument {
                    name: outer.source.trim().to_ascii_lowercase(),
                    unit: sweep_axis_unit(netlist, &outer.source),
                    value_count: outer.spec().points().len(),
                });
            }
            axes.push(DcSweepAxisDocument {
                name: source.trim().to_ascii_lowercase(),
                unit: sweep_axis_unit(netlist, source),
                value_count: primary.points().len(),
            });
            let mut builder = AnalysisResultDocument::from_nested_dc_sweep(id, &axes, &points)
                .map_err(map_result_document_error)?;
            // Each outer coordinate at every point: a source holds each value
            // for one full sweep of every source inside it.
            let mut held = primary.points().len();
            let mut outer_axes = Vec::with_capacity(outer.len());
            for outer in &outer {
                let coordinates = outer.spec().points();
                let values: Vec<f64> = coordinates
                    .iter()
                    .flat_map(|&value| std::iter::repeat_n(value, held))
                    .cycle()
                    .take(points.len())
                    .collect();
                held = held.saturating_mul(coordinates.len());
                outer_axes.push(
                    ResultAxis::new(
                        format!("sweep:{}", outer.source.trim().to_ascii_lowercase()),
                        outer.source.trim(),
                        ResultAxisKind::SweepValue,
                        sweep_axis_unit(netlist, &outer.source),
                        AxisValues::Real { values },
                    )
                    .map_err(map_result_document_error)?,
                );
            }
            for axis in outer_axes.into_iter().rev() {
                builder = builder.axis(axis);
            }
            Ok(builder)
        }
        AnalysisCommand::Ac {
            variation,
            points,
            start_freq,
            stop_freq,
        } => {
            let frequencies = sweep_frequencies(*variation, *points, *start_freq, *stop_freq)?;
            let results = engine.run_ac_with_abort(netlist, &frequencies, abort)?;
            AnalysisResultDocument::from_ac(id, &results).map_err(map_result_document_error)
        }
        AnalysisCommand::AcData { table_name } => {
            // The table supplies the frequency grid and may override circuit
            // parameters per row. The per-row netlists the engine returns are
            // the deck's own materialization, not a second interpretation, so
            // the result projection is the ordinary AC one.
            let (_rows, results) = engine.run_ac_data_with_abort(netlist, table_name, abort)?;
            AnalysisResultDocument::from_ac(id, &results).map_err(map_result_document_error)
        }
        AnalysisCommand::Tran {
            step,
            stop,
            start,
            max_step,
            uic,
        } => {
            let ceiling = rspice_core::execution::resolve_policy_transient_maximum_step(
                engine
                    .resolved_for_netlist(netlist)
                    .config()
                    .resolved_transient_numerical_policy()
                    .timestep,
                *step,
                *stop,
                *start,
                *max_step,
            )
            .map_err(|error| DirectiveFailure::InvalidAnalysis(error.to_string()))?;
            let result = engine.run_tran_with_startup_mode_and_abort(
                netlist,
                *stop,
                ceiling,
                rspice_core::engine::TransientStartupMode::from_uic(*uic),
                abort,
            )?;
            if result.time.len() > MAX_SERIES_SAMPLES {
                return Err(DirectiveFailure::SeriesBudget);
            }
            validate_fft_result_sequence(netlist, &result.fft_results, *stop, abort)?;
            // Each authored `.FFT` card is its own analysis instance, bound by
            // the plan to this transient. Core pairs each spectrum with the
            // identity the planner minted for it and declares the unit its
            // coefficients carry, so nothing here counts cards a second time.
            let spectra = rspice_core::execution::planned_transient_fft_spectra(
                plan,
                id,
                &result.fft_results,
                abort,
            )?;
            let mut fft_children = Vec::new();
            fft_children
                .try_reserve_exact(spectra.len())
                .map_err(|_| DirectiveFailure::SeriesBudget)?;
            let mut fft_references = Vec::new();
            fft_references
                .try_reserve_exact(spectra.len())
                .map_err(|_| DirectiveFailure::SeriesBudget)?;
            for spectrum in &spectra {
                check_abort(abort)?;
                fft_references.push(rspice_core::execution::result_document::FftChildReference {
                    analysis: spectrum.analysis,
                    output_name: spectrum.result.output_name.clone(),
                });
                fft_children.push(ChildDocument {
                    namespace: spectrum.analysis.tag(),
                    builder: AnalysisResultDocument::from_transient_fft(
                        spectrum.analysis,
                        spectrum.parent,
                        spectrum.output_unit.clone(),
                        spectrum.result,
                    )
                    .map_err(map_result_document_error)?,
                });
            }
            // Each authored `.FOUR` operand is its own analysis instance with
            // its own identity, bound by the plan to this transient. The core
            // entry point owns the `.FOUR`-to-transient-column grammar and
            // returns each spectrum already carrying the identity the planner
            // minted for it.
            let fourier = rspice_core::execution::evaluate_planned_fourier_with_abort(
                plan,
                netlist,
                id,
                &result,
                engine.config().resource_limits,
                abort,
            )?;
            let mut children = fft_children;
            children
                .try_reserve_exact(fourier.len())
                .map_err(|_| DirectiveFailure::SeriesBudget)?;
            for spectrum in &fourier {
                check_abort(abort)?;
                children.push(ChildDocument {
                    namespace: spectrum.analysis.tag(),
                    builder: AnalysisResultDocument::from_fourier(
                        spectrum.analysis,
                        spectrum.parent,
                        &spectrum.output,
                        spectrum.output_unit.clone(),
                        &spectrum.result,
                    )
                    .map_err(map_result_document_error)?,
                });
            }
            return AnalysisResultDocument::from_transient_in_units(
                id,
                &result,
                &engine.module_variable_units(),
                None,
                fft_references,
            )
            .map_err(map_result_document_error)
            .map(|builder| DirectiveProjection { builder, children });
        }
        AnalysisCommand::Noise {
            output_node,
            reference_node,
            input_source,
            variation,
            points,
            start_freq,
            stop_freq,
        } => {
            let frequencies = sweep_frequencies(*variation, *points, *start_freq, *stop_freq)?;
            let results = engine.run_noise_named_with_input_source_and_abort(
                netlist,
                output_node,
                reference_node.as_deref(),
                input_source,
                &frequencies,
                netlist
                    .options
                    .temp
                    .map_or(engine.config().temperature, |temp| {
                        rspice_core::constants::celsius_to_kelvin(temp)
                    }),
                abort,
            )?;
            AnalysisResultDocument::from_noise(id, &results).map_err(map_result_document_error)
        }
        AnalysisCommand::NoiseData {
            output_node,
            reference_node,
            input_source,
            table_name,
        } => {
            let (_rows, results) = engine.run_noise_data_named_with_input_source_and_abort(
                netlist,
                output_node,
                reference_node.as_deref(),
                input_source,
                table_name,
                netlist
                    .options
                    .temp
                    .map_or(engine.config().temperature, |temp| {
                        rspice_core::constants::celsius_to_kelvin(temp)
                    }),
                abort,
            )?;
            AnalysisResultDocument::from_noise(id, &results).map_err(map_result_document_error)
        }
        AnalysisCommand::Disto {
            variation,
            points,
            start_freq,
            stop_freq,
            f2_over_f1,
        } => {
            let frequencies = sweep_frequencies(*variation, *points, *start_freq, *stop_freq)?;
            let result =
                engine.run_distortion_with_abort(netlist, &frequencies, *f2_over_f1, abort)?;
            AnalysisResultDocument::from_distortion(id, &result).map_err(map_result_document_error)
        }
        // A swept card was refused above, by `unmapped_deck_card`.
        AnalysisCommand::Tf {
            output_node,
            reference_node,
            output_is_current,
            input_source,
            ..
        } => {
            let result = engine.run_transfer_function_with_abort(
                netlist,
                output_node,
                reference_node.as_deref(),
                *output_is_current,
                input_source,
                abort,
            )?;
            AnalysisResultDocument::from_transfer_function(id, &result)
                .map_err(map_result_document_error)
        }
        AnalysisCommand::Stb { carrier, .. } => {
            let config = StbConfig::try_from(command)
                .map_err(|error| SimulationError::Circuit(format!("invalid .STB card: {error}")))?;
            if *carrier == StbCarrier::OperatingPoint {
                let result = engine.run_stb_with_abort(netlist, config, abort)?;
                AnalysisResultDocument::from_stability(id, &result.result)
                    .map_err(map_result_document_error)
            } else {
                // `FROM=HB` and `FROM=PSS` measure the loop around the steady
                // state of the `.HB` or shooting `.PSS` the plan bound it to,
                // which the document records as its parent.
                let (upstream_id, upstream) = upstream_card(analysis, peers)?;
                let result = match (carrier, upstream) {
                    (StbCarrier::HarmonicBalance, AnalysisCommand::Hb(hb)) => {
                        let steady_state =
                            engine.run_hb_with_abort(netlist, hb_config(netlist, hb)?, abort)?;
                        engine.run_stb_from_hb_with_abort(
                            netlist,
                            config,
                            &steady_state.operating_point,
                            abort,
                        )?
                    }
                    (StbCarrier::Shooting, AnalysisCommand::Pss(pss)) => {
                        let steady_state = engine.run_pss_operating_point_with_abort(
                            netlist,
                            PssConfig::from(pss.as_ref()),
                            abort,
                        )?;
                        engine.run_stb_from_pss_with_abort(netlist, config, &steady_state, abort)?
                    }
                    _ => {
                        return Err(DirectiveFailure::ResultDocument(format!(
                            "the canonical plan bound {id} to {upstream_id}, which is not the \
                             steady state its FROM= names"
                        )));
                    }
                };
                AnalysisResultDocument::from_stability(id, &result.result)
                    .map(|builder| builder.parent_analysis(upstream_id))
                    .map_err(map_result_document_error)
            }
        }
        AnalysisCommand::Sensitivity { .. } => {
            // The card names its own output probe; resolving it against the
            // elaborated circuit and choosing the DC or AC driver are core's
            // decisions, taken once in the card runner.
            match engine.run_sensitivity_from_card_with_abort(netlist, command, abort)? {
                SensitivityCardResult::Dc(result) => {
                    AnalysisResultDocument::from_sensitivity(id, &result)
                }
                SensitivityCardResult::Ac(result) => {
                    AnalysisResultDocument::from_ac_sensitivity(id, &result)
                }
            }
            .map_err(map_result_document_error)
        }
        AnalysisCommand::PoleZero { .. } => {
            let result = engine.run_pz_from_card_with_abort(netlist, command, abort)?;
            AnalysisResultDocument::from_pole_zero(id, &result).map_err(map_result_document_error)
        }
        AnalysisCommand::Sp { .. } => {
            let run = engine.run_sp_with_abort(netlist, command, abort)?;
            let builder = AnalysisResultDocument::from_s_parameters(id, &run.scattering)
                .map_err(map_result_document_error)?;
            // Port noise is the `.SP` card's second result and shares its
            // analysis identity, exactly as the shared document declares, so
            // its result family is what separates the two artifacts.
            let children = match &run.port_noise {
                Some(noise) => vec![ChildDocument {
                    namespace: AnalysisResultKind::PortNoise.tag().to_owned(),
                    builder: AnalysisResultDocument::from_port_noise(id, noise)
                        .map_err(map_result_document_error)?,
                }],
                None => Vec::new(),
            };
            return Ok(DirectiveProjection { builder, children });
        }
        AnalysisCommand::MonteCarlo(card) => {
            let distribution = match card.distribution {
                MonteCarloDistribution::Gaussian => Distribution::Gaussian {
                    sigma: card.relative_spread,
                },
                MonteCarloDistribution::Uniform => Distribution::Uniform {
                    tolerance: card.relative_spread,
                },
                MonteCarloDistribution::WorstCase => Distribution::WorstCase {
                    tolerance: card.relative_spread,
                },
            };
            // Preserve the existing deterministic stream at each Run Set coordinate.
            let seed = rspice_core::execution::monte_carlo_seed_at_coordinate(
                card.seed.unwrap_or(1),
                coordinate,
            );
            let mut result = engine.run_monte_carlo_voltages_with_abort(
                netlist,
                &rspice_core::engine::MonteCarloRunConfig {
                    first_trial: card.first_trial,
                    num_runs: card.runs,
                    seed,
                    distribution,
                    variation_source:
                        rspice_core::engine::MonteCarloVariationSource::ParameterTolerance,
                    parameter_filter: (!card.params.is_empty()).then_some(card.params.as_slice()),
                    environment: None,
                },
                abort,
            )?;
            result.compute_mean_confidence(
                card.confidence_pct,
                card.confidence_method.into(),
                engine.config().resource_limits,
                abort,
            )?;
            AnalysisResultDocument::from_monte_carlo_with_units(id, &result, |_| {
                Some(rspice_core::execution::SignalUnit::Volt)
            })
            .map_err(map_result_document_error)
        }
        AnalysisCommand::Hb(card) => {
            let config = hb_config(netlist, card)?;
            let result = engine.run_hb_with_abort(netlist, config, abort)?;
            AnalysisResultDocument::from_harmonic_balance(id, &result.result)
                .map_err(map_result_document_error)
        }
        AnalysisCommand::Pss(card) => {
            let result =
                engine.run_pss_with_abort(netlist, PssConfig::from(card.as_ref()), abort)?;
            AnalysisResultDocument::from_pss(id, &result.result).map_err(map_result_document_error)
        }
        AnalysisCommand::Pac(card) => {
            let (upstream_id, upstream) = upstream_card(analysis, peers)?;
            let config = PacConfig::from(card.as_ref());
            // Shooting `.PSS` and harmonic balance both produce the periodic
            // operating point a `.PAC` card linearizes around, and the shared
            // document records either as the parent.
            let result = match upstream {
                AnalysisCommand::Pss(pss) => {
                    let operating_point = engine.run_pss_operating_point_with_abort(
                        netlist,
                        PssConfig::from(pss.as_ref()),
                        abort,
                    )?;
                    engine.run_pac_from_pss_with_abort(netlist, config, &operating_point, abort)?
                }
                AnalysisCommand::Hb(hb) => {
                    let carrier =
                        engine.run_hb_with_abort(netlist, hb_config(netlist, hb)?, abort)?;
                    engine.run_pac_from_hb_with_abort(
                        netlist,
                        config,
                        &carrier.operating_point,
                        abort,
                    )?
                }
                _ => {
                    return Err(DirectiveFailure::ResultDocument(format!(
                        "the canonical plan bound {id} to {upstream_id}, which is not a periodic carrier"
                    )));
                }
            };
            AnalysisResultDocument::from_pac(id, &result.result)
                .map(|builder| builder.parent_analysis(upstream_id))
                .map_err(map_result_document_error)
        }
        AnalysisCommand::Pxf(card) => {
            let (upstream_id, upstream) = upstream_card(analysis, peers)?;
            // A `.PXF` run reads one path out of the conversion matrix a
            // periodic AC solve fills, so it takes the same two carriers
            // `.PAC` does and records either as the parent.
            let result = match upstream {
                AnalysisCommand::Pss(pss) => {
                    let operating_point = engine.run_pss_operating_point_with_abort(
                        netlist,
                        PssConfig::from(pss.as_ref()),
                        abort,
                    )?;
                    engine.run_pxf_card_from_pss_with_abort(
                        netlist,
                        card,
                        &operating_point,
                        abort,
                    )?
                }
                AnalysisCommand::Hb(hb) => {
                    let carrier =
                        engine.run_hb_with_abort(netlist, hb_config(netlist, hb)?, abort)?;
                    engine.run_pxf_card_from_hb_with_abort(
                        netlist,
                        card,
                        &carrier.operating_point,
                        abort,
                    )?
                }
                _ => {
                    return Err(DirectiveFailure::ResultDocument(format!(
                        "the canonical plan bound {id} to {upstream_id}, which is not a periodic carrier"
                    )));
                }
            };
            AnalysisResultDocument::from_pxf(id, card, &result)
                .map(|builder| builder.parent_analysis(upstream_id))
                .map_err(map_result_document_error)
        }
        AnalysisCommand::Hbxf(card) => {
            let (upstream_id, upstream) = upstream_card(analysis, peers)?;
            // The every-source form takes the same two carriers `.PXF` does.
            let result = match upstream {
                AnalysisCommand::Pss(pss) => {
                    let operating_point = engine.run_pss_operating_point_with_abort(
                        netlist,
                        PssConfig::from(pss.as_ref()),
                        abort,
                    )?;
                    engine.run_hbxf_card_from_pss_with_abort(
                        netlist,
                        card,
                        &operating_point,
                        abort,
                    )?
                }
                AnalysisCommand::Hb(hb) => {
                    let carrier =
                        engine.run_hb_with_abort(netlist, hb_config(netlist, hb)?, abort)?;
                    engine.run_hbxf_card_from_hb_with_abort(
                        netlist,
                        card,
                        &carrier.operating_point,
                        abort,
                    )?
                }
                _ => {
                    return Err(DirectiveFailure::ResultDocument(format!(
                        "the canonical plan bound {id} to {upstream_id}, which is not a periodic \
                         carrier"
                    )));
                }
            };
            AnalysisResultDocument::from_hbxf(
                id,
                upstream_id,
                &result,
                &engine.config().resource_limits,
            )
            .map_err(map_result_document_error)
        }
        AnalysisCommand::Psp(card) => {
            let (upstream_id, upstream) = upstream_card(analysis, peers)?;
            // A `.PSP` reads a shooting steady state and an `.HBSP` a
            // harmonic-balance one; the plan binds each to its own.
            match (card.carrier, upstream) {
                (PspCarrier::Shooting, AnalysisCommand::Pss(pss)) => {
                    let operating_point = engine.run_pss_operating_point_with_abort(
                        netlist,
                        PssConfig::from(pss.as_ref()),
                        abort,
                    )?;
                    let result = engine.run_psp_card_from_pss_with_abort(
                        netlist,
                        card,
                        &operating_point,
                        abort,
                    )?;
                    AnalysisResultDocument::from_psp(
                        id,
                        upstream_id,
                        &result,
                        &engine.config().resource_limits,
                        abort,
                    )
                }
                (PspCarrier::HarmonicBalance, AnalysisCommand::Hb(hb)) => {
                    let carrier =
                        engine.run_hb_with_abort(netlist, hb_config(netlist, hb)?, abort)?;
                    let result = engine.run_hbsp_card_from_hb_with_abort(
                        netlist,
                        card,
                        &carrier.operating_point,
                        abort,
                    )?;
                    AnalysisResultDocument::from_hbsp(
                        id,
                        upstream_id,
                        &result,
                        &engine.config().resource_limits,
                        abort,
                    )
                }
                _ => {
                    return Err(DirectiveFailure::ResultDocument(format!(
                        "the canonical plan bound {id} to {upstream_id}, which is not the steady \
                         state {} reads",
                        card.carrier.directive()
                    )));
                }
            }
            .map_err(map_result_document_error)
        }
        AnalysisCommand::Pstb(card) => {
            let (upstream_id, upstream) = upstream_card(analysis, peers)?;
            // The plan binds a `.PSTB` to the shooting `.PSS` before it
            // alone, so there is one arm here rather than the two `.PAC` and
            // `.PXF` carry.
            let AnalysisCommand::Pss(pss) = upstream else {
                return Err(DirectiveFailure::ResultDocument(format!(
                    "the canonical plan bound {id} to {upstream_id}, which is not a shooting .PSS"
                )));
            };
            let operating_point = engine.run_pss_operating_point_with_abort(
                netlist,
                PssConfig::from(pss.as_ref()),
                abort,
            )?;
            let result =
                engine.run_pstb_card_from_pss_with_abort(netlist, card, &operating_point, abort)?;
            AnalysisResultDocument::from_periodic_stability(id, &result.result)
                .map(|builder| builder.parent_analysis(upstream_id))
                .map_err(map_result_document_error)
        }
        AnalysisCommand::Pnoise(card) => {
            let (upstream_id, upstream) = upstream_card(analysis, peers)?;
            let result = match upstream {
                AnalysisCommand::Pss(pss) => {
                    let operating_point = engine.run_pss_operating_point_with_abort(
                        netlist,
                        PssConfig::from(pss.as_ref()),
                        abort,
                    )?;
                    engine.run_pnoise_card_from_pss_with_abort(
                        netlist,
                        card,
                        &operating_point,
                        abort,
                    )?
                }
                AnalysisCommand::Hb(hb) => {
                    let carrier =
                        engine.run_hb_with_abort(netlist, hb_config(netlist, hb)?, abort)?;
                    engine.run_pnoise_card_from_hb_with_abort(
                        netlist,
                        card,
                        &carrier.operating_point,
                        abort,
                    )?
                }
                _ => {
                    return Err(DirectiveFailure::ResultDocument(format!(
                        "the canonical plan bound {id} to {upstream_id}, which is not a periodic carrier"
                    )));
                }
            };
            AnalysisResultDocument::from_pnoise(id, &result)
                .map(|builder| builder.parent_analysis(upstream_id))
                .map_err(map_result_document_error)
        }
        AnalysisCommand::Envelope(card) => {
            let (upstream_id, upstream) = upstream_card(analysis, peers)?;
            let AnalysisCommand::Hb(hb) = upstream else {
                return Err(DirectiveFailure::ResultDocument(format!(
                    "the canonical plan bound {id} to {upstream_id}, which is not a .HB carrier"
                )));
            };
            let config = hb_config(netlist, hb)?;
            let result = engine.run_envelope_with_abort(
                netlist,
                config,
                &card.frozen_sources,
                card.duration,
                card.max_step,
                abort,
            )?;
            AnalysisResultDocument::from_envelope(id, &result)
                .map(|builder| builder.parent_analysis(upstream_id))
                .map_err(map_result_document_error)
        }
        AnalysisCommand::DcMatch(card) => {
            // Every sigma comes from the design's own `statistics` block, so
            // the whole study is read off the deck and its staged libraries;
            // a design that declared none is refused in core by name.
            let result = engine.run_dc_match_with_abort(netlist, card, abort)?;
            AnalysisResultDocument::from_dc_match(id, &result).map_err(map_result_document_error)
        }
        AnalysisCommand::AcMatch(card) => {
            // As for DC mismatch: every sigma is the design's own.
            let result = engine.run_ac_match_with_abort(netlist, card, abort)?;
            AnalysisResultDocument::from_ac_match(id, &result).map_err(map_result_document_error)
        }
        // Run axes and post-processing cards occupy no planned analysis slot,
        // and every unmapped card was refused above, so reaching this arm is
        // an executor logic error rather than deck content.
        other => Err(DirectiveFailure::Engine(SimulationError::Circuit(format!(
            "directive class {other:?} reached the executor without a planned identity"
        )))),
    };
    projection.map(DirectiveProjection::from)
}

fn operating_point(
    engine: &Engine,
    netlist: &Netlist,
    id: AnalysisInstanceId,
    abort: &dyn AbortSignal,
) -> Result<AnalysisResultDocumentBuilder, DirectiveFailure> {
    let (result, report) = engine.run_dc_op_with_report_and_abort(netlist, abort)?;
    AnalysisResultDocument::from_operating_point(id, &result, Some(&report))
        .map_err(map_result_document_error)
}

/// The authored card whose periodic operating point this analysis consumes.
fn upstream_card<'a>(
    analysis: &MaterializedAnalysis,
    peers: &'a [MaterializedAnalysis],
) -> Result<(AnalysisInstanceId, &'a AnalysisCommand), DirectiveFailure> {
    let upstream = analysis.planned().request().upstream().ok_or_else(|| {
        DirectiveFailure::ResultDocument(format!(
            "{} requires an upstream periodic analysis and the canonical plan bound none",
            analysis.id()
        ))
    })?;
    let command = peers
        .iter()
        .find(|peer| peer.id() == upstream)
        .and_then(MaterializedAnalysis::command)
        .ok_or_else(|| {
            DirectiveFailure::ResultDocument(format!(
                "the materialized coordinate omitted upstream analysis {upstream}"
            ))
        })?;
    Ok((upstream, command))
}

/// Harmonic-balance configuration for one authored `.HB` card.
///
/// The default harmonic order, the multi-tone common basis and the
/// `.OPTIONS HBINT NUMFREQ` collocation rule all belong to `rspice-core`; this
/// only hands it the authored card and the deck's options.
fn hb_config(
    netlist: &Netlist,
    card: &rspice_core::netlist::HbCard,
) -> Result<HbConfig, DirectiveFailure> {
    HbConfig::from_hb_card(card, &netlist.options)
        .map_err(|error| DirectiveFailure::InvalidAnalysis(format!("invalid .HB card: {error}")))
}

/// Declared unit of one `.DC` sweep axis.
///
/// A source has the unit its excitation is measured in and temperature is
/// degrees Celsius. A swept parameter or device parameter has no unit the
/// simulator knows, which is the shared document's `Unspecified` rather than
/// the pure ratio `Dimensionless` would claim.
fn sweep_axis_unit(netlist: &Netlist, source: &str) -> SignalUnit {
    if source.eq_ignore_ascii_case("temp") || source.eq_ignore_ascii_case("temper") {
        return SignalUnit::Custom("degC".to_owned());
    }
    netlist
        .elements
        .iter()
        .find(|element| element.name.eq_ignore_ascii_case(source))
        .and_then(|element| match &element.kind {
            ElementKind::VoltageSource(_)
            | ElementKind::VoltageSourceDeferred(_)
            | ElementKind::RfPortDeferred { .. } => Some(SignalUnit::Volt),
            ElementKind::CurrentSource(_) | ElementKind::CurrentSourceDeferred(_) => {
                Some(SignalUnit::Ampere)
            }
            _ => None,
        })
        .unwrap_or(SignalUnit::Unspecified)
}

/// Prove every engine FFT result answers exactly the `.FFT` card that asked
/// for it, before either is published.
pub(crate) fn validate_fft_result_sequence(
    netlist: &Netlist,
    results: &[rspice_core::engine::TransientFftResult],
    transient_stop: f64,
    abort: &dyn AbortSignal,
) -> Result<(), DirectiveFailure> {
    if results.len() != netlist.fft_analyses.len() {
        return Err(DirectiveFailure::ResultDocument(
            "transient FFT results do not match the source directive count".to_owned(),
        ));
    }
    let expected_mode = netlist.options.fft_mode.unwrap_or_default();
    let expected_accurate = netlist.options.fft_accurate.unwrap_or(true)
        && netlist.options.output_interval_schedule.is_none();
    let expected_metrics = netlist.options.fft_output_metrics.unwrap_or(false);
    for (result, authored) in results.iter().zip(&netlist.fft_analyses) {
        check_abort(abort)?;
        let expected_format = authored.format.unwrap_or(match expected_mode {
            rspice_core::netlist::XyceFftMode::HspiceCompatible => FftFormat::Normalized,
            rspice_core::netlist::XyceFftMode::SpectreCompatible => FftFormat::Unnormalized,
        });
        if result.output != authored.output
            || result.point_count != authored.points
            || !fft_float_equal(result.start_time, authored.start.unwrap_or(0.0))
            || !fft_float_equal(result.stop_time, authored.stop.unwrap_or(transient_stop))
            || result.format != expected_format
            || result.mode != expected_mode
            || result.accurate_sampling != expected_accurate
            || result.window != authored.window
            || result.window_name != authored.window_name
            || !fft_float_equal(result.alpha, authored.alpha)
            || result.metrics.is_some() != expected_metrics
        {
            return Err(DirectiveFailure::ResultDocument(
                "transient FFT result controls do not match their source directive".to_owned(),
            ));
        }
    }
    Ok(())
}

fn fft_float_equal(left: f64, right: f64) -> bool {
    let scale = left.abs().max(right.abs());
    if scale == 0.0 {
        left == right
    } else {
        (left - right).abs() <= 1.0e-12 * scale
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_core::execution::AnalysisResultKind;

    #[test]
    fn every_request_kind_names_one_planned_family_and_round_trips() {
        let mut seen = std::collections::BTreeSet::new();
        for (name, kind) in REQUEST_KINDS {
            assert!(seen.insert(*name), "duplicate request kind {name}");
            assert_eq!(planned_kind_for_request(name), Some(*kind));
            assert_eq!(request_kind_name(*kind), Some(*name));
            assert!(
                refusal_for_request(name).is_none(),
                "{name} is both runnable and refused"
            );
        }
        assert_eq!(
            request_kind_name(PlannedAnalysisKind::ImplicitOp),
            Some("operating_point"),
            "an implicit operating point answers the operating_point request"
        );
    }

    #[test]
    fn a_periodic_scattering_card_is_mapped() {
        for card in [".PSP", ".HBSP"] {
            let netlist = Netlist::parse(&format!(
                "ports\nR1 a 0 50\nP1 a 0 PORT=1 Z0=50 DC 0\n.pss fund=1Meg\n.hb 1Meg\n\
                 {card} LIN 2 1k 2k\n.end\n"
            ))
            .expect("the deck parses");
            assert_eq!(netlist.analyses.iter().find_map(unmapped_deck_card), None);
        }
    }

    #[test]
    fn every_refused_kind_states_a_reason_and_is_not_runnable() {
        for (name, reason) in REFUSED_REQUEST_KINDS {
            assert!(
                planned_kind_for_request(name).is_none(),
                "{name} is refused and runnable"
            );
            assert!(!reason.trim().is_empty(), "{name} refuses without a reason");
        }
    }

    #[test]
    fn every_result_family_is_either_runnable_or_refused_by_name() {
        // The registry is the input: a new core result family must appear in
        // exactly one of the two request tables before this build ships.
        for kind in AnalysisResultKind::ALL {
            let runnable = REQUEST_KINDS.iter().any(|(_, planned)| {
                rspice_core::execution::analysis_result_kind(*planned) == Some(kind)
            });
            let refused = match kind {
                AnalysisResultKind::Qpss => refusal_for_request("qpss").is_some(),
                AnalysisResultKind::Qpac => refusal_for_request("qpac").is_some(),
                AnalysisResultKind::Qpxf => refusal_for_request("qpxf").is_some(),
                AnalysisResultKind::Qpnoise => refusal_for_request("qpnoise").is_some(),
                AnalysisResultKind::Qpsp => refusal_for_request("qpsp").is_some(),

                AnalysisResultKind::SParameters => refusal_for_request("s_parameters").is_some(),
                AnalysisResultKind::PortNoise => refusal_for_request("port_noise").is_some(),
                AnalysisResultKind::PNoise => refusal_for_request("pnoise").is_some(),
                AnalysisResultKind::Fourier => refusal_for_request("fourier").is_some(),
                AnalysisResultKind::Fft => refusal_for_request("fft").is_some(),
                AnalysisResultKind::OperatingPoint
                | AnalysisResultKind::DcSweep
                | AnalysisResultKind::Ac
                | AnalysisResultKind::Transient
                | AnalysisResultKind::Noise
                | AnalysisResultKind::Distortion
                | AnalysisResultKind::TransferFunction
                | AnalysisResultKind::Stability
                | AnalysisResultKind::Sensitivity
                | AnalysisResultKind::PoleZero
                | AnalysisResultKind::MonteCarlo
                | AnalysisResultKind::HarmonicBalance
                | AnalysisResultKind::Pss
                | AnalysisResultKind::Pac
                | AnalysisResultKind::Pxf
                | AnalysisResultKind::Hbxf
                | AnalysisResultKind::Psp
                | AnalysisResultKind::Hbsp
                | AnalysisResultKind::Pstb
                | AnalysisResultKind::Envelope
                | AnalysisResultKind::DcMatch
                | AnalysisResultKind::AcMatch => false,
            };
            assert!(
                runnable ^ refused,
                "{kind:?} must be exactly one of runnable and refused"
            );
        }
    }
}
