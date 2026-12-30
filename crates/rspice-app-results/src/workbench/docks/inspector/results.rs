//! The Results workspace's inspector, which also reads a trace selected in the
//! split beside Design: the active pane and its axes, the selected trace or
//! artifact, and the run it came from.

use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::panels::{Problem, panel_inset, section_block_gap, section_header};

use egui::{Align2, Color32, Pos2, Rect, Sense, Ui, Vec2};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::app_state::Model;
use crate::workbench::docks::RunDetailsDialogState;
use crate::workbench::documents::result_document::analysis_evidence_failure;
use crate::workbench::documents::result_document::manifest::active_manifest;
use crate::workbench::documents::result_document::operational_state::RunMark;
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads};
use rspice_results_ui::session::{AxisRangeDraft, PaneAxis};

use super::super::super::design_system::{
    WorkbenchIcon, property_row, property_row_input_action, property_row_problem,
};
use super::{result_authority, run_details};
use rspice_results::number_format::fmt_column_reading;
use rspice_results::number_format::typed::FieldUnit;
use rspice_schematic_editor::view::cross_probe::probed_device;

pub(in crate::workbench) fn results(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_details: &mut Option<Box<RunDetailsDialogState>>,
) {
    // One label column down the whole inspector, as wide as its labels: the
    // values start at one x, and a field holding an axis range keeps the
    // readout's digits in the room the labels leave.
    rspice_ui_kit::panels::fitted_label_column(ui, "rspice.inspector.results", |ui| {
        results_rows(ui, state, run_details);
    });
}

fn results_rows(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_details: &mut Option<Box<RunDetailsDialogState>>,
) {
    let selected_trace = state
        .results
        .valid_selected_trace(&state.model.simulation)
        .cloned();
    let selected_artifact = state
        .results
        .session
        .selected_result_artifact
        .clone()
        .filter(|key| key.resolve(&state.model.simulation.retained.runs).is_some());

    // What is being read comes before where it came from: a reader adjusting
    // a pane needs its axes and bindings first, and the dataset provenance
    // below is unchanged by any of that.
    active_result_pane(ui, state, selected_trace.as_ref());
    if let Some(selected) = selected_trace.as_ref() {
        selected_result_trace(ui, state, selected);
    } else if let Some(selected) = selected_artifact.as_ref() {
        selected_result_artifact(ui, state.results_reads(), selected);
    }

    // The workspace's memoized projection: taking it fresh re-digested the run.
    let manifest = active_manifest(state);
    let mark =
        crate::workbench::docks::navigator::results::shown_run_reads_as(state.results_reads())
            .map(|reads_as| RunMark::shown(state, reads_as))
            .map(|mark| match state.model.simulation.active_run() {
                Some(run) => mark.in_run_details_words(run),
                None => mark,
            });
    let (details, asked) = match state.model.simulation.active_run().zip(manifest.as_deref()) {
        Some((run, manifest)) => result_authority::result_run(
            ui,
            run,
            &manifest.model,
            &state.model.workspace.content.configuration_sets,
            mark.as_ref(),
        ),
        None => {
            muted_inspector_copy(ui, "No run selected.");
            (None, Default::default())
        }
    };
    if let Some(mark) = &mark {
        mark.apply(state, &asked);
    }
    if let Some(run_id) = details {
        run_details::open(run_details, &state.model.simulation, run_id);
    }
    saved_outputs(ui, state);

    // The active viewer owns its engineering readout (measurements, margins,
    // harmonics, eye metrics, distribution statistics, and so on). It follows
    // the trace and pane controls, matching the upgraded mockup's hierarchy
    // without creating a second result-data owner here.
    crate::workbench::documents::result_document::right_panel(ui, state);

    let Some(run) = state.model.simulation.active_run() else {
        return;
    };
    if let Some(index) = state.model.simulation.view.active_analysis_idx
        && let Some(analysis) = run.analyses.get(index)
    {
        result_authority::result_convergence(ui, analysis);
        result_authority::result_dc_sweep(ui, analysis);
    }
}

