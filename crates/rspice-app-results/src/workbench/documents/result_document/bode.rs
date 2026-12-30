//! BODE derivations — the active run's frequency-response stability numbers (unity-gain,
//! phase and gain margins) for the right panel's inspector card, plus the
//! ordinary-noise spectrum instrument. The Bode sheet itself renders through
//! the waves pane-stack; margins and curves read the same data by
//! construction.

use egui::Ui;

use crate::results::visualization_document::SheetSettingValue;
use crate::state::{AnalysisResult, AnalysisType, RetainedTrace, ac_bode_shape_for_selection};
#[cfg(test)]
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use rspice_results::bode::retained::{self, AcBodeSummary, bode_responses, response_signal};
use rspice_results::nyquist::{LOOP_GAIN_DECIBELS_TRACE, LOOP_PHASE_TRACE};
use rspice_results::result_presentation::SourceWaveformPresentationKey;
use rspice_results::waveform::{Fetched, HeldColumn};
use rspice_results_ui::bode::inspector::{
    self, BodeInspector, BodeResponse, Conversion, Family, NoiseSpectrumModel, ResponseKind,
};
use rspice_results_ui::bode::margins::{self, MarginMarks};

use super::noise_contrib::reading::{self, Progress};
use super::{AnalysisPresentationKey, BodeDerived, ResultViewer, ResultsParts, ResultsReads};

/// The selected frequency-response signal pair's computed stability numbers.
struct BodeModel {
    /// Whether the selected response retained a phase trace.
    phase_available: bool,
    /// Where the analysis keeps the measured response's phase.
    phase_index: Option<usize>,
    /// The measured response, including whether the sweep proves its
    /// lowest-frequency gain is the DC gain — the card's labels depend on it,
    /// and an unproven claim of DC gain is a wrong reading of a right number.
    margins: BodeDerived,
    /// The response measured, as the run names it.
    signal: String,
    /// What the response is: a stability analysis's loop gain, which alone
    /// has margins, a periodic transfer's conversion, or a response.
    kind: ResponseKind,
    /// Every response the analysis can be measured as, the measured one
    /// among them.
    candidates: Vec<String>,
    /// The analysis measured.
    key: AnalysisPresentationKey,
    /// The responses on the plot, in retained order.
    plotted: Vec<String>,
    /// The response the reader picked, which the view keeps, while the
    /// analysis still has it.
    pick: Option<String>,
}

pub(super) use rspice_results::noise_spectrum::NoiseSpectrumShape;

fn resolve_noise_spectrum_shape(analysis: &AnalysisResult) -> Option<NoiseSpectrumShape> {
    rspice_results::noise_spectrum::resolve_noise_spectrum_shape(&analysis.waveforms, || {
        super::frame_work::note(super::frame_work::DatasetWalk::NoiseSpectrumScan);
    })
}

/// The same answer, resolved once per dataset generation.
///
/// Its memo checks the retained history revision on every read. A tab-strip
/// query before frame preparation cannot reuse the shape of an older source.
pub(super) fn noise_spectrum_shape(
    state: ResultsReads<'_>,
    dataset_id: crate::product::DatasetId,
    analysis: &AnalysisResult,
) -> Option<NoiseSpectrumShape> {
    let key = super::AnalysisPresentationKey::new(dataset_id, analysis);
    state
        .results
        .noise_spectrum_shapes
        .get_or_insert_with(&state.model.simulation, key, || {
            resolve_noise_spectrum_shape(analysis)
        })
}

/// Whether one analysis holds an ordinary-noise spectrum this workspace can
/// draw, through the memo that owns the question.
pub(super) fn ordinary_noise_spectrum_is_renderable_in(
    state: ResultsReads<'_>,
    dataset_id: crate::product::DatasetId,
    analysis: &AnalysisResult,
) -> bool {
    is_ordinary_noise_result(analysis)
        && noise_spectrum_shape(state, dataset_id, analysis).is_some()
}

/// The analysis kinds an ordinary-noise spectrum can come from, and the
/// requirement that the solve behind it completed. Free of the dataset, so
/// it is the cheap half of every gate below.
fn is_ordinary_noise_result(analysis: &AnalysisResult) -> bool {
    rspice_results::noise_spectrum::is_ordinary_noise_result(
        analysis.success,
        analysis.analysis_type,
    )
}

/// The same question without a session to memoize against, for the printed
/// page and the visualization document, which resolve a run they hold
/// directly rather than the one the workspace has open.
pub(super) fn ordinary_noise_spectrum_is_renderable(analysis: &AnalysisResult) -> bool {
    rspice_results::noise_spectrum::ordinary_noise_spectrum_is_renderable(
        analysis.success,
        analysis.analysis_type,
        &analysis.waveforms,
        || super::frame_work::note(super::frame_work::DatasetWalk::NoiseSpectrumScan),
    )
}

/// Why the stability card has no numbers to show.
#[derive(Debug)]
enum NoMargins {
    /// The active run holds no frequency response this sheet can read.
    NoResponse,
    /// A response is selected, but the solve behind it failed. Its retained
    /// vectors are whatever the engine emitted before giving up, and margins
    /// read off them are not measurements. The engine's own reason travels
    /// with the refusal when it gave one.
    AnalysisFailed(Option<String>),
    /// The samples of the response are still being read.
    Reading,
    /// They could not be read, and why.
    Unread(String),
}

fn build_model(state: &mut ResultsParts<'_>) -> Result<BodeModel, NoMargins> {
    let memo = state.results.bode;
    let model = resolve_model(state.results_reads(), memo)?;
    state.results.bode = Some(model.margins);
    // A pick the card has not measured before, one the view kept from an
    // earlier session or an undo brought back, holds against the plot it is
    // first measured with.
    if let Some(pick) = &model.pick {
        let source = model.key.authored();
        if state
            .results
            .bode_picks
            .get(&source)
            .is_none_or(|(held, _)| held != pick)
        {
            state
                .results
                .bode_picks
                .insert(source, (pick.clone(), model.plotted.clone()));
        }
    }
    Ok(model)
}

/// Measure `signal` from now on, as the reader picked it in the card: the
/// view keeps the pick, and it holds while the plot holds the responses it
/// holds now.
fn pick_response(state: &mut ResultsParts<'_>, model: &BodeModel, signal: &str) {
    super::sheet_settings::keep(
        state,
        ResultViewer::Bode,
        Some(SheetSettingValue::Bode {
            measured_signal: signal.to_owned(),
        }),
    );
    state.results.bode_picks.insert(
        model.key.authored(),
        (signal.to_owned(), model.plotted.clone()),
    );
}

/// Whether `kind` is a periodic small-signal transfer, swept over the offset
/// from its carrier rather than over a frequency the circuit is driven at:
/// a conversion from one sideband to another, which has no DC gain, no
/// amplifier's pole and no loop. Read off the axis the kind is drawn on, so
/// every kind that sweeps an offset reads as one.
fn sweeps_an_offset(kind: AnalysisType) -> bool {
    kind.axis_info().0 == "Offset Frequency"
}

/// The response one retained trace draws, its magnitude or its phase, by
/// the name the card gives the response.
fn traced_response(kind: AnalysisType, trace: &str) -> Option<String> {
    response_signal(kind, trace).or_else(|| {
        if kind == AnalysisType::Stb {
            trace
                .strip_prefix(LOOP_PHASE_TRACE)
                .map(|segment| format!("{LOOP_GAIN_DECIBELS_TRACE}{segment}"))
        } else {
            trace
                .strip_prefix("phase(")?
                .strip_suffix(')')
                .map(str::to_owned)
        }
    })
}

