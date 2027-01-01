//! WAVES — stacked waveform strips, one per analysis in the active run.
//!
//! Each strip carries its analysis' traces with the strip grammar (header ·
//! legend · actions over a document well). AC strips convert magnitude to dB
//! on the left axis and route phase traces, dashed, to a right axis. A/B
//! cursors live on one strip at a time; their values, deltas and windowed
//! measurements render in the right panel.

#[cfg(test)]
use super::{MarkerKind, TracePresentationKey};
#[cfg(test)]
use crate::ui::plot::{CursorPair, SampleInterpolation};
use rspice_results::number_format::grouped_count;
use rspice_results_ui::derived::DerivedSeries;
use rspice_results_ui::presentation::well_hint;
use rspice_results_ui::waves::cursor_interpolation;
use rspice_results_ui::waves::header as pane_header;
use rspice_results_ui::waves::navigation::shared_axis_viewport_fraction;
#[cfg(test)]
use rspice_results_ui::waves::pane::{apply_family_trace_style, nearest_drawn_trace};
use rspice_results_ui::waves::readout::append_copied_cursor;
pub(super) use rspice_results_ui::waves::{FamilyTraceVisibilityKey, StripModel, UnitPane};
use rspice_results_ui::waves::{StripTrace, anchor_key, family_color};
#[cfg(test)]
use rspice_results_ui::waves::{TraceKind, trace_key};
pub use rspice_results_ui::waves::{
    analysis_default_unit, browser_signal_is_current, browser_signal_unit,
};
mod calculated;
mod drawn;
mod event_markers;
pub(super) mod expression_evaluation;
mod expressions;
use rspice_results_ui::waves::extent::{self, FamilyEnvelopePlan};
mod drop;
mod lanes;
pub(super) use lanes::plot_event_lanes;
pub use lanes::{event_net_plotted, set_event_net_plotted};
pub(super) mod marker_dialog;
mod model_cache;
pub(crate) mod pointer;
pub(super) use model_cache::Withheld;
pub(crate) use model_cache::cached_models;
mod readout;
mod viewport;

pub use super::document_edit::measurement_table::{measurements_count, measurements_page};
pub(crate) use calculated::{CalculatedCurve, expression_outline, plotted_expressions};
pub(crate) use drawn::{drawn_strips, paper};
#[cfg(test)]
use expression_evaluation::evaluate_expression;
use expression_evaluation::{ExpressionWork, Places, evaluate_expression_reading};
pub(crate) use expressions::*;
pub use expressions::{toggle_visibility, waveform_plotted};
pub use readout::save_cursor_table_with_io;
pub(crate) use readout::*;
pub(crate) use viewport::*;

use std::collections::HashSet;
#[cfg(test)]
use std::sync::Arc;

use egui::Ui;

use crate::analysis::calculator;
#[cfg(test)]
use crate::state::AnalysisType;
use crate::state::bus_notations;
use crate::state::{AnalysisResult, SimulationState};
#[cfg(test)]
use crate::ui::plot::Trace;
use crate::ui::plot::sample::SweepShape;
use crate::ui::plot::{self, XScale, fmt_si_significant};
use crate::ui::tokens::Tokens;
use crate::workbench::ComplexNumberDisplay;
#[cfg(test)]
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use rspice_results::family_projection::SourceSampleSelection;
#[cfg(test)]
use rspice_results_ui::waves::navigation::model_x_axis;

use super::frame_work::{self, FrameSampleRead};
use super::{
    AnalysisPresentationKey, ExprSeries, ExprTrace, ExpressionSeriesResult, ExpressionSource,
    ExpressionWaveform, MarkerSelector, ResultsParts, ResultsReads, ResultsState,
    SelectedResultTrace, SourceWaveformPresentationKey, WavePanePresentationKey,
    WaveformPresentationKey,
};
#[cfg(test)]
use rspice_results_ui::waves::stack::set_pane_log_y;
use rspice_results_ui::waves::stack::{
    PaneFit, active_pane, model_is_visible, pane_fit, pane_log_y, pane_name, set_shared_x_view,
    shared_x_view,
};
mod stack_host;

/// Project the host-selected retained sources into the shared waveform model.
#[cfg(test)]
pub(super) fn build_models(
    simulation: &SimulationState,
    derived: &mut DerivedSeries,
    tokens: &Tokens,
    phase_continuous: bool,
    complex_display: ComplexNumberDisplay,
    ac: rspice_results_ui::waves::AcDisplay,
    selection: Option<&SourceSampleSelection>,
    hidden_family_traces: &rspice_results_ui::waves::HiddenFamilyTraces,
) -> Vec<StripModel> {
    build_shown_models(
        simulation,
        derived,
        tokens,
        rspice_results_ui::waves::ProjectionOptions {
            phase_continuous,
            complex_display,
            ac,
            selection,
            hidden_family_traces,
            waveform_visibility: &std::collections::HashMap::new(),
            signals: None,
        },
    )
}