/// Which of the run's points `analysis` was solved at, as the plot's legend
/// names it; none for one the run solved once.
fn solved_point(
    run: &crate::state::SimulationRun,
    analysis: &crate::state::AnalysisResult,
) -> Option<String> {
    if let Some(member) = analysis.family_member() {
        return Some(member.label());
    }
    let provenance = analysis.provenance()?;
    let point = provenance.pvt_point()?;
    let authored = provenance.authored_source_instance_id();
    let solved_again = run.analyses.iter().any(|other| {
        other.id != analysis.id
            && other
                .provenance()
                .is_some_and(|other| other.authored_source_instance_id() == authored)
    });
    solved_again.then(|| {
        if point.is_nominal() {
            rspice_results::sweep_table::NOMINAL_POINT.to_owned()
        } else {
            point.label()
        }
    })
}

/// The active analysis's saved outputs, under the run that holds them, and the
/// materialization the reader asked for from them. A deferred output's
/// samples are evaluated from the run's retained data on request; the log
/// says what came of it.
fn saved_outputs(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let Some(run) = state.model.simulation.active_run() else {
        return;
    };
    let Some(analysis) = state.model.simulation.active_analysis() else {
        return;
    };
    let (run_id, analysis_id) = (run.run_id, analysis.id);
    let point = solved_point(run, analysis);
    let Some(receipt_index) = result_authority::saved_outputs(
        ui,
        &analysis.saved_output_receipts,
        analysis.checks.cut_short.as_ref(),
        point.as_deref(),
    ) else {
        return;
    };
    match state.model.simulation.materialize_deferred_saved_output(
        run_id,
        analysis_id,
        receipt_index,
    ) {
        Ok(()) => {
            state
                .analysis
                .synchronize_specialized_viewer_cache_authority(state.model);
            state.record(
                crate::diagnostics::LogSeverity::Info,
                crate::diagnostics::LogSource::Studio,
                "Materialized the deferred saved output from the retained run data.",
            );
        }
        Err(error) => {
            state.record(
                crate::diagnostics::LogSeverity::Error,
                crate::diagnostics::LogSource::Studio,
                format!("Saved output could not be materialized: {error}"),
            );
        }
    }
}

fn selected_result_artifact(
    ui: &mut Ui,
    state: ResultsReads<'_>,
    selected: &rspice_results::result_presentation::ResultArtifactPresentationKey,
) {
    let Some((run_index, _, analysis)) = selected.resolve(&state.model.simulation.retained.runs)
    else {
        return;
    };
    let run = &state.model.simulation.retained.runs[run_index];
    // Memoized per dataset generation: the validator walks every retained
    // sample. Intact data is the normal state and says nothing.
    let corrupted = analysis_evidence_failure(state, run.dataset_id, analysis);
    let analysis_label = analysis.label.clone();

    section_header(ui, "Selected result", None);
    property_row(ui, "Name", selected.canonical_name());
    property_row(ui, "Analysis", &analysis_label);
    if let Some(error) = corrupted {
        property_row_problem(ui, "Data", &error.to_string(), Some(Problem::Failure));
    }
}

