//! Smith chart source qualification, selection and cache coordination.

use std::sync::Arc;

use egui::Ui;
use num_complex::Complex64;
use rspice_results::network_matrix::trace_identity;
use rspice_results::network_matrix::two_port::TwoPortSweep;
use rspice_results::result_presentation::ResultIdentity;
use rspice_results::smith::{SmithSettings, network_term_opens_drawn, network_term_order};
use rspice_results::waveform::{HeldColumn, SharedWaveformValues};

use super::{ResultsParts, ResultsReads};
use crate::results::visualization_document::{SheetSettingValue, SmithMarker};
use crate::state::{ActiveViewer, SpecializedViewerCacheProvenance};
#[cfg(test)]
use crate::workbench::documents::result_document::test_host::ResultsTestHost;

use super::frame_work;
use rspice_results_ui::smith_chart::circles::{ChartCircle, TwoPortFigures};
use rspice_results_ui::smith_chart::view::{self, SmithBarOffer, SmithPlotTrace, SmithSource};

/// Whether an analysis retains a complex AC or harmonic-balance response the
/// Smith sheet can read against the pane's Z₀.
fn retains_response(analysis: &crate::state::AnalysisResult) -> bool {
    // Only an AC or HB analysis retains a response the sheet reads against
    // the pane's Z0, so no other analysis's columns are walked for one: the
    // tab strip asks on every frame.
    matches!(
        analysis.analysis_type,
        crate::state::AnalysisType::Ac | crate::state::AnalysisType::HarmonicBalance
    ) && rspice_results::renderability::retains_smith_response(analysis)
}

/// What the active analysis gives the chart to read.
fn chart_source(
    analysis: Option<&crate::state::AnalysisResult>,
    smith: &rspice_results_ui::smith_chart::SmithChartState,
) -> SmithSource {
    if analysis.is_some_and(retains_response) {
        SmithSource::Responses {
            retained: smith.traces.iter().any(|trace| trace.response),
        }
    } else {
        SmithSource::Network
    }
}

pub(super) fn analysis_is_renderable(analysis: &crate::state::AnalysisResult) -> bool {
    rspice_results::renderability::smith_analysis_is_renderable(analysis, frame_work::note_scan)
        || (retains_response(analysis) && analysis.validate_retained_evidence().is_ok())
}

/// What the tab strip says about this sheet, in the sheet's own words.
///
/// The verdict comes from the workspace memo rather than a fresh walk, which
/// is why it is spelled through the structural gate and not through
/// [`analysis_is_renderable`].
pub(super) fn availability(state: ResultsReads<'_>) -> super::ViewerAvailability {
    if state.model.simulation.active_run().is_some_and(|run| {
        state
            .model
            .simulation
            .active_analysis()
            .is_some_and(|analysis| {
                (retains_response(analysis)
                    || super::analysis_answers_structural_gate(
                        state,
                        run.dataset_id,
                        analysis,
                        super::StructuralGate::SParameterStructure,
                    ))
                    && super::analysis_evidence_is_valid(state, run.dataset_id, analysis)
            })
    }) {
        super::ViewerAvailability::available(
            "Retained complex traces are available: network coefficients against their port \
             impedances, or responses against the pane's Z₀",
        )
    } else {
        super::ViewerAvailability::unavailable(
            "Requires a complex trace: SP, PSP, HBSP or QPSP coefficients, or an AC or HB response",
        )
    }
}

/// The same question with the retained-evidence verdict left to the caller.
///
/// Split out because the per-frame callers — the tab strip's availability
/// gate and the cache synchronizer — take that verdict from the workspace
/// memo instead of walking every retained complex sample again.
pub(super) fn structure_is_renderable(analysis: &crate::state::AnalysisResult) -> bool {
    rspice_results::renderability::smith_structure_is_renderable(analysis, frame_work::note_scan)
        || retains_response(analysis)
}

fn clear(state: &mut ResultsParts<'_>) -> bool {
    state.analysis.smith_chart_state.clear_traces();
    state
        .analysis
        .clear_specialized_viewer_cache_authority(ActiveViewer::SmithChart);
    false
}