/// [`build_models`] of the signals `options` puts on the plot: the reader's
/// ticks over the dataset's own choice.
pub(super) fn build_shown_models(
    simulation: &SimulationState,
    derived: &mut DerivedSeries,
    tokens: &Tokens,
    options: rspice_results_ui::waves::ProjectionOptions<'_>,
) -> Vec<StripModel> {
    let display_runs = simulation.display_runs();
    let whole = simulation.overlaid_dataset_ids();
    let overlaid = rspice_results_ui::waves::Overlaid {
        whole: &whole,
        signals: &simulation.view.overlaid_signals,
    };
    rspice_results_ui::waves::build_models_over(
        &display_runs,
        Some(overlaid),
        derived,
        tokens,
        options,
        |index| super::incomplete_evidence_reason(&display_runs[0].analyses[index]),
    )
}

pub fn source_waveform_anchor(
    state: &mut ResultsParts<'_>,
    source_name: &str,
) -> Option<(AnalysisPresentationKey, WaveformPresentationKey)> {
    let active_analysis_index = state.model.simulation.view.active_analysis_idx?;
    source_waveform_anchor_in(state, active_analysis_index, source_name)
}

/// The drawn trace of `source_name` in the strip of the shown run's analysis
/// at `analysis_index`, as a marker anchors to it.
pub(super) fn source_waveform_anchor_in(
    state: &mut ResultsParts<'_>,
    analysis_index: usize,
    source_name: &str,
) -> Option<(AnalysisPresentationKey, WaveformPresentationKey)> {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        &Tokens::default(),
    );
    let model = models
        .iter()
        .find(|model| model.analysis_index == analysis_index)?;
    let trace = model
        .traces
        .iter()
        .filter(|trace| !trace.overlay && trace.source_waveform_name == source_name)
        .min_by_key(|trace| trace.family_group_ordinal.is_some())?;
    Some((model.analysis_key, anchor_key(model, trace)))
}

/// The strips the shown run draws, with the expressions the analysis at
/// `analysis_index` draws beside its signals, evaluated.
pub(super) fn read_strips(
    state: &mut ResultsParts<'_>,
    analysis_index: usize,
    t: &Tokens,
) -> (std::sync::Arc<Vec<StripModel>>, Vec<ResolvedExpr>) {
    let complex_display = state
        .results_reads()
        .presentation_policy()
        .complex_number_display();
    let models = cached_models(&state.model.simulation, state.results, complex_display, t);
    let expressions = models
        .iter()
        .find(|model| model.analysis_index == analysis_index)
        .map(|model| expressions::resolve_strip_exprs(state, model, t))
        .unwrap_or_default();
    // An expression that could not be evaluated leaves the pane it was
    // routed to, which only its evaluation tells.
    let models = cached_models(&state.model.simulation, state.results, complex_display, t);
    (models, expressions)
}

/// Keep the instrument strip bound to an exact, currently visible waveform
/// pane. Stable analysis identity and engineering unit are used instead of
/// transient pane ordinals, so hiding or reordering a strip cannot redirect an
/// action to unrelated data.
pub(super) fn reconcile_active_pane(state: &mut ResultsParts<'_>, t: &Tokens) {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    if active_pane(&models, &state.results.session, StripSurface::Sheet).is_some() {
        return;
    }

    let preferred_analysis = state
        .results
        .valid_selected_trace(&state.model.simulation)
        .map(SelectedResultTrace::analysis_key)
        .or_else(|| {
            state.results.session.cursor_strip.and_then(|index| {
                models
                    .iter()
                    .find(|model| model.analysis_index == index)
                    .map(|model| model.analysis_key)
            })
        });
    let next = preferred_analysis
        .and_then(|analysis| {
            models.iter().find(|model| {
                model.analysis_key == analysis
                    && model_is_visible(model, &models, &state.results.session)
            })
        })
        .or_else(|| {
            models
                .iter()
                .find(|model| model_is_visible(model, &models, &state.results.session))
        })
        .and_then(|model| {
            model
                .unit_panes()
                .first()
                .map(|pane| WavePanePresentationKey {
                    analysis: model.analysis_key,
                    unit: pane.unit.to_owned(),
                })
        });
    state.results.session.active_wave_pane = next;
}

/// Keep the instrument on the strip the dock's Plot page draws: `shown`'s
/// when the sheet has it, else the first, as the page fits it. While the
/// page is in front its band's tools act on that strip, so an active pane
/// of an analysis the page does not draw, or a strip drawn against a signal
/// it does not draw, hands them to the page's top pane. Returns the
/// analysis the page draws, none while it has nothing to draw.
pub(super) fn reconcile_plot_page_pane(
    state: &mut ResultsParts<'_>,
    t: &Tokens,
    shown: Option<AnalysisPresentationKey>,
) -> Option<AnalysisPresentationKey> {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    let model = shown
        .and_then(|shown| models.iter().find(|model| model.analysis_key == shown))
        .or_else(|| models.first())?;
    let session = &mut state.results.session;
    session.xy_focus.active = None;
    let panes = model.unit_panes();
    let drawn = session.active_wave_pane.as_ref().is_some_and(|key| {
        key.analysis == model.analysis_key && panes.iter().any(|pane| pane.unit == key.unit)
    });
    if !drawn {
        session.active_wave_pane = panes.first().map(|pane| WavePanePresentationKey {
            analysis: model.analysis_key,
            unit: pane.unit.to_owned(),
        });
    }
    Some(model.analysis_key)
}