fn selected_result_trace(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    selected: &rspice_results_ui::selection::SelectedResultTrace,
) {
    let Some(run) = state.model.simulation.active_run() else {
        return;
    };
    let Some((analysis_index, waveform_index, analysis, waveform)) = selected.resolve(run) else {
        return;
    };

    let waveform_name = waveform.name.clone();
    let waveform_color = waveform.color.clone();
    let waveform_visible = crate::workbench::documents::result_document::waveform_plotted(
        state.model,
        state.results,
        &rspice_results::result_presentation::SourceWaveformPresentationKey::new(
            selected.analysis_key(),
            waveform.name.clone(),
        ),
        &waveform.name,
        waveform.visible,
    );
    // Computed once per trace and data version; a stored trace is read off
    // the frame, and its rows wait for it.
    let statistics =
        crate::workbench::documents::result_document::trace_statistics::trace_statistics(
            state.results_reads(),
            selected.analysis_key(),
            waveform_index,
            waveform,
            ui.ctx(),
        );
    // The statistics are measurements of the trace, read in the trace's own
    // unit to the reader's significant digits: the measurement rows below
    // them read to those, and one panel holds one precision.
    let unit = crate::workbench::documents::result_document::browser_signal_unit(
        &waveform.name,
        analysis.display_unit(waveform).as_deref(),
        crate::workbench::documents::result_document::analysis_default_unit(analysis.analysis_type),
    )
    .to_owned();
    let digits = usize::from(
        state
            .results_reads()
            .presentation_policy()
            .displayed_significant_digits()
            .get(),
    );
    let measured = |value: f64| fmt_column_reading(value, &unit, digits);

    section_header(ui, "Selected trace", None);
    property_row(ui, "Name", &waveform_name);
    match statistics {
        Some(statistics) => {
            // Samples the solver could not give a finite value are a problem
            // with the trace; a complete trace says nothing about its sample
            // count.
            if statistics.finite < statistics.samples {
                property_row_problem(
                    ui,
                    "Finite samples",
                    &format!("{} of {}", statistics.finite, statistics.samples),
                    Some(Problem::Warning),
                );
            }
            if let Some((minimum, maximum)) = statistics.extremes {
                property_row(ui, "Minimum", &measured(minimum));
                property_row(ui, "Maximum", &measured(maximum));
                // The average over X, as `avg()` takes it: a mean of the
                // samples leans toward wherever the solver stepped finely.
                let average = match &statistics.average {
                    Ok(average) => measured(*average),
                    Err(reason) => reason.clone(),
                };
                property_row(ui, "Average", &average);
                property_row(ui, "Peak-to-peak", &measured(maximum - minimum));
            }
        }
        None => {
            for label in ["Minimum", "Maximum", "Average", "Peak-to-peak"] {
                property_row(ui, label, "Computing\u{2026}");
            }
        }
    }

    // The swatch is the curve's colour as the strip drew it, through the one
    // lookup the browser's rows read theirs by: the strip gives curves their
    // palette places in the order they were plotted, not by column.
    let t = Tokens::get(ui.ctx());
    let mut color =
        crate::workbench::documents::result_document::browser_plot::plotted_signal_color(
            crate::workbench::documents::result_document::browser_plot::last_strip_models(state),
            &t.color.traces,
            selected.analysis_key(),
            waveform_index,
            &waveform_color,
        );
    // A strip no view keeps draws each trace as the run gives it: the
    // colour, the name and the style rows grey, each saying so on hover.
    let refusal = |state: &ResultsParts<'_>, kept| {
        crate::workbench::documents::result_document::trace_look_refusal(
            state.results_reads(),
            selected.analysis_key(),
            selected.source_name(),
            kept,
        )
    };
    let colour_refusal = refusal(
        state,
        crate::workbench::documents::result_document::TraceKept::Colour,
    );
    if refused_rows(ui, colour_refusal.as_deref(), |ui| {
        trace_colour_row(ui, &mut color)
    }) {
        let chosen = crate::results::visualization_document::TraceColor::from_rgb(
            color.r(),
            color.g(),
            color.b(),
        );
        if let Err(error) = crate::workbench::documents::result_document::set_trace_color(
            state,
            selected.analysis_key(),
            selected.source_name(),
            Some(chosen),
        ) {
            state.report_failure_with_cause(
                "Trace colour not changed",
                crate::workbench::documents::result_document::TRACE_LOOK_NOT_KEPT,
                &error,
            );
        }
    }
    trace_style_rows(ui, state, selected, &waveform_name);

    section_block_gap(ui);
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(if waveform_visible {
                "Hide trace"
            } else {
                "Show trace"
            })
            .clicked()
        {
            crate::workbench::documents::result_document::toggle_visibility(
                state,
                analysis_index,
                waveform_index,
            );
        }

        if is_schematic_cross_probe_candidate(selected.source_name()) {
            let signal = selected.source_name().to_owned();
            let device = probed_device(&signal).is_some();
            let unavailable = schematic_cross_probe_unavailability(state.model, selected, &signal);
            let mut response = ui.add_enabled(
                unavailable.is_none(),
                egui::Button::new(if device {
                    "Cross-probe part"
                } else {
                    "Cross-probe net"
                }),
            );
            if let Some(reason) = unavailable {
                response = response.on_disabled_hover_text(reason);
            }
            if response.clicked()
                && let Err(message) = cross_probe_trace_to_design(state, &signal)
            {
                state.prompt_warning(message);
            }
        }
    });
}