/// The responses of `analysis` on the plot, in retained order, each with
/// how recently the reader put one of its plotted traces on the plot or
/// picked it out in the data browser (0 the latest), or `None` when they
/// never did.
fn plotted_responses(
    state: ResultsReads<'_>,
    key: AnalysisPresentationKey,
    analysis: &AnalysisResult,
    candidates: &[String],
) -> Vec<(String, Option<usize>)> {
    let kind = analysis.analysis_type;
    let place: std::collections::HashMap<&str, usize> = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| (candidate.as_str(), index))
        .collect();
    let mut plotted: Vec<Option<Option<usize>>> = vec![None; candidates.len()];
    for waveform in &analysis.waveforms {
        let Some(at) = traced_response(kind, &waveform.name)
            .and_then(|response| place.get(response.as_str()).copied())
        else {
            continue;
        };
        let trace = SourceWaveformPresentationKey::new(key, &waveform.name);
        if !super::waveform_plotted(
            state.model,
            state.results,
            &trace,
            &waveform.name,
            waveform.visible,
        ) {
            continue;
        }
        let rank = state.results.session.recent_signal_rank(&trace);
        let held = plotted[at].get_or_insert(None);
        *held = match (*held, rank) {
            (Some(held), Some(rank)) => Some(held.min(rank)),
            (held, rank) => held.or(rank),
        };
    }
    candidates
        .iter()
        .zip(plotted)
        .filter_map(|(candidate, rank)| Some((candidate.clone(), rank?)))
        .collect()
}

/// The response the card measures: the reader's pick while the plot holds
/// the responses it was picked against; else the plotted response the
/// reader last put on the plot or picked out in the data browser; else the
/// first plotted; else the first the analysis holds.
fn measured_response(
    state: ResultsReads<'_>,
    key: AnalysisPresentationKey,
    pick: Option<&str>,
    candidates: &[String],
    plotted: &[(String, Option<usize>)],
) -> Option<String> {
    let holds = |pick: &&str| match state.results.bode_picks.get(&key.authored()) {
        Some((held, against)) if held == pick => against
            .iter()
            .eq(plotted.iter().map(|(response, _)| response)),
        _ => true,
    };
    pick.filter(holds)
        .map(str::to_owned)
        .or_else(|| {
            plotted
                .iter()
                .filter_map(|(response, rank)| Some((rank.as_ref()?, response)))
                .min()
                .map(|(_, response)| response.clone())
        })
        .or_else(|| plotted.first().map(|(response, _)| response.clone()))
        .or_else(|| candidates.first().cloned())
}

/// A conversion's first offset and its peak, read off the measured
/// response's sweep once it has arrived.
fn conversion_of(summary: &AcBodeSummary) -> Conversion {
    let offsets = summary.frequency.fetch_whole_or_wait().ready();
    let gain_db = summary.gain_db.fetch_whole_or_wait().ready();
    match (offsets, gain_db) {
        (Some(offsets), Some(gain_db)) => Conversion::of(&offsets, &gain_db),
        _ => Conversion::default(),
    }
}

/// The response the card measures, its margins read off the curves unless
/// `memo` already holds them for the same response and samples.
fn resolve_model(
    state: ResultsReads<'_>,
    memo: Option<BodeDerived>,
) -> Result<BodeModel, NoMargins> {
    let simulation = &state.model.simulation;
    if simulation.active_analysis().is_some_and(|a| {
        matches!(
            a.analysis_type,
            crate::state::AnalysisType::Qpac | crate::state::AnalysisType::Qpxf
        )
    }) {
        return Err(NoMargins::NoResponse);
    }
    let run = simulation.active_run().ok_or(NoMargins::NoResponse)?;
    // Which analysis the selection names: its traces are measured below.
    let selected = ac_bode_shape_for_selection(run, simulation.view.active_analysis_idx)
        .ok_or(NoMargins::NoResponse)?;

    // Fail closed, as every sibling sheet does. The shape resolves which
    // exact analysis it read, so the gate names that one rather than the
    // ordinal selection.
    let analysis = run
        .analyses
        .get(selected.analysis_index)
        .ok_or(NoMargins::NoResponse)?;
    if !analysis.success {
        return Err(NoMargins::AnalysisFailed(analysis.error_message.clone()));
    }

    // The response the reader picked while the plot holds what it held then,
    // else the one the reader last put on the plot. Which traces, not what
    // they measure: resolving the summary here — and only then consulting
    // the memo below — meant the memo saved nothing, the conversion and
    // every crossing search having happened by the time its key was known.
    let candidates = bode_responses(analysis.analysis_type, &analysis.waveforms);
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    let pick = super::sheet_settings::measured_signal(state)
        .filter(|signal| candidates.iter().any(|candidate| candidate == signal));
    let plotted = plotted_responses(state, key, analysis, &candidates);
    let measured = measured_response(state, key, pick.as_deref(), &candidates, &plotted);
    let analysis_type = analysis.analysis_type;
    let prefer = |waveform: &RetainedTrace| {
        measured.as_deref().is_some_and(|signal| {
            response_signal(analysis_type, &waveform.as_ref().name).as_deref() == Some(signal)
        })
    };
    let shape = retained::ac_bode_shape_for_analysis(
        analysis_type,
        &analysis.waveforms,
        selected.analysis_index,
        prefer,
    )
    .ok_or(NoMargins::NoResponse)?;

    let phase_available = shape
        .phase_index
        .is_some_and(|index| analysis.waveforms.get(index).is_some());

    // Margins + extremes from the curves, cached on (data version, resolved
    // magnitude waveform) — the crossings and folds are O(points) and both
    // panels read them every frame.
    let version = simulation.view.data_version;
    let margins = match memo {
        Some(d)
            if d.version == version
                && d.analysis_index == shape.analysis_index
                && d.mag_index == shape.mag_index =>
        {
            d
        }
        _ => {
            super::frame_work::note(super::frame_work::DatasetWalk::BodeMargins);
            let summary = match retained::fetch_ac_bode_summary(
                analysis_type,
                &analysis.waveforms,
                shape.analysis_index,
                prefer,
            )
            .ok_or(NoMargins::NoResponse)?
            {
                Fetched::Ready(summary) => summary,
                Fetched::Pending => return Err(NoMargins::Reading),
                Fetched::Refused(reason) => return Err(NoMargins::Unread(reason)),
            };
            BodeDerived {
                version,
                analysis_index: shape.analysis_index,
                mag_index: shape.mag_index,
                metrics: summary.metrics,
                conversion: sweeps_an_offset(analysis_type).then(|| conversion_of(&summary)),
            }
        }
    };
    let kind = match (analysis_type, margins.conversion) {
        (AnalysisType::Stb, _) => ResponseKind::LoopGain,
        (_, Some(conversion)) => ResponseKind::Conversion(conversion),
        _ => ResponseKind::Response,
    };

    Ok(BodeModel {
        phase_available,
        phase_index: shape.phase_index,
        margins,
        signal: shape.signal,
        kind,
        candidates,
        key,
        plotted: plotted.into_iter().map(|(response, _)| response).collect(),
        pick,
    })
}

/// The one noise analysis both halves of the ordinary-noise sheet read.
///
/// A selected noise analysis binds strictly. If it carries no renderable
/// ordinary spectrum — a phase-noise result, or one whose solve failed — the
/// card is empty and says why; quietly substituting a neighbouring result
/// would put a different analysis's contributors under the reader's
/// selection. The run-wide fallback applies only when the selection expresses
/// no noise intent for the binding to honour.
pub(super) fn selected_noise_analysis_index(state: ResultsReads<'_>) -> Option<usize> {
    let run = state.model.simulation.active_run()?;
    rspice_results::renderability::select_ordinary_noise_analysis(
        state.model.simulation.view.active_analysis_idx,
        &run.analyses,
        |analysis| ordinary_noise_spectrum_is_renderable_in(state, run.dataset_id, analysis),
    )
}