/// Rebuild the mutable drawing cache solely from the selected immutable
/// result. Cache provenance makes repeated frames a no-op and prevents a
/// same-shape result from inheriting another run's RF traces.
pub fn synchronize_active_analysis(state: &mut ResultsParts<'_>) -> bool {
    if state
        .results_reads()
        .viewer_capability(ActiveViewer::SmithChart)
        .available
    {
        return true;
    }
    let Some(run) = state.model.simulation.active_run() else {
        return clear(state);
    };
    let Some(analysis) = state.model.simulation.active_analysis() else {
        return clear(state);
    };
    if !structure_is_renderable(analysis)
        || !super::analysis_evidence_is_valid(state.results_reads(), run.dataset_id, analysis)
    {
        return clear(state);
    }
    let provenance = SpecializedViewerCacheProvenance::for_analysis(run.dataset_id, analysis);
    let mut waveforms = analysis.waveforms.clone();
    // A network's own coefficients lead, before the terms between its
    // sidebands, and a differential network's differential terms before its
    // conversions and its common-mode terms; the print lists them so too.
    waveforms.sort_by(|left, right| {
        network_term_order(&left.name).cmp(&network_term_order(&right.name))
    });
    state.analysis.smith_chart_state.clear_traces();
    if let Some(crate::state::AnalysisResultFamilyMetadata::SParameter {
        reference_impedances_ohm,
        ..
    }) = analysis.family_metadata.as_ref()
        && rspice_results::renderability::smith_structure_is_renderable(analysis, |_| {})
    {
        let reference_impedances_ohm = reference_impedances_ohm.clone();
        for waveform in waveforms {
            let Some(identity) = trace_identity(&waveform.name) else {
                continue;
            };
            let port_count = if identity.physical_ports {
                reference_impedances_ohm.len()
            } else {
                reference_impedances_ohm.len() / 2
            };
            if identity.output_port > port_count || identity.input_port > port_count {
                continue;
            }
            let reference_impedance_ohm = (identity.physical_ports
                && identity.output_port == identity.input_port)
                .then(|| reference_impedances_ohm[identity.output_port - 1]);
            let Some(complex) = waveform.complex.as_ref() else {
                continue;
            };
            // The chart holds every point of the network: a stored one is read off the frame,
            // and the sheet is built once every column has arrived.
            let Some((frequencies, real, imaginary)) = held_columns(&waveform.x, complex) else {
                return clear(state);
            };
            // The chart plots the complex coefficient, so it is named S11,
            // not by the magnitude column |S11| it is retained beside.
            let name = if trace_identity(&complex.source_name).is_some() {
                complex.source_name.as_str()
            } else {
                waveform.name.as_str()
            };
            let chart = &mut state.analysis.smith_chart_state;
            if chart
                .load_sparam_data(
                    name,
                    &frequencies,
                    &real,
                    &imaginary,
                    reference_impedance_ohm,
                )
                .is_err()
            {
                return clear(state);
            }
            // The chart opens on each port's reflection in one mode, on its own
            // sideband: a conversion between modes or between sidebands is a
            // gain, not an impedance, and waits in the bar's term list.
            if let Some(trace) = chart.traces.last_mut() {
                trace.visible = network_term_opens_drawn(name);
            }
        }
    } else {
        // Every retained complex response, so the sheet can list them; a
        // response whose sweep the chart cannot place is left out whole
        // rather than drawn in part.
        let analysis_type = analysis.analysis_type;
        for waveform in waveforms {
            if !matches!(
                rspice_results::renderability::polar_quantity_source(
                    analysis_type,
                    None,
                    &waveform
                ),
                Some(rspice_results::renderability::PolarQuantitySource::Response)
            ) {
                continue;
            }
            let Some(complex) = waveform.complex.as_ref() else {
                continue;
            };
            let Some((frequencies, real, imaginary)) = held_columns(&waveform.x, complex) else {
                return clear(state);
            };
            let _ = state.analysis.smith_chart_state.load_response_data(
                &waveform.name,
                &frequencies,
                &real,
                &imaginary,
            );
        }
    }
    if state.analysis.smith_chart_state.traces.is_empty() {
        return clear(state);
    }
    state
        .analysis
        .bind_specialized_viewer_cache(ActiveViewer::SmithChart, provenance);
    true
}

/// A complex trace's sweep and parts, once all three have arrived: a stored trace is read off
/// the frame.
fn held_columns(
    x: &rspice_results::waveform::WaveformValues,
    complex: &rspice_results::waveform::ComplexWaveformComponents,
) -> Option<(HeldColumn, HeldColumn, HeldColumn)> {
    Some((
        x.fetch_whole().ready()?,
        complex.real.fetch_whole().ready()?,
        complex.imag.fetch_whole().ready()?,
    ))
}

/// A derived column built in memory, as a chart holds it.
fn held(values: SharedWaveformValues) -> HeldColumn {
    values.fetch_whole().ready().unwrap_or_default()
}

/// An evaluated locus: frequencies, then the real and imaginary components.
type EvaluatedLocus = (Vec<f64>, Vec<f64>, Vec<f64>);

/// Evaluate a reader's expression on the active analysis as a complex
/// locus: frequencies and rectangular components. The print reads a response
/// by the same rule.
fn evaluate_expression(
    analysis: &crate::state::AnalysisResult,
    text: &str,
) -> Result<EvaluatedLocus, String> {
    rspice_results::calculator::retained::complex_locus(&analysis.waveforms, text)
}

/// The two-port of the selected analysis, resolved once for its samples. A stored sweep the reader
/// service is still reading has none yet and is asked again on a later frame.
fn two_port(state: &mut ResultsParts<'_>, result: ResultIdentity) -> Option<Arc<TwoPortSweep>> {
    let sheet = &mut state.results.session.smith;
    if let Some((held, sweep)) = &sheet.two_port_cache
        && *held == result
    {
        return sweep.clone();
    }
    let resolved = match state.model.simulation.active_analysis() {
        Some(analysis) => TwoPortSweep::resolve(&**analysis),
        None => rspice_results::waveform::Fetched::Ready(None),
    };
    let sweep = match resolved {
        rspice_results::waveform::Fetched::Ready(sweep) => sweep.map(Arc::new),
        rspice_results::waveform::Fetched::Pending => return None,
        rspice_results::waveform::Fetched::Refused(_) => None,
    };
    state.results.session.smith.two_port_cache = Some((result, sweep.clone()));
    sweep
}

/// Whether the chart draws a network term: as it opens, unless the reader
/// switched it.
fn draws_term(
    trace: &rspice_results_ui::smith_chart::state::SParamTrace,
    sheet: &rspice_results_ui::smith_chart::SmithSheetState,
) -> bool {
    trace.visible != sheet.settings.toggled.contains(&trace.name)
}

/// The network terms the chart does not draw, in its order, for the bar to
/// offer.
fn undrawn_terms(
    smith: &rspice_results_ui::smith_chart::SmithChartState,
    sheet: &rspice_results_ui::smith_chart::SmithSheetState,
) -> Vec<String> {
    smith
        .traces
        .iter()
        .filter(|trace| !trace.response && !draws_term(trace, sheet))
        .map(|trace| trace.name.clone())
        .collect()
}