fn active_result_pane(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    selected: Option<&rspice_results_ui::selection::SelectedResultTrace>,
) {
    let viewer = state.results.session.viewer;
    // A pure evidence table — OP, specs, samples, events, the manifest — has
    // no drawn pane at all. Reporting one would have the inspector state a
    // view, a fit and a limit mask for a sheet that has none of them.
    if !crate::workbench::documents::result_document::viewer_draws_a_pane(viewer) {
        return;
    }
    let Some(run) = state.model.simulation.active_run() else {
        return;
    };
    let analysis_index = selected
        .and_then(|trace| {
            trace
                .resolve(run)
                .map(|(analysis_index, _, _, _)| analysis_index)
        })
        .or(state.model.simulation.view.active_analysis_idx)
        .unwrap_or(0);
    let Some(analysis) = run.analyses.get(analysis_index) else {
        return;
    };
    let pane_label = analysis.label.clone();
    let analysis_type = analysis.analysis_type;
    // The unit names the pane in a unit-scoped stack; the viewer name is
    // already on the sheet tab above, so a pane with no unit carries no tag.
    let tokens = Tokens::get(ui.ctx());
    let facts = crate::workbench::documents::result_document::active_pane_facts(&tokens, state);
    // A unit-scoped pane names its unit on a row of its own: on the
    // section's head, a lone "V" or "A" read as a stray letter, not a unit.
    section_header(
        ui,
        "Active pane",
        facts
            .unit
            .is_none()
            .then(|| viewer.subject_tag(Some(analysis_type))),
    );
    // The pane names the analysis it draws, which on a sheet outside the
    // waveform stack is not the one the run's analysis selector points at,
    // and, on a document page of several panes, where it sits. A family's
    // pane is named by its span and count, longer than the column: it wraps
    // onto a second line rather than losing its end.
    let analysis = facts.analysis.as_deref().unwrap_or(&pane_label);
    // A strip drawn against a signal is named, after its analysis, by its
    // curves and what they are drawn against.
    let analysis = facts.xy.as_ref().map_or_else(
        || analysis.to_owned(),
        |xy| format!("{analysis} \u{b7} {}", xy.name),
    );
    let pane =
        crate::workbench::documents::result_document::persistent_document::active_pane_place(state)
            .map_or_else(
                || analysis.clone(),
                |place| format!("{place} \u{b7} {analysis}"),
            );
    super::super::super::design_system::property_row_whole(ui, "Pane", &pane);
    if let Some(unit) = facts.unit.as_deref() {
        property_row(ui, "Unit", unit);
    }
    match &facts.xy {
        // Its X axis is its own and can read in decades apart from its Y,
        // so each scale is named; it draws no specification limit.
        Some(xy) => {
            property_row(ui, "X scale", xy.x_scale);
            if let Some(scale) = facts.scale {
                property_row(ui, "Y scale", scale);
            }
        }
        None => {
            if let Some(scale) = facts.scale {
                property_row(ui, "Scale", scale);
            }
            property_row(ui, "Limit mask", facts.limit_mask);
        }
    }
    // A polar chart has no X or Y interval: its one ruled axis is the
    // radius, which the sheet bar's radius mode sets. The network matrix
    // draws one in its polar window, and the matrix itself has no interval.
    let polar = match viewer {
        rspice_results::result_presentation::ResultViewer::Polar => Some(true),
        rspice_results::result_presentation::ResultViewer::NetworkMatrix => {
            Some(state.results.network_polar_open())
        }
        _ => None,
    };
    if let Some(drawn) = polar {
        if drawn
            && let Some(radius) = state
                .model
                .simulation
                .active_analysis()
                .and_then(|analysis| {
                    rspice_results_ui::polar::radius_summary(analysis, &state.results.session.polar)
                })
        {
            property_row(ui, "Radius", &radius);
        }
        return;
    }
    // Explicit limits, each with its own fit. Comparing two runs on identical
    // axes, or holding a decade while a parameter sweeps, cannot be done by
    // dragging; the fields show the viewport, so no row restates it.
    // A distribution's abscissa is its measurements, a slot each: there is
    // no interval to set on it, so only its ordinate takes one.
    if viewer != rspice_results::result_presentation::ResultViewer::BoxViolin {
        axis_limit_row(ui, state, &facts, PaneAxis::X, "X range");
    }
    axis_limit_row(ui, state, &facts, PaneAxis::Y, "Y range");
}