fn selected_noise_analysis(state: ResultsReads<'_>) -> Option<(usize, &AnalysisResult)> {
    let run = state.model.simulation.active_run()?;
    let selected = selected_noise_analysis_index(state)?;
    Some((selected, &run.analyses[selected]))
}

/// The noise analysis the sheet reads, and the frequencies its densities are
/// kept at.
pub(super) struct SelectedNoise<'a> {
    pub key: super::AnalysisPresentationKey,
    pub analysis: &'a AnalysisResult,
    pub frequency: HeldColumn,
}

impl SelectedNoise<'_> {
    /// The lowest frequency and the highest.
    pub fn sweep(&self) -> (f64, f64) {
        (
            self.frequency.first().copied().unwrap_or_default(),
            self.frequency.last().copied().unwrap_or_default(),
        )
    }
}

pub(super) fn selected_noise(state: ResultsReads<'_>) -> Option<SelectedNoise<'_>> {
    let run = state.model.simulation.active_run()?;
    let (_, analysis) = selected_noise_analysis(state)?;
    let shape = noise_spectrum_shape(state, run.dataset_id, analysis)?;
    // The inspector lists every frequency at once: a stored sweep is read off the frame, and
    // the model is built once it has arrived.
    let frequency = analysis
        .waveforms
        .get(shape.anchor)?
        .x
        .fetch_whole()
        .ready()?;
    Some(SelectedNoise {
        key: super::AnalysisPresentationKey::new(run.dataset_id, analysis),
        analysis,
        frequency,
    })
}

/// The noise card's model as the panel shows it, with what the reader asked
/// for as far as it is read.
pub(super) fn build_noise_model(state: ResultsReads<'_>) -> Option<NoiseSpectrumModel> {
    let selected = selected_noise(state)?;
    let asked = reading::asked(state, &selected);
    let progress = reading::progress(state, selected.key, asked);
    Some(noise_model(state, &selected, asked, &progress))
}

/// The noise card's model with `progress` as what is read over `asked`.
pub(super) fn noise_model(
    state: ResultsReads<'_>,
    selected: &SelectedNoise<'_>,
    asked: inspector::NoiseSpan,
    progress: &Progress,
) -> NoiseSpectrumModel {
    use rspice_results::noise_spectrum::RetainedNoiseReference;
    let analysis = selected.analysis;
    let summary = analysis.noise_summary.as_ref();
    let reference = |wanted: RetainedNoiseReference| {
        analysis.waveforms.iter().find(|waveform| {
            rspice_results::noise_spectrum::retained_noise_reference(&waveform.name) == Some(wanted)
        })
    };
    let output = reference(RetainedNoiseReference::Output);
    let input = reference(RetainedNoiseReference::Input);
    let sweep = selected.sweep();
    let own = summary.map_or(sweep, |summary| summary.band);
    let read = match progress {
        Progress::Read(reading) => Some(reading),
        _ => None,
    };
    // Over the reader's band, what was read there. Over the sweep, what the
    // run reports integrated, else its retained density integrated over the
    // analysis band, or over the sweep when it states none.
    let (total_rms, input_rms) = if asked.band.is_some() {
        let band = read.and_then(|reading| reading.band).unwrap_or_default();
        (band.output.map(f64::sqrt), band.input.map(f64::sqrt))
    } else {
        (
            summary
                .and_then(|summary| summary.total_rms)
                .or_else(|| integrated_rms(output?, own)),
            summary
                .and_then(|summary| summary.input_rms)
                .or_else(|| integrated_rms(input?, own)),
        )
    };
    let input_rms_unit = match summary.filter(|summary| summary.input_rms.is_some()) {
        Some(summary) => summary.input_rms_unit(),
        None => rms_unit(input),
    };
    let jitter = summary
        .filter(|summary| summary.is_timing())
        .map(|summary| {
            let over_sweep = edge_jitter(output, summary);
            inspector::EdgeJitter {
                rms_s: if asked.band.is_some() {
                    total_rms
                } else {
                    over_sweep.rms_s
                },
                ..over_sweep
            }
        });
    let quantities = state.model.preferences.quantity_presentation_policy();
    let unread = match progress {
        Progress::UnderWay => Some("The densities are being read."),
        Progress::Refused(_) => Some("The densities could not be read."),
        Progress::NotAsked | Progress::Read(_) => None,
    };
    let density_unit = |rms: &str| format!("{}/\u{221a}Hz", rms.trim_end_matches(" rms"));
    let spot = asked.spot.map(|hertz| {
        let figures = read.and_then(|reading| reading.spot).unwrap_or_default();
        inspector::SpotNoise {
            at: rspice_results_ui::presentation::frequency_readout(
                &quantities,
                hertz,
                significant_digits(state),
            ),
            output: figures.output.map(f64::sqrt),
            output_unit: if jitter.is_some() {
                density_unit("s")
            } else {
                density_unit(rms_unit(output))
            },
            input: figures.input.map(f64::sqrt),
            input_unit: density_unit(rms_unit(input)),
        }
    });
    NoiseSpectrumModel {
        frequency: selected.frequency.clone(),
        total_rms,
        total_rms_unit: rms_unit(output),
        total_absent: match output {
            _ if total_rms.is_some() => None,
            None => Some("The run kept no output noise spectrum to integrate."),
            Some(_) => unread.or(Some(
                "The output spectrum holds a sample that is not a density over the band.",
            )),
        },
        input_rms,
        input_rms_unit,
        input_absent: match input {
            _ if input_rms.is_some() => None,
            None => Some(
                "Input-referred noise needs the gain from the input source to the output, which this run did not keep.",
            ),
            Some(_) => unread.or(Some(
                "The input-referred spectrum holds a sample that is not a density over the band.",
            )),
        },
        band: super::waves::hertz_range_text(asked.band.unwrap_or(own), quantities),
        sweep,
        asked,
        spot,
        jitter,
    }
}

/// What a retained density in `V²/Hz` or `A²/Hz` integrates to: `V rms`, or
/// `A rms` for a current.
fn rms_unit(density: Option<&RetainedTrace>) -> &'static str {
    match density.and_then(|waveform| waveform.unit.as_deref()) {
        Some("A²/Hz" | "A^2/Hz") => "A rms",
        _ => "V rms",
    }
}

/// The rms a retained power density integrates to over `band`, read whole
/// once it has arrived; none when the band reaches outside its sweep or a
/// sample in it is not a density.
fn integrated_rms(density: &RetainedTrace, band: (f64, f64)) -> Option<f64> {
    let frequency = density.x.fetch_whole().ready()?;
    let samples = density.y.fetch_whole().ready()?;
    rspice_results::phase_noise::integrate_density(&frequency, &samples, band).map(f64::sqrt)
}

/// An edge's jitter from its timing density, read whole once it has arrived:
/// the rms of the edge's deviation over the analysis band, and Jc and Jcc
/// where the sweep reaches half the carrier.
fn edge_jitter(
    density: Option<&RetainedTrace>,
    summary: &rspice_results::noise::NoiseSummary,
) -> inspector::EdgeJitter {
    use rspice_results::phase_noise::{cycle_jitter, integrate_density};
    let samples = density.and_then(|density| {
        Some((
            density.x.fetch_whole().ready()?,
            density.y.fetch_whole().ready()?,
        ))
    });
    let Some((frequency, density)) = samples else {
        return inspector::EdgeJitter {
            rms_s: None,
            cycle: None,
        };
    };
    inspector::EdgeJitter {
        rms_s: integrate_density(&frequency, &density, summary.band).map(f64::sqrt),
        cycle: summary
            .conversion
            .as_ref()
            .and_then(|conversion| cycle_jitter(&frequency, &density, conversion.carrier_hz)),
    }
}