fn matching_spec_limits(
    state: ResultsReads<'_>,
    model: &StripModel,
    pane: &UnitPane,
    t: &Tokens,
) -> Vec<plot::LimitLine> {
    // The bounds a run was judged against are the ones its receipt froze, not
    // the ones the workspace is authoring now. Drawn as overlays on a
    // completed run's waveforms, a limit edited after the run put a line the
    // run had never been measured against straight across its curve — beside
    // the verdict the run had actually earned.
    let specifications = state.model.active_run_specifications();
    let mut seen = HashSet::new();
    let mut limits = Vec::new();
    for trace in pane
        .traces
        .iter()
        .filter_map(|index| model.traces.get(*index))
        .filter(|trace| trace.visible && !trace.overlay)
    {
        for specification in specifications.iter().filter(|specification| {
            let named = &specification.measurement;
            named.eq_ignore_ascii_case(&trace.source_waveform_name)
                && (*named == trace.source_waveform_name
                    || !model
                        .traces
                        .iter()
                        .any(|other| other.source_waveform_name == *named))
        }) {
            if let Some(minimum) = specification.min.filter(|value| value.is_finite())
                && seen.insert((
                    specification.measurement.to_ascii_lowercase(),
                    0_u8,
                    minimum.to_bits(),
                ))
            {
                limits.push(plot::LimitLine {
                    y: minimum,
                    color: t.color.warn,
                    label: format!(
                        "{} \u{2265} {}",
                        specification.measurement,
                        fmt_si_significant(minimum, &specification.unit, 6)
                    ),
                });
            }
            if let Some(maximum) = specification.max.filter(|value| value.is_finite())
                && seen.insert((
                    specification.measurement.to_ascii_lowercase(),
                    1_u8,
                    maximum.to_bits(),
                ))
            {
                limits.push(plot::LimitLine {
                    y: maximum,
                    color: t.color.warn,
                    label: format!(
                        "{} \u{2264} {}",
                        specification.measurement,
                        fmt_si_significant(maximum, &specification.unit, 6)
                    ),
                });
            }
        }
    }
    limits
}

pub(super) fn spec_limits_available(state: &mut ResultsParts<'_>, t: &Tokens) -> bool {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    active_pane(&models, &state.results.session, StripSurface::Sheet).is_some_and(
        |(model, _, pane)| !matching_spec_limits(state.results_reads(), model, &pane, t).is_empty(),
    )
}

pub(super) fn family_envelope_available(state: &mut ResultsParts<'_>, t: &Tokens) -> bool {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    let generation = state.results.models.generation();
    let Some((model, _, pane)) = active_pane(&models, &state.results.session, StripSurface::Sheet)
    else {
        return false;
    };
    !extent::family_envelopes(&mut state.results.plans.envelopes, generation, model, &pane)
        .series()
        .is_empty()
}

/// Everything dropping a marker at cursor A needs to name where it landed:
/// the analysis and the trace anchor that identify it across a re-run, the
/// trace's display name, the abscissa the cursor sits on, and that trace's
/// retained X column — kept so the marker can be re-sampled without going
/// back through the strip model.
type CursorMarkerTarget = (
    AnalysisPresentationKey,
    WaveformPresentationKey,
    String,
    f64,
    rspice_results::waveform::SharedWaveformValues,
);

fn cursor_marker_target(
    state: ResultsReads<'_>,
    models: &[StripModel],
) -> Option<CursorMarkerTarget> {
    let cursor_x = state
        .results
        .session
        .cursors
        .a
        .filter(|value| value.is_finite())?;
    let (model, _, pane) = active_pane(models, &state.results.session, StripSurface::Sheet)?;
    let pane_traces = pane
        .traces
        .iter()
        .filter_map(|index| model.traces.get(*index))
        .filter(|trace| trace.visible && !trace.overlay)
        .collect::<Vec<_>>();
    let selected_source = state
        .results
        .valid_selected_trace(&state.model.simulation)
        .filter(|selected| selected.analysis_key() == model.analysis_key)
        .map(SelectedResultTrace::source_name);
    let trace = state
        .results
        .session
        .cursor_a_anchor
        .as_ref()
        .filter(|anchor| anchor.analysis == model.analysis_key)
        .and_then(|anchor| {
            pane_traces
                .iter()
                .copied()
                .find(|trace| anchor_key(model, trace) == *anchor)
        })
        .or_else(|| {
            selected_source.and_then(|source| {
                pane_traces
                    .iter()
                    .copied()
                    .find(|trace| trace.source_waveform_name == source)
            })
        })
        .or_else(|| pane_traces.first().copied())?;
    // Only a finiteness gate — the marker carries the X, not this value — but
    // it is gated on the reading the strip will make, so it is taken the same
    // way the strip takes it.
    let sampled = model.trace_value(
        trace,
        cursor_x,
        cursor_interpolation(
            state
                .model
                .preferences
                .result_presentation_policy()
                .cursor_interpolation(),
        ),
    );
    sampled.is_finite().then(|| {
        (
            model.analysis_key,
            anchor_key(model, trace),
            trace.name.clone(),
            cursor_x,
            trace.x.clone(),
        )
    })
}