/// An explicit interval for one axis of the active pane, or automatic fit.
///
/// The plot's own gestures can only ever say "a bit more than that". Holding
/// a decade while a parameter sweeps, or putting two runs on identical axes
/// so their curves can be compared at all, needs the numbers themselves.
fn axis_limit_row(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    facts: &crate::workbench::documents::result_document::ActivePaneFacts,
    axis: PaneAxis,
    label: &str,
) {
    use crate::workbench::documents::result_document::axis_range::{
        format_axis_range, parse_axis_range, shorter_axis_ranges,
    };
    use crate::workbench::documents::result_document::{
        active_axis_is_pinned, active_axis_range, set_active_axis_range,
    };

    let viewer = state.results.session.viewer;
    let pinned = active_axis_is_pinned(state.results_reads(), axis);
    // The unit the field writes after its numbers, and strips before reading
    // them back: the one the axis reads in, `100 Hz … 100 MHz`,
    // `−154 … −35.2 dBc/Hz`. The active pane says it on the waveform stack,
    // and on any other sheet the plot that was drawn.
    let field = if crate::workbench::documents::result_document::viewer_uses_wave_stack(viewer) {
        let quantities = state.model.preferences.quantity_presentation_policy();
        match axis {
            PaneAxis::X => (facts.x_unit.as_deref()).map(|unit| FieldUnit::shown(unit, quantities)),
            PaneAxis::Y => {
                (facts.unit.as_deref()).map(|unit| FieldUnit::shown_level(unit, quantities))
            }
        }
    } else {
        let drawn = state.results.session.drawn_units.get(&viewer);
        drawn.map(|(x, y)| match axis {
            PaneAxis::X => x.clone(),
            PaneAxis::Y => y.clone(),
        })
    }
    .unwrap_or_else(|| FieldUnit::new(""));
    let unit = field.symbol();
    let current = active_axis_range(state.results_reads(), facts, axis)
        .map(|(low, high)| (field.of_stored(low), field.of_stored(high)));
    let committed = current
        .map(|range| format_axis_range(range, unit))
        .unwrap_or_default();
    let key = (viewer, axis);
    let draft = state.results.session.axis_range_drafts.get(&key);
    let invalid = draft.is_some_and(|draft| {
        !draft.text.trim().is_empty() && parse_axis_range(&draft.text, &field).is_err()
    });
    let mut text = draft.map_or_else(|| committed.clone(), |draft| draft.text.clone());
    // A field too narrow for the interval shows it to fewer digits at rest,
    // never cut through its own ellipsis; a draft shows as typed.
    let shorter = current
        .filter(|_| text == committed)
        .map(|range| shorter_axis_ranges(range, unit))
        .unwrap_or_default();
    let (edit, reset) = property_row_input_action(
        ui,
        label,
        &mut text,
        invalid,
        crate::workbench::design_system::PropertyRowAction {
            icon: WorkbenchIcon::ZoomFit,
            label: "Fit this axis to the retained data",
            enabled: pinned,
            disabled_reason: Some("This axis is already fitting its data."),
        },
        &shorter,
    );

    let drafts = &mut state.results.session.axis_range_drafts;
    if edit.changed() {
        let (text, over) = (text.clone(), committed.clone());
        drafts.insert(key, AxisRangeDraft { text, over });
    }
    // Commit on Enter or on leaving the field, never per keystroke: "1.2" is
    // a legal prefix of "1.2m" and three orders of magnitude away from it.
    if edit.has_focus() {
        if let Some(draft) = drafts.get_mut(&key) {
            draft.over.clone_from(&committed);
        }
    } else if let Some(draft) = drafts.get(&key) {
        let escaped = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape));
        // The field shows the interval to six significant digits. Read back
        // unedited, that would pin an autofitting axis, or nudge a pinned
        // one, by the rounding alone.
        let dropped = escaped || text.trim() == committed.trim() || draft.over != committed;
        let typed = if text.trim().is_empty() {
            Ok(None)
        } else {
            parse_axis_range(&text, &field).map(Some)
        };
        match typed {
            Err(reason) if !dropped => {
                crate::workbench::design_system::field_refusal(ui, Some(&reason));
            }
            typed => {
                drafts.remove(&key);
                if let Ok(range) = typed
                    && !dropped
                {
                    set_active_axis_range(&Tokens::get(ui.ctx()), state, axis, range);
                }
            }
        }
    }
    if reset.clicked() {
        let tokens = Tokens::get(ui.ctx());
        set_active_axis_range(&tokens, state, axis, None);
        state.results.session.axis_range_drafts.remove(&key);
    }
}