/// The figures the response card shows, for a printed Bode page; none
/// where the sheet shows no response card.
pub(super) fn printed_figures(state: ResultsReads<'_>) -> rspice_results_ui::table::SheetPrint {
    use rspice_results_ui::table::SheetPrint;
    let simulation = &state.model.simulation;
    if simulation
        .active_analysis()
        .is_some_and(|analysis| analysis.analysis_type.is_raw_frequency_curve())
    {
        return SheetPrint::default();
    }
    let Ok(model) = resolve_model(state, state.results.bode) else {
        return SheetPrint::default();
    };
    let print = SheetPrint::figures(
        simulation
            .active_run()
            .and_then(|run| run.analyses.get(model.margins.analysis_index))
            .map(|analysis| analysis.id),
        inspector::card_figures(
            &model.signal,
            model.margins.metrics,
            model.kind,
            &state.model.preferences.quantity_presentation_policy(),
            significant_digits(state),
        ),
    );
    SheetPrint {
        measured: Some(model.signal),
        ..print
    }
}

pub fn right_panel(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let digits = significant_digits(state.results_reads());
    if let Some(analysis) = state.model.simulation.active_analysis() {
        let specialized = match analysis.analysis_type {
            AnalysisType::Qpxf => Some(BodeInspector::Qpxf(match &analysis.result_payload {
                Some(crate::state::AnalysisResultPayload::Qpxf { response }) => Some(response),
                _ => None,
            })),
            AnalysisType::Qpac => Some(BodeInspector::Qpac(match &analysis.result_payload {
                Some(crate::state::AnalysisResultPayload::Qpac { response }) => Some(response),
                _ => None,
            })),
            kind if kind.is_raw_frequency_curve() => Some(BodeInspector::Distortion),
            _ => match &analysis.result_payload {
                Some(crate::state::AnalysisResultPayload::SweptVariable {
                    variable,
                    frequency_hz,
                    ..
                }) => Some(BodeInspector::SweptVariable {
                    variable,
                    frequency_hz: *frequency_hz,
                }),
                _ => None,
            },
        };
        if let Some(model) = specialized {
            inspector::right_panel(ui, model, &quantity_policy, digits);
            return;
        }
    }
    let model = build_model(state);
    let family = model
        .as_ref()
        .ok()
        .filter(|model| model.kind != ResponseKind::LoopGain)
        .and_then(|model| family_responses(ui, state.results_reads(), model));
    let family = match &family {
        None => Family::None,
        Some(None) => Family::Reading,
        Some(Some(family)) => Family::Read(inspector::MemberFamily {
            quantities: family.quantities.as_deref(),
            noun: family.noun,
            members: &family.members,
            unread: family.unread.as_deref(),
        }),
    };
    let inspector = match &model {
        Ok(model) => BodeInspector::Response(Box::new(BodeResponse {
            metrics: model.margins.metrics,
            phase_available: model.phase_available,
            signal: &model.signal,
            kind: model.kind,
            candidates: &model.candidates,
            family,
        })),
        Err(NoMargins::NoResponse) => BodeInspector::NoResponse,
        Err(NoMargins::AnalysisFailed(reason)) => BodeInspector::AnalysisFailed(reason.as_deref()),
        Err(NoMargins::Reading) => BodeInspector::Reading,
        Err(NoMargins::Unread(reason)) => BodeInspector::Unread(reason),
    };
    let picked = inspector::right_panel(ui, inspector, &quantity_policy, digits);
    if let (Some(index), Ok(model)) = (picked, &model)
        && let Some(signal) = model.candidates.get(index)
    {
        pick_response(state, model, signal);
    }
}

/// A family as the card's table reads it.
struct FamilyResponses {
    /// The quantities its members step.
    quantities: Option<String>,
    /// What one member is called.
    noun: &'static str,
    /// The figures of every member that has the response.
    members: Vec<inspector::MemberResponse>,
    /// Why the samples of one could not be read.
    unread: Option<String>,
}

/// The members of a family read so far, by their place in it: a member's
/// figures, none where it has no such response, or why it could not be read.
type MembersRead = std::collections::HashMap<usize, Result<Option<BodeFigures>, String>>;

/// One member's figures, and its peak gain for a conversion.
type BodeFigures = (rspice_results::bode::AcBodeMetrics, Option<f64>);

/// The measured response of every member of the family the card's
/// analysis is one of, each read off its own sweep, kept with the window
/// until the run history's samples or the measured response change. None
/// for an analysis drawn on its own, and none within it while the samples
/// of a member are still being read: each is measured as they arrive and
/// needs them no more, however few the reader holds at once.
fn family_responses(
    ui: &Ui,
    state: ResultsReads<'_>,
    model: &BodeModel,
) -> Option<Option<std::sync::Arc<FamilyResponses>>> {
    let run = state.model.simulation.active_run()?;
    let key = egui::Id::new((
        "rspice.results.bode.family",
        state.model.simulation.view.data_version,
        run.dataset_id,
        &model.signal,
        model.margins.analysis_index,
    ));
    // An analysis drawn on its own is remembered as such, so no later frame
    // names the members of the run's families to find it in none.
    type Held = Option<std::sync::Arc<FamilyResponses>>;
    if let Some(held) = ui.data(|data| data.get_temp::<Held>(key)) {
        return held.map(Some);
    }
    let Some(family) =
        rspice_results_ui::waves::family_of(&run.analyses, model.margins.analysis_index)
    else {
        ui.data_mut(|data| data.insert_temp::<Held>(key, None));
        return None;
    };
    let under_way = key.with("read so far");
    let mut read = ui
        .data(|data| data.get_temp::<std::sync::Arc<MembersRead>>(under_way))
        .unwrap_or_default();
    let mut pending = false;
    for (place, &(index, _)) in family.members.iter().enumerate() {
        if read.contains_key(&place) {
            continue;
        }
        let measured = run
            .analyses
            .get(index)
            .filter(|analysis| analysis.success)
            .and_then(|analysis| {
                let kind = analysis.analysis_type;
                retained::fetch_ac_bode_summary(
                    kind,
                    &analysis.waveforms,
                    index,
                    |waveform: &RetainedTrace| {
                        response_signal(kind, &waveform.name).as_deref()
                            == Some(model.signal.as_str())
                    },
                )
            });
        let figures = match measured {
            None => Ok(None),
            Some(Fetched::Ready(summary)) => {
                let peak_db = matches!(model.kind, ResponseKind::Conversion(_))
                    .then(|| conversion_of(&summary).peak.map(|(decibels, _)| decibels))
                    .flatten();
                Ok(Some((summary.metrics, peak_db)))
            }
            Some(Fetched::Refused(reason)) => Err(reason),
            Some(Fetched::Pending) => {
                pending = true;
                continue;
            }
        };
        std::sync::Arc::make_mut(&mut read).insert(place, figures);
    }
    if pending {
        ui.data_mut(|data| data.insert_temp(under_way, read));
        return Some(None);
    }
    let (quantities, names) = family.by_value();
    let members = names
        .into_iter()
        .enumerate()
        .filter_map(|(place, name)| {
            let (metrics, peak_db) = (*read.get(&place)?.as_ref().ok()?)?;
            Some(inspector::MemberResponse {
                name,
                metrics,
                peak_db,
            })
        })
        .collect();
    let held = std::sync::Arc::new(FamilyResponses {
        quantities,
        noun: family.noun(),
        members,
        unread: read.values().find_map(|read| read.as_ref().err().cloned()),
    });
    ui.data_mut(|data| {
        data.remove::<std::sync::Arc<MembersRead>>(under_way);
        data.insert_temp::<Held>(key, Some(std::sync::Arc::clone(&held)));
    });
    Some(Some(held))
}