/// Why no marker can be placed at cursor A, as the strips were last built:
/// `None` when it can, or before any strip was built.
pub(crate) fn marker_at_cursor_a_refusal(state: ResultsReads<'_>) -> Option<&'static str> {
    let models = state.results.models.last_built()?;
    cursor_marker_target(state, models)
        .is_none()
        .then_some("there is no visible trace under cursor A to mark")
}

pub(super) fn marker_at_cursor_a_available(state: &mut ResultsParts<'_>, t: &Tokens) -> bool {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    cursor_marker_target(state.results_reads(), &models).is_some()
}

pub(super) fn drop_marker_at_cursor_a(state: &mut ResultsParts<'_>, t: &Tokens) {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        t,
    );
    let Some((analysis, anchor, trace_name, x, samples)) =
        cursor_marker_target(state.results_reads(), &models)
    else {
        return;
    };
    // Same ownership rule as a plot click, and the same dialog: the pane the
    // cursor is on decides which store retains the marker.
    let placement = super::MarkerPlacement {
        analysis,
        anchor,
        trace_name,
        x,
        samples: &samples,
    };
    if let Some(selector) = super::place_marker(state, placement) {
        marker_dialog::open(state, selector);
    }
}

// ---------------------------------------------------------------------------
// center view
// ---------------------------------------------------------------------------

/// Render the strip stack.
pub fn show(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    show_with_pane_chrome(ui, state, Stack::Sheet);
}

/// Render the same retained strips on the dock's Plot page: `analysis`'
/// strip alone, or the first strip the sheet draws when it draws none of
/// it, fitted to the page. Each pane keeps its legend row alone: zoom and
/// fit stand on the page's band, log Y on the plot's menu, and trace
/// selection and swatch visibility remain fully interactive, while the
/// strip's tag and the expression controls stay on the Results sheet.
pub fn show_compact(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    analysis: Option<AnalysisPresentationKey>,
) {
    show_with_pane_chrome(ui, state, Stack::PlotPage(analysis));
}

/// Which stack a sheet draws.
#[derive(Clone, Copy)]
enum Stack {
    /// The Results sheet's: every analysis, each strip with its header.
    Sheet,
    /// The dock's Plot page: one analysis, fitted.
    PlotPage(Option<AnalysisPresentationKey>),
}

/// The Bode sheet: the run's AC response through the same pane-stack
/// instrument, which [`StripModel::unit_panes`] reads as the mockup's two
/// weighted panes — magnitude over phase on one shared X domain. The AC
/// scope rides the viewer-aware model cache; stability margins stay in the
/// right panel's inspector card.
pub fn show_bode(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    show_with_pane_chrome(ui, state, Stack::Sheet);
}

/// The Noise sheet: retained noise PSDs as an nV/√Hz pane through the same
/// instrument, scoped to Noise analyses by the viewer-aware model cache.
/// The spectrum summary card stays in the right panel.
pub fn show_noise(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    show_with_pane_chrome(ui, state, Stack::Sheet);
}

fn show_with_pane_chrome(ui: &mut Ui, state: &mut ResultsParts<'_>, stack: Stack) {
    // The whole area the strips take is where browser rows can be dropped,
    // including the hint that stands in for strips while there are none.
    let zone = ui.available_rect_before_wrap();
    show_strips(ui, state, stack);
    drop::accept_browser_drop(ui, state, zone);
}