/// The trace's colour as one more property row: its name in the label column,
/// and in the value column the swatch that opens the picker beside the hex
/// value it holds. Returns whether the reader picked a different colour.
/// The selected trace's name and style rows. The style is the view's, and
/// one edit styles every trace Ctrl-clicked beside the selected one with
/// it; the name is the selected trace's own.
fn trace_style_rows(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    selected: &rspice_results_ui::selection::SelectedResultTrace,
    signal: &str,
) {
    use super::super::super::design_system::{property_row_combo, property_row_input_with_hint};
    use crate::results::visualization_document::{
        TraceDash, TraceDraw, TraceStyle, TraceSymbol, TraceWidth,
    };
    let analysis = selected.analysis_key();
    let together: Vec<String> = std::iter::once(signal.to_owned())
        .chain(
            state
                .results
                .session
                .also_selected_traces
                .iter()
                .filter(|held| held.analysis_key() == analysis && held.source_name() != signal)
                .map(|held| held.source_name().to_owned()),
        )
        .collect();
    let key =
        rspice_results::result_presentation::SourceWaveformPresentationKey::new(analysis, signal);
    let look = state
        .results
        .session
        .waveform_looks
        .get(&key)
        .cloned()
        .unwrap_or_default();

    use crate::workbench::documents::result_document::{TraceKept, trace_look_refusal};
    let refusal = |state: &ResultsParts<'_>, kept| {
        trace_look_refusal(state.results_reads(), analysis, signal, kept)
    };

    // The name is typed into a draft the field keeps until Enter or a click
    // away, so the view is renamed once, not on every key. A name the view
    // could not take stays in the field, marked, with why under it.
    let draft_id = egui::Id::new(("rspice.inspector.trace-name", analysis, signal));
    let failed_id = draft_id.with("failed");
    let mut draft = ui
        .data(|data| data.get_temp::<String>(draft_id))
        .unwrap_or_else(|| look.name.clone().unwrap_or_default());
    let failed = ui.data(|data| data.get_temp::<String>(failed_id));
    let name_refusal = refusal(state, TraceKept::Name);
    let field = refused_rows(ui, name_refusal.as_deref(), |ui| {
        property_row_input_with_hint(ui, "Shown as", &mut draft, signal, failed.is_some())
    });
    if field.changed() {
        ui.data_mut(|data| data.remove::<String>(failed_id));
    }
    if field.lost_focus() {
        // Escape puts back the name the view has.
        if ui.input(|input| input.key_pressed(egui::Key::Escape))
            || draft.trim() == look.name.as_deref().unwrap_or_default()
        {
            ui.data_mut(|data| {
                data.remove::<String>(draft_id);
                data.remove::<String>(failed_id);
            });
        } else {
            match crate::workbench::documents::result_document::rename_trace(
                state, analysis, signal, &draft,
            ) {
                Ok(()) => ui.data_mut(|data| {
                    data.remove::<String>(draft_id);
                    data.remove::<String>(failed_id);
                }),
                Err(error) => ui.data_mut(|data| {
                    data.insert_temp(draft_id, draft);
                    data.insert_temp(failed_id, error);
                }),
            }
        }
    } else if field.has_focus() {
        ui.data_mut(|data| data.insert_temp(draft_id, draft));
    }
    super::super::super::design_system::field_refusal(
        ui,
        ui.data(|data| data.get_temp::<String>(failed_id))
            .as_deref(),
    );
    let style_refusal = refusal(state, TraceKept::Style);
    let style_refusal = style_refusal.as_deref();

    if together.len() > 1 {
        property_row(ui, "Styled together", &format!("{} traces", together.len()));
    }
    let automatic = ("automatic".to_owned(), "Automatic".to_owned());
    let options = |labels: &[&'static str]| -> Vec<(String, String)> {
        std::iter::once(automatic.clone())
            .chain(
                labels
                    .iter()
                    .map(|label| ((*label).to_owned(), (*label).to_owned())),
            )
            .collect()
    };
    let pick = |selected: &str, labels: &[&'static str]| {
        labels.iter().position(|label| *label == selected)
    };
    let mut style = look.style;
    let mut changed = false;

    let widths = TraceWidth::ALL.map(TraceWidth::label);
    let mut width = style
        .width
        .map_or("automatic", TraceWidth::label)
        .to_owned();
    if refused_rows(ui, style_refusal, |ui| {
        property_row_combo(
            ui,
            "Width",
            ("trace-width", signal),
            &mut width,
            &options(&widths),
            true,
        )
    }) {
        style.width = pick(&width, &widths).map(|at| TraceWidth::ALL[at]);
        changed = true;
    }
    let dashes = TraceDash::ALL.map(TraceDash::label);
    let mut dash = style.dash.map_or("automatic", TraceDash::label).to_owned();
    if refused_rows(ui, style_refusal, |ui| {
        property_row_combo(
            ui,
            "Dash",
            ("trace-dash", signal),
            &mut dash,
            &options(&dashes),
            true,
        )
    }) {
        style.dash = pick(&dash, &dashes).map(|at| TraceDash::ALL[at]);
        changed = true;
    }
    let symbols = TraceSymbol::ALL.map(TraceSymbol::label);
    let mut symbol = style
        .symbol
        .map_or("automatic", TraceSymbol::label)
        .to_owned();
    if refused_rows(ui, style_refusal, |ui| {
        property_row_combo(
            ui,
            "Symbols",
            ("trace-symbol", signal),
            &mut symbol,
            &options(&symbols),
            true,
        )
    }) {
        style.symbol = pick(&symbol, &symbols).map(|at| TraceSymbol::ALL[at]);
        changed = true;
    }
    let draws = TraceDraw::ALL.map(TraceDraw::label);
    let mut draw = style.draw.label().to_owned();
    let draw_options: Vec<(String, String)> = draws
        .iter()
        .map(|label| ((*label).to_owned(), (*label).to_owned()))
        .collect();
    if refused_rows(ui, style_refusal, |ui| {
        property_row_combo(
            ui,
            "Draw as",
            ("trace-draw", signal),
            &mut draw,
            &draw_options,
            true,
        )
    }) {
        style.draw = pick(&draw, &draws).map_or(TraceDraw::Line, |at| TraceDraw::ALL[at]);
        changed = true;
    }
    if changed && style != look.style {
        // Each trace styled together takes the part changed, and keeps the
        // parts it has of its own.
        for signal in &together {
            let own: TraceStyle = state
                .results
                .session
                .waveform_looks
                .get(
                    &rspice_results::result_presentation::SourceWaveformPresentationKey::new(
                        analysis,
                        signal.clone(),
                    ),
                )
                .map(|look| look.style)
                .unwrap_or_default();
            if let Err(error) = crate::workbench::documents::result_document::set_trace_style(
                state,
                analysis,
                signal,
                own.with_changes(look.style, style),
            ) {
                state.report_failure_with_cause(
                    "Trace style not changed",
                    crate::workbench::documents::result_document::TRACE_LOOK_NOT_KEPT,
                    &error,
                );
            }
        }
    }
}