/// The sheet's controls, left-aligned in its bar.
pub(super) fn domain_bar(ui: &mut Ui, state: &mut ResultsParts<'_>) -> bool {
    let Some(result) = super::shown_result(state.results_reads()) else {
        return false;
    };
    let markers = take_up(state);
    let sweep = two_port(state, result);
    let retained = state
        .analysis
        .smith_chart_state
        .traces
        .iter()
        .filter(|trace| trace.response)
        .map(|trace| trace.name.clone())
        .collect::<Vec<_>>();
    let is_response_sheet = state
        .model
        .simulation
        .active_analysis()
        .is_some_and(retains_response);
    let undrawn = undrawn_terms(
        &state.analysis.smith_chart_state,
        &state.results.session.smith,
    );
    let offer = SmithBarOffer {
        responses: is_response_sheet.then_some(retained.as_slice()),
        terms: (!is_response_sheet).then_some(undrawn.as_slice()),
        two_port: sweep.is_some(),
        noise: sweep.as_ref().is_some_and(|sweep| sweep.noise.is_some()),
    };
    let entered = view::domain_bar(ui, &mut state.results.session.smith, offer);
    if let Some(text) = entered {
        let outcome = state
            .model
            .simulation
            .active_analysis()
            .ok_or_else(|| "no analysis is selected".to_owned())
            .and_then(|analysis| evaluate_expression(analysis, &text));
        let sheet = &mut state.results.session.smith;
        match outcome {
            Ok(_) if sheet.settings.responses.contains(&text) => {}
            Ok(_) => sheet.settings.responses.push(text),
            Err(error) => {
                sheet.expression_error = Some(format!("{text}: {error}"));
                sheet.expression_draft = Some(text);
            }
        }
    }
    keep(state, markers);
    true
}

/// One frame's traces, circles and figures.
struct Prepared<'a> {
    traces: Vec<SmithPlotTrace<'a>>,
    /// The markers the view keeps, each found on its locus: a slot of
    /// `traces` and the sample nearest its frequency. A marker whose locus
    /// the frame does not draw is left out.
    markers: Vec<(usize, usize)>,
    figures: Option<TwoPortFigures>,
    circles: Vec<ChartCircle>,
}