/// Where the reader plots a signal of the run in front: in the Data browser,
/// or in what the run was made from, a deck's output cards or the schematic's
/// probes.
fn nothing_plotted_hint(state: &ResultsParts<'_>) -> &'static str {
    // A pane of a saved document plots the signals put on it: one dropped
    // over it, or one ticked while it is the active pane, which a press in
    // it makes it.
    let session = &state.results.session;
    if let Some(context) = session.persistent_pane_context {
        return if session.persistent_document_pane(context.document_id) == Some(context.pane_id) {
            "Tick signals in the Data browser, or drag them here."
        } else {
            "Drag signals here from the Data browser, or click this pane and tick them."
        };
    }
    let run = state.model.simulation.active_run();
    // Nothing runs again to save more signals of an imported run.
    if run.is_some_and(|run| run.lifecycle == crate::state::SimulationRunLifecycle::Imported) {
        return "Tick signals in the Data browser.";
    }
    let from_deck = run.is_some_and(|run| {
        run.analyses.iter().any(|analysis| {
            analysis.provenance().is_some_and(|provenance| {
                provenance.source_domain() == crate::state::AnalysisResultSourceDomain::ManualDeck
            })
        })
    });
    if from_deck {
        "Tick signals in the Data browser, or name them in the deck with .probe."
    } else {
        "Tick signals in the Data browser, or probe the schematic and run again."
    }
}

fn show_strips(ui: &mut Ui, state: &mut ResultsParts<'_>, stack: Stack) {
    let t = Tokens::get(ui.ctx());
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        &t,
    );
    if models.is_empty() {
        // A refusal raised over strips no longer drawn has no place to stand.
        state.results.pointer_refusal = None;
        if state.model.simulation.active_run().is_none() {
            let shortcut = state.model.preferences.shortcuts().resolved_label(
                state.commands,
                crate::workbench::framework::command_registry::ids::RUN_SIMULATION,
                rspice_app_workbench::workbench::app_state::session::shortcuts::runtime_command_platform(ui.ctx()),
                ui.ctx().os(),
            );
            well_hint(ui, &super::no_results_hint(&shortcut));
        } else {
            rspice_ui_kit::panels::empty_state(
                ui,
                rspice_ui_kit::panels::WorkbenchIcon::Results,
                rspice_results_ui::waves::stack::NOTHING_PLOTTED,
                nothing_plotted_hint(state),
            );
        }
        return;
    }

    let quantity = state.model.preferences.quantity_presentation_policy();
    let trace_width = state.model.preferences.wave_trace_width();
    let fitted = match stack {
        Stack::Sheet => None,
        // A member of a family is drawn on the family's strip.
        Stack::PlotPage(analysis) => analysis
            .and_then(|analysis| {
                let own = models.iter().find(|model| model.analysis_key == analysis);
                own.or_else(|| {
                    let (index, _) = analysis.resolve(state.model.simulation.active_run()?)?;
                    models.iter().find(|model| {
                        let family = model.family.as_ref();
                        family.is_some_and(|family| family.holds(index))
                    })
                })
            })
            .or_else(|| models.first())
            .map(|model| model.analysis_key),
    };
    state.results.fitted_strip = fitted;
    let zone = ui.available_rect_before_wrap();
    rspice_results_ui::waves::stack::show(
        ui,
        &mut stack_host::WaveStackHost(state),
        &models,
        rspice_results_ui::waves::stack::StackOptions {
            pane_chrome: matches!(stack, Stack::Sheet),
            fitted,
            readout: presentation.readout(),
            quantity,
            trace_width,
        },
    );
    // The Cursors section's Snap stands A and B on samples however they moved.
    if rspice_results_ui::waves::cursor_table::snap_cursors(&mut state.results.session, &models) {
        ui.ctx().request_repaint();
    }
    pointer::show_refusal(ui, state, &models, zone);
    // An expression evaluated off the frame lands on a frame after it is in.
    if std::mem::take(&mut state.results.expression_frame_due) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(30));
    }
}

/// What the inspector's Active pane section reports about the pane the
/// instrument is acting on.
///
/// The pane's identity, scale and limit binding live behind this module's
/// privacy, so the inspector asks for them rather than reaching in — and the
/// scale reader sits beside the header toggle that writes it.
pub struct ActivePaneFacts {
    /// The unit that names the pane in a unit-scoped stack.
    pub unit: Option<String>,
    /// The unit the strip's shared X axis is measured in.
    pub x_unit: Option<String>,
    /// The analysis the pane belongs to. A sheet that is not the waveform
    /// stack still draws exactly one analysis, and it is not necessarily the
    /// one the run's analysis selector points at.
    pub analysis: Option<String>,
    pub scale: Option<&'static str>,
    /// Whether the X axis is drawn over decades, and whether the Y axis is.
    pub over_decades: (bool, bool),
    pub limit_mask: &'static str,
    /// The pane's two intervals as numbers, so an axis-limit editor opens on
    /// what the reader is actually looking at rather than on an empty field.
    pub x_extent: Option<(f64, f64)>,
    pub y_extent: Option<(f64, f64)>,
    /// While the reader works in a strip drawn against a signal, what it
    /// draws and the scale of its own X axis: the facts above are then that
    /// strip's, its window and units, not those of the pane it plots.
    pub xy: Option<XyPaneFacts>,
}

/// What the Active pane section states of a strip drawn against a signal
/// beyond what it states of any pane.
pub struct XyPaneFacts {
    /// Its curves and what they are drawn against, "V(out) vs V(in)".
    pub name: String,
    /// The scale its X axis is drawn on, its own and not its analysis'.
    pub x_scale: &'static str,
}