/// The rows `rows` draws, greyed with `reason` said on hover when there is
/// one: a change they would make is not kept.
fn refused_rows<R>(ui: &mut Ui, reason: Option<&str>, rows: impl FnOnce(&mut Ui) -> R) -> R {
    let shown = ui.add_enabled_ui(reason.is_none(), rows);
    if let Some(reason) = reason {
        let _ = shown.response.on_disabled_hover_text(reason);
    }
    shown.inner
}

fn trace_colour_row(ui: &mut Ui, color: &mut Color32) -> bool {
    use super::super::super::design_system::{property_row_control_columns, property_row_height};
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width().max(1.0);
    let trailing = panel_inset(ui);
    let (label_left, value_left) = property_row_control_columns(ui, width);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, property_row_height(ui)), Sense::hover());
    let label_font = theme::sans(tokens::FS_0, FontWeight::Regular);
    ui.painter().text(
        Pos2::new(rect.left() + label_left, rect.center().y),
        Align2::LEFT_CENTER,
        "Color",
        label_font,
        t.color.text_dim,
    );
    let value_rect = Rect::from_min_max(
        Pos2::new(rect.left() + value_left, rect.top()),
        Pos2::new(rect.right() - trailing, rect.bottom()),
    );
    // The swatch is the row's field: as tall as a field in any other row, a
    // pixel in from the row's top and bottom, not a free-standing control
    // that would stand out of the row.
    let field = value_rect.shrink2(Vec2::new(0.0, 1.0));
    let swatch = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(field)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().interact_size.y = field.height();
                egui::color_picker::color_edit_button_srgba(
                    ui,
                    color,
                    egui::color_picker::Alpha::Opaque,
                )
            },
        )
        .inner;
    // Placing the swatch left the cursor under it; the row ends at its own
    // bottom.
    let _ = ui.advance_cursor_after_rect(rect);
    let hex = format!("#{:02X}{:02X}{:02X}", color.r(), color.g(), color.b());
    ui.painter().with_clip_rect(value_rect).text(
        Pos2::new(swatch.rect.right() + 8.0, rect.center().y),
        Align2::LEFT_CENTER,
        &hex,
        theme::mono(tokens::FS_0, FontWeight::Regular),
        t.color.text,
    );
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label("Color");
        node.set_value(hex.as_str());
    });
    swatch.changed()
}