/// The view's markers found on this frame's loci.
fn place_markers(traces: &[SmithPlotTrace<'_>], markers: &[SmithMarker]) -> Vec<(usize, usize)> {
    markers
        .iter()
        .filter_map(|marker| {
            let slot = traces.iter().position(|trace| trace.name == marker.trace)?;
            let frequencies = &traces[slot].frequencies;
            let sample = (0..frequencies.len()).min_by(|left, right| {
                (frequencies[*left] - marker.frequency)
                    .abs()
                    .total_cmp(&(frequencies[*right] - marker.frequency).abs())
            })?;
            Some((slot, sample))
        })
        .collect()
}

/// The markers as the view keeps them: each by its locus' name and the
/// frequency of the sample it sits on.
fn kept_markers(traces: &[SmithPlotTrace<'_>], markers: &[(usize, usize)]) -> Vec<SmithMarker> {
    markers
        .iter()
        .filter_map(|&(slot, sample)| {
            let trace = traces.get(slot)?;
            Some(SmithMarker {
                trace: trace.name.to_owned(),
                frequency: *trace.frequencies.get(sample)?,
            })
        })
        .collect()
}

/// Take up what the view keeps for the analysis shown: the chart's settings,
/// put on the sheet, and its markers. What was being typed for another
/// analysis goes.
fn take_up(state: &mut ResultsParts<'_>) -> Vec<SmithMarker> {
    let reads = state.results_reads();
    let of = super::sheet_settings::shown(reads);
    let (settings, markers) = match super::sheet_settings::kept(reads, super::ResultViewer::Smith) {
        Some(SheetSettingValue::Smith { settings, markers }) => (settings, markers),
        _ => Default::default(),
    };
    let sheet = &mut state.results.session.smith;
    if sheet.of != of {
        sheet.of = of;
        sheet.expression_draft = None;
        sheet.expression_error = None;
    }
    if sheet.settings != settings {
        sheet.settings = settings;
    }
    markers
}

/// Take an added trace off the chart, and its own markers with it.
fn remove_response(
    sheet: &mut rspice_results_ui::smith_chart::SmithSheetState,
    markers: &mut Vec<SmithMarker>,
    name: &str,
) {
    sheet.settings.responses.retain(|text| text != name);
    markers.retain(|marker| marker.trace != name);
}

/// Keep the sheet's settings and `markers` with the view, for the analysis
/// shown.
fn keep(state: &mut ResultsParts<'_>, markers: Vec<SmithMarker>) {
    let viewer = super::ResultViewer::Smith;
    let settings = state.results.session.smith.settings.clone();
    let set = !markers.is_empty() || settings != SmithSettings::default();
    let setting = set.then_some(SheetSettingValue::Smith { settings, markers });
    if super::sheet_settings::kept(state.results_reads(), viewer) != setting {
        super::sheet_settings::keep(state, viewer, setting);
    }
}

/// A column kept of a locus.
#[derive(Clone, Copy, Hash)]
enum Column {
    Frequency,
    Real,
    Imaginary,
}

/// Build the frame's traces from the drawing cache and the reader's list,
/// with every Γ column cached under a key that names what it means.
fn prepare<'a>(
    smith: &'a rspice_results_ui::smith_chart::SmithChartState,
    sheet: &'a rspice_results_ui::smith_chart::SmithSheetState,
    derived: &mut rspice_results_ui::derived::DerivedSeries,
    analysis: Option<&crate::state::AnalysisResult>,
    result: ResultIdentity,
    sweep: Option<&TwoPortSweep>,
    stored: &[SmithMarker],
) -> Prepared<'a> {
    let mut traces = Vec::new();
    let empty = rspice_results::waveform::WaveformValues::default;
    // Network coefficients: every retained term, in the inventory's order.
    //
    // The cache and the traces live in disjoint halves of the session, so the
    // arrays are built by reference.
    for (index, trace) in smith
        .traces
        .iter()
        .enumerate()
        .filter(|(_, trace)| !trace.response && !trace.points.is_empty())
    {
        let points = &trace.points;
        let term = result.part(("term", index));
        let column = |column: Column| term.part(column).value();
        let frequencies = derived.get_or(column(Column::Frequency), || {
            points
                .iter()
                .map(|p| p.frequency)
                .collect::<Vec<_>>()
                .into()
        });
        let real = derived.get_or(column(Column::Real), || {
            points.iter().map(|p| p.s.re).collect::<Vec<_>>().into()
        });
        let imaginary = derived.get_or(column(Column::Imaginary), || {
            points.iter().map(|p| p.s.im).collect::<Vec<_>>().into()
        });
        traces.push(SmithPlotTrace {
            index,
            name: &trace.name,
            frequencies: held(frequencies),
            real: held(real),
            imaginary: held(imaginary),
            reference_impedance_ohm: trace.reference_impedance_ohm,
            visible: draws_term(trace, sheet),
            removable: false,
            cache_key: term,
        });
    }
    // Responses the reader listed, read through the pane's reading and Z₀.
    let reading = sheet.settings.reading;
    let reference = sheet.settings.reference_ohm;
    for (position, text) in sheet.settings.responses.iter().enumerate() {
        let response = result.part(("response", text));
        let column = |column: Column| response.part(column).value();
        let retained = smith
            .traces
            .iter()
            .find(|trace| trace.response && trace.name == *text);
        let (frequencies, raw_real, raw_imag) = if let Some(trace) = retained {
            let points = &trace.points;
            (
                derived.get_or(column(Column::Frequency), || {
                    points
                        .iter()
                        .map(|p| p.frequency)
                        .collect::<Vec<_>>()
                        .into()
                }),
                derived.get_or(column(Column::Real), || {
                    points.iter().map(|p| p.s.re).collect::<Vec<_>>().into()
                }),
                derived.get_or(column(Column::Imaginary), || {
                    points.iter().map(|p| p.s.im).collect::<Vec<_>>().into()
                }),
            )
        } else {
            let mut stash = None;
            let frequencies = derived.get_or(column(Column::Frequency), || {
                match analysis.map(|analysis| evaluate_expression(analysis, text)) {
                    Some(Ok((frequencies, real, imag))) => {
                        stash = Some((real, imag));
                        frequencies.into()
                    }
                    _ => empty(),
                }
            });
            let evaluated = |part: usize| {
                stash
                    .as_ref()
                    .map(|(real, imag)| {
                        if part == 0 {
                            real.clone()
                        } else {
                            imag.clone()
                        }
                    })
                    .or_else(|| {
                        analysis
                            .and_then(|analysis| evaluate_expression(analysis, text).ok())
                            .map(|(_, real, imag)| if part == 0 { real } else { imag })
                    })
                    .unwrap_or_default()
            };
            let real = derived.get_or(column(Column::Real), || evaluated(0).into());
            let imag = derived.get_or(column(Column::Imaginary), || evaluated(1).into());
            (frequencies, real, imag)
        };
        if frequencies.is_empty()
            || frequencies.len() != raw_real.len()
            || frequencies.len() != raw_imag.len()
        {
            continue;
        }
        let gamma = |part: usize| {
            Arc::new(
                raw_real
                    .samples(..)
                    .zip(raw_imag.samples(..))
                    .map(|(re, im)| {
                        let gamma = reading.reflection(Complex64::new(re, im), reference);
                        if part == 0 { gamma.re } else { gamma.im }
                    })
                    .collect::<Vec<_>>(),
            )
        };
        // The locus is the response through the reading and its reference.
        let locus = response.part((reading.index(), reference.to_bits()));
        let real = derived.get_or(locus.part(Column::Real).value(), || gamma(0).into());
        let imaginary = derived.get_or(locus.part(Column::Imaginary).value(), || gamma(1).into());
        let index = smith.traces.len() + position;
        traces.push(SmithPlotTrace {
            index,
            name: text,
            frequencies: held(frequencies),
            real: held(real),
            imaginary: held(imaginary),
            reference_impedance_ohm: Some(reference),
            visible: true,
            removable: true,
            cache_key: locus,
        });
    }
    // The circles follow the last marker's frequency, else the sweep's middle.
    let markers = place_markers(&traces, stored);
    let figures = sweep.and_then(|sweep| {
        let marked = markers
            .last()
            .copied()
            .and_then(|(slot, index)| {
                traces
                    .get(slot)
                    .and_then(|trace| trace.frequencies.get(index))
            })
            .and_then(|frequency| sweep.nearest_index(*frequency));
        TwoPortFigures::at(sweep, marked.unwrap_or(sweep.frequencies.len() / 2))
    });
    let circles = figures
        .map(|figures| {
            figures.circles(
                sheet.settings.circles,
                &sheet.settings.gain_db,
                &sheet.settings.noise_db,
            )
        })
        .unwrap_or_default();
    Prepared {
        traces,
        markers,
        figures,
        circles,
    }
}