pub fn active_pane_facts(tokens: &Tokens, state: &mut ResultsParts<'_>) -> ActivePaneFacts {
    let limit_mask = if state.results.session.show_spec_limits {
        "specification limits"
    } else {
        "off"
    };
    // The active pane is one of the waveform stack's. Any other sheet is a
    // pane of its own, which has neither that pane's unit nor its scale, and
    // may draw another analysis.
    if !super::viewer_uses_wave_stack(state.results.session.viewer) {
        return ActivePaneFacts {
            unit: None,
            x_unit: None,
            analysis: super::own_analysis_name(state.results_reads()),
            scale: None,
            over_decades: (false, false),
            limit_mask,
            x_extent: None,
            y_extent: None,
            xy: None,
        };
    }
    let analysis = active_pane_analysis(tokens, state);
    if let Some(facts) = active_xy_pane_facts(tokens, state, analysis.clone(), limit_mask) {
        return facts;
    }
    let (x_unit, log_x) = active_pane_x_axis(tokens, state).unzip();
    let (x_extent, y_extent) = active_pane_extents(tokens, state);
    let unit = active_pane_axis_unit(tokens, state);
    let log_y = active_pane_log_y(tokens, state);
    ActivePaneFacts {
        unit,
        x_unit,
        analysis,
        scale: log_y.map(scale_name),
        over_decades: (log_x.unwrap_or_default(), log_y.unwrap_or_default()),
        limit_mask,
        x_extent,
        y_extent,
        xy: None,
    }
}

/// What the status bar reports about the sheet on the Results workspace.
pub struct SharedXStatus {
    /// The X interval the panes are showing.
    pub span: String,
    /// How far that interval is magnified from the full retained sweep.
    pub zoom: f64,
}

/// The visible X interval and its magnification.
///
/// The instrument bar owns the A/B cursor readout, so the status bar's
/// coordinate segment states the view rather than triplicating the cursors —
/// and its zoom chip reports this magnification instead of a canvas scale no
/// waveform sheet has.
pub fn active_shared_x_status(
    tokens: &Tokens,
    state: &mut ResultsParts<'_>,
) -> Option<SharedXStatus> {
    // A distribution or the polar plane plots no shared X interval: the bar
    // states what that sheet draws instead.
    if let Some(domain) = own_domain(state.results_reads()) {
        return domain.map(|span| SharedXStatus { span, zoom: 1.0 });
    }
    let presentation = state.results_reads().presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    // The Nyquist plane plots no interval of its own: its locus spans the
    // loop gain's frequencies, which the bar states instead.
    if state.results.session.viewer == super::ResultViewer::Nyquist {
        return super::nyquist::frequency_span(state.results_reads()).map(|span| SharedXStatus {
            span: hertz_range_text(span, quantity_policy),
            zoom: 1.0,
        });
    }
    // The pole-zero plane states the span of σ and of jω it shows, in rad/s
    // on either plane, spelt as its range fields spell them.
    if state.results.session.viewer == super::ResultViewer::PoleZero {
        use super::axis_range::format_axis_range;
        return super::pz::drawn_span(state.results_reads()).map(|(sigma, omega)| SharedXStatus {
            span: format!(
                "\u{3c3} {} \u{b7} j\u{3c9} {}",
                format_axis_range(sigma, "rad/s"),
                format_axis_range(omega, "rad/s")
            ),
            zoom: 1.0,
        });
    }
    let active = state
        .results
        .session
        .active_wave_pane
        .as_ref()
        .map(|key| key.analysis);
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    let model = match active {
        Some(key) => models.iter().find(|model| model.analysis_key == key),
        None => models.first(),
    }?;
    let full = model.x_range?;
    let view = shared_x_view(&state.results.session, model.analysis_key).unwrap_or(full);
    let (start, end) = shared_axis_viewport_fraction(model.x_scale, full, view);
    let width = end - start;
    Some(SharedXStatus {
        span: x_range_text(model, view, quantity_policy),
        zoom: if width > 0.0 { 1.0 / width } else { 1.0 },
    })
}

/// What a sheet that plots no shared X interval states on the bar instead:
/// the population a distribution draws, the frequencies the polar locus
/// spans, or the values of the quantity a sweep is drawn against. `None` for
/// a sheet that plots the shared interval, and
/// `Some(None)` for one that plots none or has nothing drawn.
fn own_domain(state: ResultsReads<'_>) -> Option<Option<String>> {
    use super::ResultViewer;
    Some(match state.results.session.viewer {
        ResultViewer::Hist => super::hist::active_histogram(state)
            .map(|histogram| format!("{} samples", grouped_count(histogram.total_count))),
        ResultViewer::Scatter | ResultViewer::BoxViolin => super::population::shown(
            &state.model.simulation,
            &state.model.workspace,
            state.results,
        )
        .map(|plan| format!("{} trials", grouped_count(plan.trial_count()))),
        ResultViewer::Polar => super::polar::frequency_span(state).map(|span| {
            hertz_range_text(span, state.model.preferences.quantity_presentation_policy())
        }),
        ResultViewer::Sweep => super::sweep::drawn_span(state),
        ResultViewer::Op | ResultViewer::TransferFunction => None,
        ResultViewer::Table
            if super::table::lists_an_operating_point(&state.model.simulation)
                || (state.results.session.table.points
                    && super::sweep::shown_is_sweep(&state.model.simulation)) =>
        {
            None
        }
        _ => return None,
    })
}

/// A strip's X interval as its axis states it: the range field's own
/// spelling, in the frequency unit the reader chose for a hertz axis.
fn x_range_text(
    model: &StripModel,
    (x0, x1): (f64, f64),
    quantity_policy: crate::quantity::QuantityPresentationPolicy,
) -> String {
    if model.x_unit == "Hz" {
        return hertz_range_text((x0, x1), quantity_policy);
    }
    super::axis_range::format_axis_range((x0, x1), &model.x_unit)
}