fn is_schematic_cross_probe_candidate(signal: &str) -> bool {
    (signal.starts_with("V(") && signal.ends_with(')')) || probed_device(signal).is_some()
}

fn schematic_cross_probe_unavailability(
    model: &Model,
    selected: &rspice_results_ui::selection::SelectedResultTrace,
    signal: &str,
) -> Option<String> {
    let device = probed_device(signal).is_some();
    let net = rspice_schematic_editor::view::cross_probe::wrapped_signal_name(signal, 'V');
    if net.is_none() && !device {
        return Some(
            rspice_schematic_editor::view::cross_probe::LocateSignalError::NotANet.message(signal),
        );
    }
    if model.signal_read_elsewhere(signal).is_none() && !model.result_mapping_is_current() {
        return Some(
            "The schematic changed since this result was produced; run again to cross-probe it."
                .to_owned(),
        );
    }
    let Some(run) = model.simulation.active_run() else {
        return Some("The selected result dataset is no longer retained.".to_owned());
    };
    if run.dataset_id != selected.dataset_id() || selected.resolve(run).is_none() {
        return Some("The selected trace does not belong to the open run.".to_owned());
    }
    let Some(receipt) = run.prepared_receipt() else {
        return Some(
            "This result does not record which project revision produced it, so it cannot be cross-probed."
                .to_owned(),
        );
    };
    if receipt.project_revision() != model.workspace.content.project.revision() {
        return Some(
            "The selected result was produced from a different project revision; run again before cross-probing it."
                .to_owned(),
        );
    }
    // A trace read in another occurrence takes the canvas there, when the
    // run drew it: its scope is spelled by written instance names, `xamp`
    // for a cell drawn `amp`, and named to the reader as the run drew it.
    if let Some(scope) = model.signal_read_elsewhere(signal) {
        let drawn = receipt
            .hierarchy_map()
            .iter()
            .filter_map(|row| crate::state::InstancePath::parse(row.occurrence()).ok())
            .collect::<Vec<_>>();
        return (!scope.is_root() && scope.resolve_drawn(&drawn).is_none())
            .then(|| format!("{signal} is read inside {scope}, which this run did not draw."));
    }
    let Some(net) = net else {
        // A current names its part; the part's own rules say whether this
        // drawing, at this occurrence, has it.
        return model
            .locate_signal_device(signal)
            .err()
            .map(|error| error.message(signal));
    };
    let leaf = crate::state::ProbeTarget::parse(net)
        .map(|probe| probe.leaf)
        .unwrap_or_else(|_| net.to_owned());
    (!model.drawing_draws_net(&leaf))
        .then(|| format!("No sheet of this drawing has a conductor named {leaf}."))
}

/// Resolve against the current schematic map before navigation. A stale or
/// derived signal therefore leaves the engineer in Results with an exact
/// explanation. On success, the Design surface opens once the inspector
/// returns, at the occurrence that reads the trace; a remembered split
/// remains active and projects Design + the same canonical Results document.
pub fn cross_probe_trace_to_design(
    state: &mut ResultsParts<'_>,
    signal: &str,
) -> Result<(), String> {
    let selected = state
        .results
        .valid_selected_trace(&state.model.simulation)
        .ok_or_else(|| "No result trace is selected.".to_owned())?;
    if let Some(reason) = schematic_cross_probe_unavailability(state.model, selected, signal) {
        return Err(reason);
    }
    crate::workbench::commands::schematic_cross_probe::show_signal_on_schematic(state, signal)
}

#[cfg(test)]
pub(crate) mod tests;