/// The traces the chart draws, each with the samples the reader marked.
pub(super) fn drawn(state: &mut ResultsParts<'_>) -> Vec<rspice_results_ui::sheet_view::Locus> {
    let Some(result) = super::shown_result(state.results_reads()) else {
        return Vec::new();
    };
    let stored = take_up(state);
    let analysis = state.model.simulation.active_analysis();
    let session = &mut state.results.session;
    let prepared = prepare(
        &state.analysis.smith_chart_state,
        &session.smith,
        &mut session.derived,
        analysis,
        result,
        None,
        &stored,
    );
    let inks = rspice_results::smith::smith_trace_inks(
        prepared
            .traces
            .iter()
            .map(|trace| (trace.name, trace.visible)),
    );
    let marked = |slot: usize| {
        prepared
            .markers
            .iter()
            .filter(|marker| marker.0 == slot)
            .map(|marker| marker.1)
            .collect()
    };
    prepared
        .traces
        .iter()
        .zip(inks)
        .enumerate()
        .filter_map(|(slot, (trace, ink))| {
            Some(rspice_results_ui::sheet_view::Locus {
                name: trace.name.to_owned(),
                unit: String::new(),
                ink: ink?,
                frequencies: trace.frequencies.clone(),
                real: trace.real.clone(),
                imaginary: trace.imaginary.clone(),
                marked: marked(slot),
                reference_ohm: trace.reference_impedance_ohm,
            })
        })
        .collect()
}

/// Present the qualified traces and apply local viewer outcomes.
pub fn show(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let presentation = state.results_reads().presentation_policy();
    let digits = usize::from(presentation.displayed_significant_digits().get());
    let Some(result) = super::shown_result(state.results_reads()) else {
        return;
    };
    let sweep = two_port(state, result);
    let viewer = super::ResultViewer::Smith;
    let stored = take_up(state);
    let kind_tag = super::active_kind_tag(state.results_reads());
    let analysis = state.model.simulation.active_analysis();
    let source = chart_source(analysis, &state.analysis.smith_chart_state);
    let session = &mut state.results.session;
    let prepared = prepare(
        &state.analysis.smith_chart_state,
        &session.smith,
        &mut session.derived,
        analysis,
        result,
        sweep.as_deref(),
        &stored,
    );
    let mut markers = prepared.markers.clone();
    let mut view = session.plot_view(viewer, 0);
    let chart = view::SmithChart {
        traces: &prepared.traces,
        sheet: &session.smith,
        figures: prepared.figures.as_ref(),
        circles: &prepared.circles,
        source,
    };
    let frame = view::show(
        ui,
        &chart,
        &mut view,
        &mut markers,
        &mut session.cache,
        &quantity_policy,
        digits,
        &kind_tag,
    );
    // Each as the trace's name, and whether it is a response the reader
    // added rather than a network term.
    let chosen = |slot: Option<usize>| {
        slot.and_then(|slot| prepared.traces.get(slot))
            .map(|trace| (trace.name.to_owned(), trace.removable))
    };
    let hidden = chosen(frame.as_ref().and_then(|frame| frame.toggled));
    let removed = chosen(frame.as_ref().and_then(|frame| frame.removed));
    let response = frame.map(|frame| frame.plot);
    // A marker the reader placed or took away is the view's.
    let mut marked = if markers == prepared.markers {
        stored
    } else {
        kept_markers(&prepared.traces, &markers)
    };
    drop(prepared);
    let results = &mut state.results;
    // A network term hidden or removed leaves the chart and its legend for
    // the bar's term list; a response the reader added is dropped. Hiding a
    // response does nothing: it is drawn until removed.
    match (hidden, removed) {
        (_, Some((name, true))) => {
            remove_response(&mut results.session.smith, &mut marked, &name);
        }
        (Some((name, false)), _) | (_, Some((name, false))) => {
            let toggled = &mut results.session.smith.settings.toggled;
            if !toggled.remove(&name) {
                toggled.insert(name);
            }
        }
        _ => {}
    }
    keep(state, marked);
    let results = &mut state.results;
    if let Some(response) = response {
        super::record_drawn_axes(results, viewer, &response);
        if response.view.any() {
            *results.session.plot_view_mut(viewer, 0) = view;
        }
    }
}