/// An interval of frequencies as the range field spells it, in the
/// frequency unit the reader chose.
pub(super) fn hertz_range_text(
    (x0, x1): (f64, f64),
    quantity_policy: crate::quantity::QuantityPresentationPolicy,
) -> String {
    let (scale, offset, unit) = quantity_policy.frequency_axis_transform();
    super::axis_range::format_axis_range((x0 * scale + offset, x1 * scale + offset), unit)
}

/// The analysis the active pane belongs to.
///
/// A sheet that is not the waveform stack picks its own analysis, so the
/// run's analysis selector is not the authority here: the pane is.
fn active_pane_analysis(tokens: &Tokens, state: &mut ResultsParts<'_>) -> Option<String> {
    let key = state.results.session.active_wave_pane.clone()?;
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    let model = models
        .iter()
        .find(|model| model.analysis_key == key.analysis)?;
    let run = state.model.simulation.active_run()?;
    let analysis = run.analyses.get(model.analysis_index)?;
    // A family's pane draws every member: it is named by them all, not by
    // the member that hosts it.
    Some(match &model.family {
        Some(family) => family.pane_name(&analysis.label),
        None => analysis.label.clone(),
    })
}

/// The active pane's X and Y intervals, formatted through the strip's own
/// formatter so they read like every other number on the sheet.
/// The active pane's X and Y intervals, as numbers.
///
/// One derivation, shared with the formatted rows below, so a typed axis
/// limit can never open on a different interval than the one displayed.
/// The unit the active pane's axis reads in: its unit in a stack by unit,
/// the first axis' unit on a strip the reader arranged, none for a plain
/// number.
fn active_pane_axis_unit(tokens: &Tokens, state: &mut ResultsParts<'_>) -> Option<String> {
    let key = state.results.session.active_wave_pane.clone()?;
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    Some(
        models
            .iter()
            .find(|model| model.analysis_key == key.analysis)
            .map_or_else(|| key.unit.clone(), |model| model.pane_axis_unit(&key.unit)),
    )
    .filter(|unit| !unit.is_empty())
}

/// Whether the active pane draws its Y on decades. One owner: the pane's
/// own log-Y flag on ResultsState, read under the key the pane draws by,
/// which on a strip the reader arranged is its axis' unit, not the strip's
/// key the active pane is named by.
fn active_pane_log_y(tokens: &Tokens, state: &mut ResultsParts<'_>) -> Option<bool> {
    let key = state.results.session.active_wave_pane.clone()?;
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    let drawn = models
        .iter()
        .find(|model| model.analysis_key == key.analysis)
        .and_then(|model| {
            model
                .unit_panes()
                .iter()
                .find(|pane| pane.unit == key.unit)
                .map(|pane| pane_log_y(&state.results.session, model, pane))
        });
    Some(drawn.unwrap_or_else(|| state.results.session.log_y_panes.contains(&key)))
}

const fn scale_name(logarithmic: bool) -> &'static str {
    if logarithmic { "logarithmic" } else { "linear" }
}

fn active_pane_extents(
    tokens: &Tokens,
    state: &mut ResultsParts<'_>,
) -> (Option<super::AxisExtent>, Option<super::AxisExtent>) {
    let Some(key) = state.results.session.active_wave_pane.clone() else {
        return (None, None);
    };
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    let Some(model) = models
        .iter()
        .find(|model| model.analysis_key == key.analysis)
    else {
        return (None, None);
    };
    let panes = model.unit_panes();
    let Some((ordinal, pane)) = panes
        .iter()
        .enumerate()
        .find(|(_, pane)| pane.unit == key.unit)
    else {
        return (None, None);
    };
    let x = model
        .x_range
        .map(|full| shared_x_view(&state.results.session, key.analysis).unwrap_or(full));
    let pinned = state
        .results
        .session
        .analysis_plot_view_pane(super::ResultViewer::Waves, key.analysis, pane.slot)
        .y;
    let y = match pinned {
        Some(range) => Some(range),
        None => displayed_pane_auto_y(state, model, pane, ordinal, tokens),
    };
    (x, y)
}

/// Whether the active pane's axis carries an explicit interval: the
/// window of the strip drawn against a signal the reader works in, while
/// they work in one.
pub(crate) fn active_pane_axis_is_pinned(results: &ResultsState, axis: super::PaneAxis) -> bool {
    if let Some(strip) = focused_xy(&results.session).map(|index| &results.session.xy_strips[index])
    {
        return match axis {
            super::PaneAxis::X => strip.x_view.is_some(),
            super::PaneAxis::Y => strip.y_view.is_some(),
        };
    }
    let Some(key) = results.session.active_wave_pane.as_ref() else {
        return false;
    };
    // Resolving the pane ordinal would need the built models, which this
    // accessor deliberately does not take. It does not need them: X is shared
    // by the whole strip, and a pinned Y on any pane of the strip is what the
    // "manual range" state means to a reader either way.
    results
        .session
        .analysis_strip_axis_is_pinned(super::ResultViewer::Waves, key.analysis, axis)
}