/// Show the noise card. The band and the frequency the reader set it to read
/// at, when they did.
pub(super) fn noise_spectrum_right_panel(
    ui: &mut Ui,
    state: ResultsReads<'_>,
) -> Option<inspector::NoiseSpan> {
    let model = build_noise_model(state);
    inspector::noise_spectrum_right_panel(
        ui,
        model.as_ref(),
        state.model.preferences.quantity_presentation_policy(),
        significant_digits(state),
    )
}

/// What the Bode card's margins mark on one pane of the Bode sheet: the gain
/// margin on the pane drawing the measured loop gain's magnitude, the phase
/// margin on the pane drawing its phase. Only a stability analysis's loop
/// gain has margins, and only the run shown is marked.
pub(super) fn margin_marks(
    state: &mut ResultsParts<'_>,
    model: &rspice_results_ui::waves::StripModel,
    pane: &rspice_results_ui::waves::UnitPane,
    tokens: &rspice_ui_kit::tokens::Tokens,
) -> MarginMarks {
    if state.results.session.viewer != ResultViewer::Bode {
        return MarginMarks::default();
    }
    let Ok(bode) = build_model(state) else {
        return MarginMarks::default();
    };
    let Some(run) = state.model.simulation.active_run() else {
        return MarginMarks::default();
    };
    let Some(analysis) = run.analyses.get(bode.margins.analysis_index) else {
        return MarginMarks::default();
    };
    if bode.kind != ResponseKind::LoopGain
        || super::AnalysisPresentationKey::new(run.dataset_id, analysis) != model.analysis_key
    {
        return MarginMarks::default();
    }
    let draws = |index: Option<usize>| {
        let Some(name) = index
            .and_then(|index| analysis.waveforms.get(index))
            .map(|waveform| waveform.as_ref().name.as_str())
        else {
            return false;
        };
        pane.traces.iter().any(|&trace| {
            trace < model.signal_trace_count
                && model
                    .traces
                    .get(trace)
                    .is_some_and(|trace| trace.source_waveform_name == name)
        })
    };
    let digits = significant_digits(state.results_reads());
    let color = tokens.color.warn;
    if draws(Some(bode.margins.mag_index)) {
        margins::gain_marks(&bode.margins.metrics, color, digits)
    } else if draws(bode.phase_index) {
        let policy = state.model.preferences.quantity_presentation_policy();
        margins::phase_marks(&bode.margins.metrics, color, &policy, digits)
    } else {
        MarginMarks::default()
    }
}