/// Present the marker, the trace summary and the two-port figures.
pub fn right_panel(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let presentation = state.results_reads().presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let digits = usize::from(presentation.displayed_significant_digits().get());
    // The panel is drawn before the page, so on the first frame of another
    // run it is the panel that reads that run's loci.
    synchronize_active_analysis(state);
    let Some(result) = super::shown_result(state.results_reads()) else {
        return;
    };
    let sweep = two_port(state, result);
    let stored = take_up(state);
    let analysis = state.model.simulation.active_analysis();
    let source = chart_source(analysis, &state.analysis.smith_chart_state);
    let session = &mut state.results.session;
    let prepared = prepare(
        &state.analysis.smith_chart_state,
        &session.smith,
        &mut session.derived,
        analysis,
        result,
        sweep.as_deref(),
        &stored,
    );
    let chart = view::SmithChart {
        traces: &prepared.traces,
        sheet: &session.smith,
        figures: prepared.figures.as_ref(),
        circles: &prepared.circles,
        source,
    };
    view::right_panel(ui, &chart, &prepared.markers, &quantity_policy, digits);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// A retained S-parameter analysis whose S11 locus is `values`.
    fn sparam_analysis(
        id: u64,
        label: &str,
        values: &[(f64, f64)],
    ) -> crate::state::AnalysisResult {
        let x: Vec<f64> = (0..values.len())
            .map(|index| 1.0e9 * (index as f64 + 1.0))
            .collect();
        let waveform = crate::state::RetainedTrace::new(
            "S11",
            x.clone(),
            values.iter().map(|(re, _)| *re).collect::<Vec<_>>(),
            "#0af",
        )
        .with_complex_components(
            "S11",
            values.iter().map(|(re, _)| *re).collect::<Vec<_>>(),
            values.iter().map(|(_, im)| *im).collect::<Vec<_>>(),
        );
        crate::state::AnalysisResult::new(id, crate::state::AnalysisType::SParameter, label)
            .with_family_metadata(crate::state::AnalysisResultFamilyMetadata::SParameter {
                noise_reference_temperature_kelvin: None,
                reference_impedances_ohm: vec![50.0, 50.0],
            })
            .with_waveforms(vec![waveform])
    }

    /// A complex retained trace.
    fn complex_trace(name: &str, x: &[f64], values: &[Complex64]) -> crate::state::RetainedTrace {
        crate::state::RetainedTrace::new(
            name,
            x.to_vec(),
            values.iter().map(|value| value.norm()).collect::<Vec<_>>(),
            "#0af",
        )
        .with_complex_components(
            name,
            values.iter().map(|value| value.re).collect::<Vec<_>>(),
            values.iter().map(|value| value.im).collect::<Vec<_>>(),
        )
    }

    /// An AC analysis of a series RC driven by `Vin`: V(in) = 1 and
    /// I(Vin) = −V(in)/Z, so V(in)/I(Vin) is −Z.
    fn ac_analysis() -> (crate::state::AnalysisResult, Vec<Complex64>) {
        let frequencies = [1.0e6, 1.0e7, 1.0e8];
        let impedances = frequencies
            .iter()
            .map(|frequency| {
                Complex64::new(25.0, -1.0 / (std::f64::consts::TAU * frequency * 10.0e-12))
            })
            .collect::<Vec<_>>();
        let voltage = vec![Complex64::new(1.0, 0.0); 3];
        let current = impedances
            .iter()
            .map(|impedance| -1.0 / impedance)
            .collect::<Vec<_>>();
        let analysis = crate::state::AnalysisResult::new(7, crate::state::AnalysisType::Ac, "AC")
            .with_waveforms(vec![
                complex_trace("V(in)", &frequencies, &voltage),
                complex_trace("I(Vin)", &frequencies, &current),
            ]);
        (analysis, impedances)
    }

    fn host_with(analysis: crate::state::AnalysisResult) -> ResultsTestHost {
        let mut run = crate::state::SimulationRun::new(1);
        run.add_analysis(analysis);
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        assert!(state.model.simulation.select_analysis(0));
        state
    }

    /// An AC input impedance goes on the chart: the expression V(in)/I(Vin)
    /// (negated, since SPICE's source current flows into the + terminal),
    /// read as Z against the pane's Z₀, lands at (Z − Z₀)/(Z + Z₀).
    #[test]
    fn an_ac_input_impedance_is_read_onto_the_chart_against_the_pane_reference() {
        let (analysis, impedances) = ac_analysis();
        let mut state = host_with(analysis);
        assert!(
            availability(state.results_reads()).available,
            "an AC response is a Smith source"
        );
        assert!(synchronize_active_analysis(&mut state.results_parts()));
        let names = state
            .results
            .analysis
            .smith_chart_state
            .traces
            .iter()
            .map(|trace| (trace.name.clone(), trace.response))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [("I(Vin)".to_owned(), true), ("V(in)".to_owned(), true)]
        );

        let parts = state.results_parts();
        let analysis = parts.model.simulation.active_analysis().unwrap();
        assert!(evaluate_expression(analysis, "-V(in)/I(Vin)").is_ok());
        assert!(evaluate_expression(analysis, "V(nowhere)").is_err());
        let sheet = &mut parts.results.session.smith;
        sheet.settings.responses = vec!["-V(in)/I(Vin)".to_owned()];
        sheet.settings.reading = rspice_results_ui::smith_chart::state::ResponseReading::Impedance;
        sheet.settings.reference_ohm = 75.0;
        let analysis = parts.model.simulation.active_analysis();
        let session = &mut parts.results.session;
        let prepared = prepare(
            &parts.analysis.smith_chart_state,
            &session.smith,
            &mut session.derived,
            analysis,
            ResultIdentity::fixture(),
            None,
            &[],
        );
        let trace = prepared
            .traces
            .iter()
            .find(|trace| trace.removable)
            .expect("the expression is drawn");
        assert_eq!(trace.reference_impedance_ohm, Some(75.0));
        for (index, impedance) in impedances.iter().enumerate() {
            let expected = (impedance - 75.0) / (impedance + 75.0);
            let drawn = Complex64::new(trace.real[index], trace.imaginary[index]);
            assert!((drawn - expected).norm() < 1.0e-12, "{drawn} vs {expected}");
        }
        assert!(prepared.figures.is_none(), "an AC run has no two-port");
    }

    /// The circles come from the run's own two-port at the marker's
    /// frequency.
    #[test]
    fn the_circles_follow_the_marker_frequency() {
        let frequencies = [1.0e8, 1.4e9, 2.0e9];
        let column = |pick: fn(usize) -> Complex64| (0..3).map(pick).collect::<Vec<_>>();
        let s11 = column(|_| Complex64::from_polar(0.533, 176.6f64.to_radians()));
        let s12 = column(|_| Complex64::from_polar(0.06, 58.4f64.to_radians()));
        let s21 = column(|index| Complex64::from_polar(2.8 + index as f64, 64.5f64.to_radians()));
        let s22 = column(|_| Complex64::from_polar(0.604, -58.3f64.to_radians()));
        let analysis =
            crate::state::AnalysisResult::new(3, crate::state::AnalysisType::SParameter, "SP")
                .with_family_metadata(crate::state::AnalysisResultFamilyMetadata::SParameter {
                    noise_reference_temperature_kelvin: None,
                    reference_impedances_ohm: vec![50.0, 50.0],
                })
                .with_waveforms(vec![
                    complex_trace("S11", &frequencies, &s11),
                    complex_trace("S12", &frequencies, &s12),
                    complex_trace("S21", &frequencies, &s21),
                    complex_trace("S22", &frequencies, &s22),
                ]);
        let mut state = host_with(analysis);
        assert!(synchronize_active_analysis(&mut state.results_parts()));
        let mut parts = state.results_parts();
        let result = super::super::shown_result(parts.results_reads()).expect("a shown analysis");
        let sweep = two_port(&mut parts, result).expect("a two-port");
        parts.results.session.smith.settings.circles.stability = true;
        let analysis = parts.model.simulation.active_analysis();
        let session = &mut parts.results.session;
        let unmarked = prepare(
            &parts.analysis.smith_chart_state,
            &session.smith,
            &mut session.derived,
            analysis,
            result,
            Some(&sweep),
            &[],
        );
        assert_eq!(unmarked.figures.map(|figures| figures.index), Some(1));
        assert_eq!(unmarked.circles.len(), 2);
        // A marker on the last sample of S11 moves the circles there.
        assert!(unmarked.traces.iter().any(|trace| trace.name == "S11"));
        drop(unmarked);
        let marked = prepare(
            &parts.analysis.smith_chart_state,
            &session.smith,
            &mut session.derived,
            analysis,
            result,
            Some(&sweep),
            &[SmithMarker {
                trace: "S11".to_owned(),
                frequency: 2.0e9,
            }],
        );
        let figures = marked.figures.expect("figures");
        assert_eq!(figures.index, 2);
        assert_eq!(figures.frequency, 2.0e9);
        let expected = sweep.scattering[2].source_stability_circle().unwrap();
        assert!(
            marked
                .circles
                .iter()
                .any(|circle| circle.circle == expected.circle),
            "the source circle is the last sample's"
        );
    }

    fn draw(state: &mut ResultsTestHost) {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let _ = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 700.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut state.results_parts()));
            },
        );
    }

    /// What a chart draws and how it reads it belongs to its analysis: the
    /// next analysis opens as a new chart does, and the first one has its own
    /// again. An added trace taken off takes only its own markers with it.
    #[test]
    fn a_smith_charts_settings_belong_to_its_analysis() {
        let mut run = crate::state::SimulationRun::new(1);
        run.add_analysis(ac_analysis().0);
        run.add_analysis(sparam_analysis(2, "SP", &[(0.1, 0.0), (0.2, 0.1)]));
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        assert!(state.model.simulation.select_analysis(0));
        let mut parts = state.results_parts();
        assert!(take_up(&mut parts).is_empty());
        let set = SmithSettings {
            reference_ohm: 75.0,
            responses: vec!["V(in)".to_owned(), "-V(in)/I(Vin)".to_owned()],
            ..SmithSettings::default()
        };
        let marker = |trace: &str| SmithMarker {
            trace: trace.to_owned(),
            frequency: 1.0e7,
        };
        parts.results.session.smith.settings = set.clone();
        parts.results.session.smith.expression_draft = Some("V(".to_owned());
        keep(&mut parts, vec![marker("V(in)"), marker("-V(in)/I(Vin)")]);

        assert!(state.model.simulation.select_analysis(1));
        let mut parts = state.results_parts();
        assert!(take_up(&mut parts).is_empty());
        let sheet = &parts.results.session.smith;
        assert_eq!(sheet.settings, SmithSettings::default());
        assert_eq!(sheet.expression_draft, None);
        keep(&mut parts, Vec::new());
        assert_eq!(parts.results.session.sheet_settings.len(), 1);

        assert!(state.model.simulation.select_analysis(0));
        let mut parts = state.results_parts();
        let mut markers = take_up(&mut parts);
        assert_eq!(parts.results.session.smith.settings, set);
        remove_response(&mut parts.results.session.smith, &mut markers, "V(in)");
        assert_eq!(markers, [marker("-V(in)/I(Vin)")]);
        assert_eq!(
            parts.results.session.smith.settings.responses,
            ["-V(in)/I(Vin)"]
        );
    }

    /// The Γ-component arrays are cached, and the cache belongs to the result
    /// that filled it. Selecting another analysis of the same run reloads the
    /// loci without moving the data version, so a cache keyed only by trace
    /// ordinal would draw the previous analysis' coefficients under the new
    /// one's name.
    #[test]
    fn the_gamma_arrays_belong_to_the_analysis_that_filled_them() {
        let mut run = crate::state::SimulationRun::new(1);
        run.add_analysis(sparam_analysis(1, "SP low", &[(0.1, 0.0), (0.2, 0.1)]));
        run.add_analysis(sparam_analysis(2, "SP high", &[(-0.6, 0.3), (-0.5, 0.4)]));
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        assert!(state.model.simulation.select_analysis(0));

        assert!(synchronize_active_analysis(&mut state.results_parts()));
        draw(&mut state);
        let first = state.results.analysis.smith_chart_state.traces[0].points[0]
            .s
            .re;
        assert!((first - 0.1).abs() < 1.0e-12, "{first}");

        assert!(state.model.simulation.select_analysis(1));
        assert!(synchronize_active_analysis(&mut state.results_parts()));
        draw(&mut state);
        let second = state.results.analysis.smith_chart_state.traces[0].points[0]
            .s
            .re;
        assert!((second + 0.6).abs() < 1.0e-12, "{second}");

        // The cached component array has to have moved with the selection.
        let key = super::super::shown_result(state.results_reads())
            .expect("the shown analysis")
            .part(("term", 0_usize))
            .part(Column::Real)
            .value();
        let cached = state
            .results
            .results
            .session
            .derived
            .get_or(key, || Vec::new().into());
        assert_eq!(
            cached.sample(0),
            Some(-0.6),
            "the sheet drew the previous analysis' coefficients"
        );
    }

    /// A network analysis retaining `terms` over `ports` ports of 50 Ω.
    fn network_analysis(terms: &[&str], ports: usize) -> crate::state::AnalysisResult {
        let frequencies = [1.0e8, 1.0e9, 2.0e9];
        let values = vec![Complex64::new(0.2, -0.1); frequencies.len()];
        crate::state::AnalysisResult::new(4, crate::state::AnalysisType::SParameter, "SP")
            .with_family_metadata(crate::state::AnalysisResultFamilyMetadata::SParameter {
                noise_reference_temperature_kelvin: None,
                reference_impedances_ohm: vec![50.0; ports],
            })
            .with_waveforms(
                terms
                    .iter()
                    .map(|term| complex_trace(term, &frequencies, &values))
                    .collect(),
            )
    }

    /// The chips the Smith legend draws in one frame, left to right, and the
    /// loci the chart draws, in the chart's order.
    fn legend_and_drawn(state: &mut ResultsTestHost) -> (Vec<String>, Vec<String>) {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 800.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut state.results_parts()));
            },
        );
        let nodes = output
            .platform_output
            .accesskit_update
            .expect("the frame publishes its tree")
            .nodes;
        let mut chips = nodes
            .iter()
            .filter_map(|(_, node)| {
                let name = node.label()?.strip_suffix(" trace selection")?.to_owned();
                Some((node.bounds().map_or(0.0, |bounds| bounds.x0), name))
            })
            .collect::<Vec<_>>();
        chips.sort_by(|left, right| left.0.total_cmp(&right.0));
        let legend = chips.into_iter().map(|(_, name)| name).collect();
        let smith = &state.results.analysis.smith_chart_state;
        let sheet = &state.results.results.session.smith;
        let drawn = smith
            .traces
            .iter()
            .filter(|trace| !trace.response && draws_term(trace, sheet))
            .map(|trace| trace.name.clone())
            .collect();
        (legend, drawn)
    }

    /// A mixed-mode network's Smith pane opens on the reflections of its
    /// two pure modes, differential first, and its legend lists exactly the
    /// loci drawn. A conversion the reader adds from the bar joins both, in
    /// its place, and leaves the bar's list.
    #[test]
    fn a_mixed_mode_smith_pane_draws_and_lists_its_pure_mode_reflections() {
        let mut terms = Vec::new();
        for mode in ["cc", "cd", "dc", "dd"] {
            for ports in ["11", "12", "21", "22"] {
                terms.push(format!("S{mode}{ports}"));
            }
        }
        let terms = terms.iter().map(String::as_str).collect::<Vec<_>>();
        let mut state = host_with(network_analysis(&terms, 4));
        assert!(synchronize_active_analysis(&mut state.results_parts()));
        let (legend, drawn) = legend_and_drawn(&mut state);
        assert_eq!(drawn, ["Sdd11", "Sdd22", "Scc11", "Scc22"]);
        assert_eq!(legend, drawn, "the legend lists exactly the loci drawn");
        let offered = undrawn_terms(
            &state.results.analysis.smith_chart_state,
            &state.results.results.session.smith,
        );
        assert_eq!(offered.len(), 12, "{offered:?}");
        assert!(offered.contains(&"Sdc21".to_owned()));

        // What the bar's term list does with the term picked from it, which
        // the bar then keeps with the view.
        let mut parts = state.results_parts();
        let markers = take_up(&mut parts);
        let settings = &mut parts.results.session.smith.settings;
        settings.toggled.insert("Sdc21".to_owned());
        keep(&mut parts, markers);
        let (legend, drawn) = legend_and_drawn(&mut state);
        assert_eq!(drawn, ["Sdd11", "Sdd22", "Sdc21", "Scc11", "Scc22"]);
        assert_eq!(legend, drawn);
        assert!(
            !undrawn_terms(
                &state.results.analysis.smith_chart_state,
                &state.results.results.session.smith,
            )
            .contains(&"Sdc21".to_owned())
        );
    }

    /// A plain two-port's Smith pane draws and lists S11 and S22 alone; its
    /// transmission terms wait in the bar's list.
    #[test]
    fn a_two_port_smith_pane_draws_and_lists_its_reflections_alone() {
        let mut state = host_with(network_analysis(&["S11", "S12", "S21", "S22"], 2));
        assert!(synchronize_active_analysis(&mut state.results_parts()));
        let (legend, drawn) = legend_and_drawn(&mut state);
        assert_eq!(drawn, ["S11", "S22"]);
        assert_eq!(legend, drawn);
        assert_eq!(
            undrawn_terms(
                &state.results.analysis.smith_chart_state,
                &state.results.results.session.smith,
            ),
            ["S12", "S21"]
        );
    }
}