/// Pin the active pane's axis to an explicit interval, or clear it.
///
/// X belongs to the strip, not the pane: panes of one analysis always share
/// one abscissa, so an explicit X writes through every pane the way a drag
/// on the shared strip does. Y is the pane's own, because each pane carries
/// its own unit and one interval across volts and amps would mean nothing.
/// A strip drawn against a signal the reader works in holds both axes of
/// its own window, as its zoom does.
pub(crate) fn set_active_pane_axis_range(
    tokens: &Tokens,
    state: &mut ResultsParts<'_>,
    axis: super::PaneAxis,
    range: Option<(f64, f64)>,
) -> bool {
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    if let Some((index, _, _)) = active_xy(&models, &state.results.session, StripSurface::Sheet) {
        let held = &mut state.results.session.xy_strips[index];
        match axis {
            super::PaneAxis::X => held.x_view = range,
            super::PaneAxis::Y => held.y_view = range,
        }
        return true;
    }
    let Some(key) = state.results.session.active_wave_pane.clone() else {
        return false;
    };
    let Some(model) = models
        .iter()
        .find(|model| model.analysis_key == key.analysis)
    else {
        return false;
    };
    let panes = model.unit_panes();
    let Some(slot) = panes
        .iter()
        .find(|pane| pane.unit == key.unit)
        .map(|pane| pane.slot)
    else {
        return false;
    };
    match axis {
        super::PaneAxis::X => {
            set_shared_x_view(&mut state.results.session, key.analysis, range);
        }
        super::PaneAxis::Y => {
            state
                .results
                .session
                .analysis_plot_view_pane_mut(super::ResultViewer::Waves, key.analysis, slot)
                .y = range;
        }
    }
    true
}

/// The unit the active pane's shared X axis is measured in, and whether it is
/// drawn over decades.
fn active_pane_x_axis(tokens: &Tokens, state: &mut ResultsParts<'_>) -> Option<(String, bool)> {
    let key = state.results.session.active_wave_pane.clone()?;
    let presentation = state.results_reads().presentation_policy();
    let models = cached_models(
        &state.model.simulation,
        state.results,
        presentation.complex_number_display(),
        tokens,
    );
    let model = models
        .iter()
        .find(|model| model.analysis_key == key.analysis)?;
    model
        .unit_panes()
        .iter()
        .any(|pane| pane.unit == key.unit)
        .then(|| (model.x_unit.clone(), model.x_scale == XScale::Log10))
}

/// The Y interval one pane of a strip is showing right now, automatic fit
/// included.
///
/// The inspector's extents, the axis-limit editor and the zoom control all
/// read this rather than the traces' own extremes: an expression or a
/// specification limit widens the drawn axis, the X window narrows it, and
/// reporting any other interval meant the typed limits opened on numbers
/// that were not on screen.
pub(super) fn displayed_pane_auto_y(
    state: &mut ResultsParts<'_>,
    model: &StripModel,
    pane: &UnitPane,
    ordinal: usize,
    t: &Tokens,
) -> Option<(f64, f64)> {
    let window = model
        .x_range
        .map(|full| shared_x_view(&state.results.session, model.analysis_key).unwrap_or(full))?;
    let log = pane_log_y(&state.results.session, model, pane);
    let limits = if state.results.session.show_spec_limits {
        matching_spec_limits(state.results_reads(), model, pane, t)
    } else {
        Vec::new()
    };
    // A pane fits the expressions the stack draws on it: those its unit
    // routed to it, or every one on the first pane when none was routed. It
    // never widens itself against a curve another pane carries.
    let routed = !model.expression_panes.is_empty();
    let exprs: Vec<_> = resolve_strip_exprs(state, model, t)
        .into_iter()
        .filter(|expr| {
            if routed {
                pane.expressions.contains(&expr.slot)
            } else {
                ordinal == 0
            }
        })
        .collect();
    let mut fit = PaneFit {
        traces: &pane.traces,
        expressions: &exprs,
        limits: &limits,
        window,
        log,
    };
    let note = |count| frame_work::note_samples(FrameSampleRead::TraceExtremes, count);
    let fitted = pane_fit(&mut state.results.session.derived, model, &fit, note);
    if fitted.is_none() && log {
        // The pane draws a logarithmic axis only over positive values; with
        // none it falls back to the linear one, and so does this.
        fit.log = false;
        return pane_fit(&mut state.results.session.derived, model, &fit, note);
    }
    fitted
}

#[cfg(test)]
mod tests;

/// A pane's traces' range over the whole record, padded as its fit is.
#[cfg(test)]
fn pane_y_range(
    derived: &mut DerivedSeries,
    model: &StripModel,
    indices: &[usize],
) -> Option<(f64, f64)> {
    rspice_results_ui::waves::stack::pane_y_range(derived, model, indices, |count| {
        frame_work::note_samples(FrameSampleRead::TraceExtremes, count)
    })
}