/// Results ▸ Displayed significant digits, or the open result document's own.
fn significant_digits(state: ResultsReads<'_>) -> usize {
    let presentation = state.presentation_policy();
    usize::from(presentation.displayed_significant_digits().get())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    use crate::state::{
        AnalysisResult, AnalysisResultProvenance, AnalysisType, RetainedTrace, SimulationRun,
    };
    use crate::workbench::documents::result_document::test_fixtures::stored_transient;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// How many traces the selected ordinary-noise spectrum draws. The card
    /// stopped stating the count, so the shape is asked directly.
    fn selected_noise_trace_count(state: &ResultsTestHost) -> Option<usize> {
        let run = state.model.simulation.active_run()?;
        let (_, analysis) = selected_noise_analysis(state.results_reads())?;
        Some(noise_spectrum_shape(state.results_reads(), run.dataset_id, analysis)?.trace_count)
    }

    fn ac_result(
        source_id: AnalysisInstanceId,
        signal: &str,
        magnitude: [f64; 2],
    ) -> AnalysisResult {
        AnalysisResult::new(1, AnalysisType::Ac, "AC")
            .with_waveforms(vec![RetainedTrace::new(
                format!("|{signal}|"),
                vec![1.0, 10.0],
                magnitude.to_vec(),
                "#fff",
            )])
            .with_provenance(
                AnalysisResultProvenance::new(
                    source_id,
                    ObjectRevision::INITIAL,
                    ContentDigest::from_bytes([0x73; 32]),
                    Vec::new(),
                )
                .expect("valid AC provenance"),
            )
    }

    /// The Bode sheet tags a stability loop's margins where the card reads
    /// them: the gain margin on the 0 dB reference of the pane drawing the
    /// loop's gain, the phase margin on the −180° reference of the pane
    /// drawing its phase, and nothing on any other pane.
    #[test]
    fn a_stability_loop_tags_its_margins_on_its_gain_and_phase_panes() {
        // L = 4/(1 + jf/1 kHz)³: GM 6.02 dB at 1.73 kHz, PM 27.1° at 1.23 kHz.
        let frequency: Vec<f64> = (0..=30).map(|i| 10f64.powf(f64::from(i) / 5.0)).collect();
        let polar: Vec<(f64, f64)> = frequency
            .iter()
            .map(|&f| {
                let x = f / 1.0e3;
                (4.0 / (1.0 + x * x).powf(1.5), -3.0 * x.atan().to_degrees())
            })
            .collect();
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Stb, "STB").with_waveforms(vec![
                RetainedTrace::new(
                    rspice_results::nyquist::LOOP_GAIN_DECIBELS_TRACE,
                    frequency.clone(),
                    polar
                        .iter()
                        .map(|(m, _)| 20.0 * m.log10())
                        .collect::<Vec<_>>(),
                    "#00aaff",
                )
                .with_unit("dB"),
                RetainedTrace::new(
                    rspice_results::nyquist::LOOP_PHASE_TRACE,
                    frequency,
                    polar
                        .iter()
                        .map(|&(_, degrees)| degrees)
                        .collect::<Vec<_>>(),
                    "#00aaff",
                )
                .with_unit("°"),
            ]),
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.results.results.session.viewer = ResultViewer::Bode;
        let metrics = build_model(&mut state.results_parts())
            .expect("Bode model")
            .margins
            .metrics;

        let tokens = crate::ui::tokens::Tokens::default();
        let presentation = state.model.preferences.result_presentation_policy();
        let models = super::super::waves::cached_models(
            &state.model.simulation,
            &mut state.results.results,
            presentation.complex_number_display(),
            &tokens,
        );
        let mut marks = Vec::new();
        for pane in models[0].unit_panes() {
            let found = margin_marks(&mut state.results_parts(), &models[0], &pane, &tokens);
            for marker in found.markers {
                marks.push((
                    pane.axis_unit().to_owned(),
                    marker.label,
                    marker.x,
                    marker.y,
                    found.references.clone(),
                ));
            }
        }

        let [gain, phase] = &marks[..] else {
            panic!("one mark on each of two panes: {marks:?}");
        };
        assert_eq!(gain.0, "dB");
        assert!(gain.1.starts_with("GM 6.02"), "{}", gain.1);
        assert_eq!((gain.2, gain.3), (metrics.f180.unwrap(), 0.0));
        assert!(gain.4.is_empty());
        assert_eq!(phase.0, "°");
        assert!(phase.1.starts_with("PM 27.1"), "{}", phase.1);
        assert_eq!(phase.2, metrics.ugf.unwrap());
        assert!((phase.3 + 180.0).abs() < 1e-9);
        assert_eq!(phase.4, [phase.3]);

        state.results.results.session.viewer = ResultViewer::Waves;
        for pane in models[0].unit_panes() {
            let found = margin_marks(&mut state.results_parts(), &models[0], &pane, &tokens);
            assert!(found.markers.is_empty() && found.references.is_empty());
        }
    }

    #[test]
    fn bode_model_follows_the_selected_same_kind_ac_instance() {
        let first_id = AnalysisInstanceId::new();
        let second_id = AnalysisInstanceId::new();
        let mut run = SimulationRun::new(1);
        run.add_analysis(ac_result(first_id, "V(first)", [10.0, 1.0]));
        run.add_analysis(ac_result(second_id, "V(second)", [100.0, 10.0]));

        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));

        assert!(state.model.simulation.select_analysis(0));
        let first = build_model(&mut state.results_parts()).expect("first model");
        assert_eq!(first.margins.analysis_index, 0);
        assert_eq!(first.margins.metrics.adc_db, Some(20.0));

        assert!(state.model.simulation.select_analysis(1));
        let second = build_model(&mut state.results_parts()).expect("second model");
        assert_eq!(second.margins.analysis_index, 1);
        assert_eq!(second.margins.metrics.adc_db, Some(40.0));
    }

    /// The card measures the response the reader chose, and offers every
    /// response the analysis holds. With no choice, or one the analysis no
    /// longer has, it measures the first response on the plot, none having
    /// been put on since the run arrived.
    #[test]
    fn the_card_measures_the_chosen_response() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![
                RetainedTrace::new("|V(out)|", vec![1.0, 10.0], vec![10.0, 1.0], "#fff"),
                RetainedTrace::new("|V(mid)|", vec![1.0, 10.0], vec![100.0, 10.0], "#fff"),
            ]),
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        let measured = |state: &mut ResultsTestHost| {
            let model = build_model(&mut state.results_parts()).expect("Bode model");
            (model.signal, model.margins.metrics.adc_db, model.candidates)
        };

        let (signal, _, candidates) = measured(&mut state);
        assert_eq!(candidates, ["V(out)", "V(mid)"]);
        assert_eq!(signal, "V(out)", "the first response on the plot");

        super::super::sheet_settings::keep(
            &mut state.results_parts(),
            ResultViewer::Bode,
            Some(SheetSettingValue::Bode {
                measured_signal: "V(mid)".to_owned(),
            }),
        );
        let (signal, adc_db, _) = measured(&mut state);
        assert_eq!((signal.as_str(), adc_db), ("V(mid)", Some(40.0)));

        super::super::sheet_settings::keep(
            &mut state.results_parts(),
            ResultViewer::Bode,
            Some(SheetSettingValue::Bode {
                measured_signal: "V(gone)".to_owned(),
            }),
        );
        assert_eq!(measured(&mut state).0, "V(out)");
    }

    /// The reader's pick in the card holds while the plot holds the
    /// responses it held when they picked: a response put on the plot after
    /// it takes the card, and taken off again, as an undo of the tick takes
    /// it off, hands the card back to the pick.
    #[test]
    fn a_pick_holds_until_the_plot_changes() {
        let trace = |name: &str, gain: f64, plotted: bool| {
            let mut trace = RetainedTrace::new(name, vec![1.0, 10.0], vec![gain, 1.0], "#fff");
            trace.visible = plotted;
            trace
        };
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![
                trace("|V(a)|", 10.0, true),
                trace("|V(b)|", 100.0, true),
                trace("|V(c)|", 1000.0, false),
            ]),
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();
        assert_eq!(measured(&mut state), "V(a)");

        let model = build_model(&mut state.results_parts()).expect("Bode model");
        pick_response(&mut state.results_parts(), &model, "V(b)");
        state.quick_frame();
        assert_eq!(measured(&mut state), "V(b)");

        tick(&mut state, "|V(c)|", true);
        assert_eq!(
            measured(&mut state),
            "V(c)",
            "the plot changed: the pick is let go"
        );

        tick(&mut state, "|V(c)|", false);
        assert_eq!(
            measured(&mut state),
            "V(b)",
            "the plot holds what it held when the reader picked"
        );
    }

    /// Every text the shown run's Bode card paints.
    fn painted_card(state: &mut ResultsTestHost) -> Vec<String> {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        painted_card_in(&ctx, state)
    }

    /// [`painted_card`], a further frame of the window `ctx`.
    fn painted_card_in(ctx: &egui::Context, state: &mut ResultsTestHost) -> Vec<String> {
        fn collect(shape: &egui::Shape, text: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(value) => text.push(value.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, text)),
                _ => {}
            }
        }
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 900.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .show(ctx, |ui| right_panel(ui, &mut state.results_parts()));
            },
        );
        let mut text = Vec::new();
        for shape in output.shapes {
            collect(&shape.shape, &mut text);
        }
        text
    }

    /// Reads only the columns of up to so many rows, the rest still on
    /// their way.
    struct UpTo(std::sync::atomic::AtomicUsize);

    impl rspice_results::waveform::ReadService for UpTo {
        fn request(
            &self,
            _run: u64,
            values: &rspice_results::waveform::WaveformValues,
            x: &rspice_results::waveform::WaveformValues,
            read: rspice_results::waveform::Read,
        ) -> Option<rspice_results::waveform::ReadValue> {
            (values.len() <= self.0.load(std::sync::atomic::Ordering::SeqCst))
                .then(|| rspice_results::waveform::perform(values, x, read))
        }
    }

    /// The card says its samples are being read until they are, and lists a
    /// row for every member of a family once the last has arrived, with
    /// nothing else changed; until then it states no member's figures as the
    /// family's.
    #[test]
    fn a_familys_table_waits_for_every_member_to_be_read() {
        use rspice_results::provenance::{
            AnalysisResultFamilyMember, AnalysisResultStepCoordinate,
        };
        static READER: UpTo = UpTo(std::sync::atomic::AtomicUsize::new(0));
        rspice_results::waveform::never_wait_for_reads_here();
        let authored = AnalysisInstanceId::new();
        let mut run = SimulationRun::new(1);
        // Three members of 11, 12 and 13 points, of 20, 26 and 29.5 dB.
        for index in 0..3 {
            let axis: Vec<f64> = (0..11 + index).map(|i| 10f64.powi(i as i32)).collect();
            let gain = 10.0 * (index as f64 + 1.0);
            let magnitude = axis.iter().map(|f| gain / (1.0 + f / 1.0e6)).collect();
            let (mut stored, _) =
                stored_transient(axis, vec![("|V(out)|".to_owned(), magnitude)], None);
            stored.id = index as u64 + 1;
            stored.analysis_type = AnalysisType::Ac;
            let point = AnalysisResultFamilyMember::StepPoint {
                index,
                coordinate: vec![AnalysisResultStepCoordinate {
                    name: "rload".to_owned(),
                    value: (index + 1) as f64,
                    unit: String::new(),
                }],
            };
            let provenance = AnalysisResultProvenance::new(
                authored,
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([7; 32]),
                Vec::new(),
            )
            .and_then(|provenance| provenance.with_family_member(Some(point)))
            .expect("a step's provenance");
            run.add_analysis(stored.with_provenance(provenance));
        }
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let mut card = |rows: usize| {
            READER.0.store(rows, std::sync::atomic::Ordering::SeqCst);
            rspice_results::waveform::read_through(&READER, || painted_card_in(&ctx, &mut state))
        };
        let says = |text: &[String], words: &str| text.iter().any(|label| label.contains(words));

        let text = card(0);
        assert!(
            says(&text, "samples of this response are still"),
            "{text:?}"
        );
        let text = card(12);
        assert!(says(&text, "samples of the family are still"), "{text:?}");
        assert!(!says(&text, "20.00") && !says(&text, "26.02"), "{text:?}");
        let text = card(13);
        for gain in ["20.00", "26.02", "29.54"] {
            assert!(says(&text, gain), "{gain}: {text:?}");
        }
        assert!(!says(&text, "still being read"), "{text:?}");
    }

    /// The shown run holding `kind`'s response `|V(out)|`, swept over
    /// `axis`: flat to 100 Hz, then falling a pole at 1 kHz.
    fn one_response(kind: AnalysisType, trace: &str) -> ResultsTestHost {
        let axis: Vec<f64> = (0..=40)
            .map(|i| 10f64.powf(1.0 + f64::from(i) / 10.0))
            .collect();
        let magnitude = axis
            .iter()
            .map(|f| 0.5 / (1.0 + (f / 1.0e3).powi(2)).sqrt())
            .collect::<Vec<_>>();
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, kind, "response")
                .with_waveforms(vec![RetainedTrace::new(trace, axis, magnitude, "#fff")]),
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state
    }

    /// A periodic transfer, every kind swept over the offset from its
    /// carrier, reads as a conversion: its gain at the first offset named
    /// by the offset, never a DC gain, its peak and where it peaks, and
    /// where it falls 3 dB from the first offset's gain; no unity-gain
    /// crossing and no note about margins or a pole.
    #[test]
    fn a_periodic_transfer_reaches_the_card_as_a_conversion() {
        for kind in [AnalysisType::Pac, AnalysisType::Pxf] {
            let mut state = one_response(kind, "|V(out)[sb=+1]|");
            let model = build_model(&mut state.results_parts()).expect("Bode model");
            let ResponseKind::Conversion(conversion) = model.kind else {
                panic!("{kind:?} reads as {:?}", model.kind);
            };
            assert_eq!(conversion.first_offset_hz, Some(10.0));
            assert_eq!(conversion.peak.map(|(_, hertz)| hertz), Some(10.0));
            let text = painted_card(&mut state);
            for row in [
                "Gain at 10.00 Hz",
                "Peak gain",
                "Peak offset",
                "\u{2212}3 dB re first offset",
            ] {
                assert!(text.iter().any(|label| label == row), "{kind:?}: {text:?}");
            }
            for gone in ["A_dc", "A(f_min)", "Unity-gain freq"] {
                assert!(
                    !text.iter().any(|label| label == gone),
                    "{kind:?}: {text:?}"
                );
            }
            assert!(
                !text
                    .iter()
                    .any(|label| label.starts_with("Stability margins")
                        || label.starts_with("Sweep starts above")),
                "{kind:?}: {text:?}"
            );
        }
    }

    /// An `.AC` and a `.TF` response read as they always have: gain at the
    /// bottom of the sweep, bandwidth, the unity-gain crossing and the note
    /// that margins are read from a loop gain.
    #[test]
    fn a_driven_response_reaches_the_card_unchanged() {
        for kind in [AnalysisType::Ac, AnalysisType::Tf] {
            let mut state = one_response(kind, "|V(out)|");
            let model = build_model(&mut state.results_parts()).expect("Bode model");
            assert_eq!(model.kind, ResponseKind::Response, "{kind:?}");
            let text = painted_card(&mut state);
            for row in ["A_dc", "\u{2212}3 dB bandwidth", "Unity-gain freq"] {
                assert!(text.iter().any(|label| label == row), "{kind:?}: {text:?}");
            }
            assert!(
                text.iter()
                    .any(|label| label.starts_with("Stability margins are read")),
                "{kind:?}: {text:?}"
            );
        }
    }

    /// Tick `trace` of the shown run's first analysis in the data browser,
    /// on or off, and draw the quick view again.
    fn tick(state: &mut ResultsTestHost, trace: &str, ticked: bool) {
        use rspice_results::result_presentation::SourceWaveformPresentationKey;
        use rspice_results_ui::selection::ResultBrowserSelectionKey;
        let run = state.model.simulation.active_run().expect("the shown run");
        let key = SourceWaveformPresentationKey::new(
            super::super::AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]),
            trace,
        );
        super::super::set_result_quantity_ticked(
            &mut state.results_parts(),
            &ResultBrowserSelectionKey::Waveform(key),
            ticked,
        );
        state.quick_frame();
    }

    /// The response the card measures.
    fn measured(state: &mut ResultsTestHost) -> String {
        build_model(&mut state.results_parts())
            .expect("Bode model")
            .signal
    }

    /// A PAC run keeps each sideband's conversion, none on the plot until
    /// the reader ticks one. The card measures the sideband the reader
    /// ticked, not the last the run retained, and follows each newly ticked
    /// one; taken off, a sideband hands the card back to the one before.
    #[test]
    fn the_card_measures_the_sideband_the_reader_ticked() {
        let offsets = vec![10.0, 100.0, 1.0e3];
        let sideband = |name: &str, gain: f64| {
            let mut trace = RetainedTrace::new(name, offsets.clone(), vec![gain; 3], "#fff");
            trace.visible = false;
            trace
        };
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Pac, "PAC").with_waveforms(vec![
                sideband("|V(out)[sb=+1]|", 0.5),
                sideband("|V(out)[sb=-1]|", 0.25),
            ]),
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();

        tick(&mut state, "|V(out)[sb=+1]|", true);
        assert_eq!(measured(&mut state), "V(out)[sb=+1]");

        tick(&mut state, "|V(out)[sb=-1]|", true);
        assert_eq!(measured(&mut state), "V(out)[sb=-1]");

        tick(&mut state, "|V(out)[sb=-1]|", false);
        assert_eq!(measured(&mut state), "V(out)[sb=+1]");
    }

    fn noise_result(analysis_type: AnalysisType, label: &str, name: &str) -> AnalysisResult {
        AnalysisResult::new(1, analysis_type, label).with_waveforms(vec![RetainedTrace::new(
            name,
            vec![1.0, 10.0],
            vec![1.0e-18, 1.0e-16],
            "#fff",
        )])
    }

    /// The whole sheet, end to end: a sweep opened two decades above the
    /// dominant pole reaches the card labelled for what it is.
    #[test]
    fn a_sweep_that_starts_mid_rolloff_reaches_the_card_as_a_f_min() {
        // A single pole at 10 Hz, swept from 1 kHz: the gain has already
        // fallen 40 dB by the first sample.
        let frequency = (0..=30)
            .map(|i| 10f64.powf(3.0 + i as f64 / 10.0))
            .collect::<Vec<_>>();
        let magnitude = frequency
            .iter()
            .map(|f| 1000.0 / (1.0 + (f / 10.0).powi(2)).sqrt())
            .collect::<Vec<_>>();
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Ac, "AC").with_waveforms(vec![
                RetainedTrace::new("|V(out)|", frequency, magnitude, "#fff"),
            ]),
        );

        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        let model = build_model(&mut state.results_parts()).expect("Bode model");

        assert!(!model.margins.metrics.adc_is_dc);
        fn collect(shape: &egui::Shape, text: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(value) => text.push(value.galley.text().to_owned()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, text)),
                _ => {}
            }
        }
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 900.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .show(ctx, |ui| right_panel(ui, &mut state.results_parts()));
            },
        );
        let mut text = Vec::new();
        for shape in output.shapes {
            collect(&shape.shape, &mut text);
        }
        assert!(text.iter().any(|label| label == "A(f_min)"), "{text:?}");
        assert!(
            text.iter().any(|label| label == "\u{2212}3 dB re A(f_min)"),
            "{text:?}"
        );
    }

    /// A diverged AC run still carries whatever partial vectors the engine
    /// emitted before it gave up. Margins read off those vectors are not
    /// measurements, and the sibling sheets all refuse them.
    #[test]
    fn margins_are_withheld_when_the_selected_ac_run_failed() {
        let mut failed = ac_result(AnalysisInstanceId::new(), "V(out)", [10.0, 1.0]);
        failed.success = false;
        failed.error_message = Some("AC analysis did not converge".to_owned());
        let mut run = SimulationRun::new(1);
        run.add_analysis(failed);

        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        assert!(state.model.simulation.select_analysis(0));

        match build_model(&mut state.results_parts()) {
            Err(NoMargins::AnalysisFailed(reason)) => {
                assert_eq!(reason.as_deref(), Some("AC analysis did not converge"));
            }
            Err(other) => panic!("the response exists; only its solve failed: {other:?}"),
            Ok(_) => panic!("a diverged AC run must not produce margins"),
        }
    }

    /// A failed noise run is not a renderable spectrum, exactly as a failed
    /// harmonic-balance or phase-noise run is not.
    #[test]
    fn a_failed_noise_analysis_is_not_a_renderable_ordinary_spectrum() {
        let mut failed = noise_result(AnalysisType::Noise, "NOISE", "onoise");
        failed.success = false;
        failed.error_message = Some("noise analysis did not converge".to_owned());

        assert!(!ordinary_noise_spectrum_is_renderable(&failed));
    }

    /// The contributor table and the spectrum card both bind through
    /// `selected_noise_analysis_index`. When the reader has selected a noise
    /// analysis that carries no ordinary spectrum, substituting a different
    /// analysis puts another run's contributors under the selection.
    #[test]
    fn a_selected_noise_analysis_is_never_replaced_by_a_different_one() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(noise_result(AnalysisType::Pnoise, "PNOISE", "phase_noise"));
        run.add_analysis(noise_result(AnalysisType::Noise, "NOISE", "onoise"));
        run.add_analysis(AnalysisResult::new(3, AnalysisType::Transient, "TRAN"));

        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));

        // The selection is a noise analysis with no ordinary spectrum: the
        // card is empty, not filled from the neighbouring NOISE result.
        assert!(state.model.simulation.select_analysis(0));
        assert_eq!(selected_noise_analysis_index(state.results_reads()), None);

        // The selection is the ordinary-noise result itself.
        assert!(state.model.simulation.select_analysis(1));
        assert_eq!(
            selected_noise_analysis_index(state.results_reads()),
            Some(1)
        );

        // The selection carries no noise intent at all, so the run's own
        // spectrum is the only available answer and is used.
        assert!(state.model.simulation.select_analysis(2));
        assert_eq!(
            selected_noise_analysis_index(state.results_reads()),
            Some(1)
        );

        state.model.simulation.view.active_analysis_idx = None;
        assert_eq!(
            selected_noise_analysis_index(state.results_reads()),
            Some(1)
        );
    }

    #[test]
    fn phase_noise_data_is_never_relabelled_as_an_ordinary_spectrum() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Pnoise, "PNOISE").with_waveforms(vec![
                RetainedTrace::new("phase_noise", vec![1.0, 10.0], vec![-90.0, -110.0], "#fff"),
            ]),
        );
        run.add_analysis(
            AnalysisResult::new(2, AnalysisType::Noise, "NOISE").with_waveforms(vec![
                RetainedTrace::new("onoise", vec![1.0, 10.0], vec![1.0e-18, 1.0e-16], "#fff"),
            ]),
        );

        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));

        // The selected PNOISE analysis holds no ordinary spectrum. Its own
        // phase-noise trace must not be relabelled as one, and neither may
        // the neighbouring NOISE result be substituted for it.
        assert!(state.model.simulation.select_analysis(0));
        assert!(build_noise_model(state.results_reads()).is_none());

        // Selecting the ordinary-noise result gives the card its evidence.
        // The nV/√Hz conversion itself is pinned by the waves pane-stack
        // projection tests.
        assert!(state.model.simulation.select_analysis(1));
        let model = build_noise_model(state.results_reads()).expect("ordinary noise spectrum");
        assert_eq!(&model.frequency[..], &[1.0, 10.0]);
        assert_eq!(selected_noise_trace_count(&state), Some(1));
    }

    /// A run whose noise summary reports no integrated figure still has
    /// its output density: white noise of 4·10⁻¹⁶ V²/Hz from 1 Hz to 10 kHz
    /// integrates to √(4·10⁻¹⁶ × 9999) V rms. With no input-referred
    /// spectrum, the card says why it has no input figure.
    #[test]
    fn a_retained_output_density_integrates_to_the_output_noise() {
        let frequency: Vec<f64> = (0..=40).map(|i| 10f64.powf(f64::from(i) / 10.0)).collect();
        let density = vec![4.0e-16; frequency.len()];
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Noise, "NOISE").with_waveforms(vec![
                RetainedTrace::new("onoise", frequency, density, "#fff").with_unit("V^2/Hz"),
            ]),
        );
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        let model = build_noise_model(state.results_reads()).expect("the noise model");
        let expected = (4.0e-16_f64 * 9999.0).sqrt();
        let total = model.total_rms.expect("the output density integrates");
        assert!((total / expected - 1.0).abs() < 1e-9, "{total} V rms");
        assert_eq!(model.total_rms_unit, "V rms");
        assert!(model.total_absent.is_none());
        assert!(model.input_rms.is_none());
        assert!(model.input_absent.is_some_and(|why| why.contains("gain")));
    }

    #[test]
    fn noise_model_prefers_retained_input_referred_spectrum_without_mixing_references() {
        let mut run = SimulationRun::new(1);
        run.add_analysis(
            AnalysisResult::new(2, AnalysisType::Noise, "NOISE").with_waveforms(vec![
                RetainedTrace::new("onoise", vec![1.0, 10.0], vec![4.0e-18, 9.0e-18], "#fff"),
                RetainedTrace::new(
                    "inoise_spectrum",
                    vec![1.0, 10.0],
                    vec![16.0e-18, 25.0e-18],
                    "#fff",
                ),
                RetainedTrace::new(
                    "noise(R1:thermal)",
                    vec![1.0, 10.0],
                    vec![1.0e-18, 2.25e-18],
                    "#fff",
                ),
            ]),
        );

        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        let _ = build_noise_model(state.results_reads()).expect("input-referred noise model");
        // Input-referred evidence takes the card without mixing in output
        // or contributor traces.
        assert_eq!(selected_noise_trace_count(&state), Some(1));
    }

    #[test]
    fn noise_spectrum_rejects_negative_or_nonmonotonic_retained_samples() {
        let invalid_value =
            AnalysisResult::new(1, AnalysisType::Noise, "negative").with_waveforms(vec![
                RetainedTrace::new("inoise", vec![1.0, 10.0], vec![1.0e-9, -1.0e-9], "#fff"),
            ]);
        let invalid_axis =
            AnalysisResult::new(2, AnalysisType::Noise, "axis").with_waveforms(vec![
                RetainedTrace::new("inoise", vec![10.0, 1.0], vec![1.0e-9, 2.0e-9], "#fff"),
            ]);
        assert!(!ordinary_noise_spectrum_is_renderable(&invalid_value));
        assert!(!ordinary_noise_spectrum_is_renderable(&invalid_axis));
    }

    #[test]
    fn contributor_only_noise_data_never_impersonates_a_total_reference_spectrum() {
        let contributor_only = AnalysisResult::new(1, AnalysisType::Noise, "contributors")
            .with_waveforms(vec![RetainedTrace::new(
                "noise(R1:thermal)",
                vec![1.0, 10.0],
                vec![1.0e-18, 2.0e-18],
                "#fff",
            )]);
        assert!(!ordinary_noise_spectrum_is_renderable(&contributor_only));
    }

    #[test]
    fn hbnoise_spot_spectrum_keeps_its_result_inspector_accessible() {
        let analysis =
            AnalysisResult::new(1, AnalysisType::Hbnoise, "spot HBNOISE").with_waveforms(vec![
                RetainedTrace::new("onoise", vec![1e3], vec![1e-18], "#fff"),
            ]);
        assert!(ordinary_noise_spectrum_is_renderable(&analysis));
        let shape = resolve_noise_spectrum_shape(&analysis).unwrap();
        assert_eq!(shape.anchor, 0);
        assert_eq!(shape.trace_count, 1);
    }
}
