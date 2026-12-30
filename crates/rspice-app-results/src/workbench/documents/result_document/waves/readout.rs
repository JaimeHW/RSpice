//! Source/cache selection and transactional actions for the waveform readout.
use super::*;
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads};
use crate::workbench::framework::requests::SaveCursorTable;
use rspice_results_ui::session::ResultViewerState;
use rspice_results_ui::waves::cursor_section;
use rspice_results_ui::waves::dock::{self, MarkerActions, ReadoutInput};
#[cfg(test)]
pub(super) use rspice_results_ui::waves::readout::{
    MAX_READOUT_BRANCHES, READOUT_ABSENT, ReadoutRow, measurement_values, readout_branch_note,
    readout_rows, trace_interval_statistics,
};

pub(super) fn on_screen_strips(state: ResultsReads<'_>) -> Vec<AnalysisPresentationKey> {
    let Some(run) = state.model.simulation.active_run() else {
        return Vec::new();
    };
    let results = &state.results;
    let present = |key: AnalysisPresentationKey| key.resolve(run).is_some();
    match results.session.maximized_strip {
        Some(max_key) if present(max_key) => vec![max_key],
        _ => run
            .analyses
            .iter()
            .map(|analysis| AnalysisPresentationKey::new(run.dataset_id, analysis))
            .filter(|key| !results.session.hidden_strips.contains(key))
            .collect(),
    }
}

pub(super) fn with_readout<R>(
    state: &mut ResultsParts<'_>,
    tokens: &Tokens,
    need_models: bool,
    render: impl FnOnce(&mut ResultViewerState, ReadoutInput<'_>) -> R,
) -> R {
    let presentation = state.results_reads().presentation_policy();
    let quantity_policy = state.model.preferences.quantity_presentation_policy();
    let mut models_generation = state.results.models.generation();
    let models = if need_models {
        let models = cached_models(
            &state.model.simulation,
            state.results,
            presentation.complex_number_display(),
            tokens,
        );
        // The generation of the models just asked for, which may be a build
        // of this frame's.
        models_generation = state.results.models.generation();
        let (models, rows) = with_expression_rows(state, models, tokens);
        // A strip that reads its expressions is another strip whenever one
        // of them is evaluated anew.
        if rows != 0 {
            models_generation = rspice_results_ui::waves::stable_hash(&(models_generation, rows));
        }
        models
    } else {
        std::sync::Arc::default()
    };
    let strips = on_screen_strips(state.results_reads());
    let unkept: Vec<_> = models
        .iter()
        .map(|model| model.analysis_key)
        .filter(|analysis| state.results.session.pane_for(*analysis).is_none())
        .collect();
    // Design notation changes labels only; the rows' keys stay the result's.
    // It is read the first time a row is named, so a frame that names none
    // does not walk the drawings.
    let notations = std::cell::OnceCell::new();
    let (workspace, schematic) = (&state.model.workspace, &state.model.schematic);
    render(
        &mut state.results.session,
        ReadoutInput {
            models: &models,
            models_generation,
            on_screen_strips: &strips,
            unkept_strips: &unkept,
            presentation: presentation.readout(),
            quantity_policy,
            display_name: &|name| {
                notations
                    .get_or_init(|| bus_notations(workspace, schematic))
                    .display(name)
            },
        },
    )
}

/// The strips as the readout reads them: each with the expressions it
/// draws as rows after its signals, so the details panel reads an
/// expression at A, B and every marker, with its differences
/// and slope, as they read a signal. The strips are copied only when one
/// draws an expression. With them, the digest of the evaluations the rows
/// read, `0` when no strip draws one.
fn with_expression_rows(
    state: &mut ResultsParts<'_>,
    models: std::sync::Arc<Vec<StripModel>>,
    tokens: &Tokens,
) -> (std::sync::Arc<Vec<StripModel>>, u64) {
    let rows: Vec<Vec<StripTrace>> = models
        .iter()
        .map(|model| expression_rows(state, model, tokens))
        .collect();
    if rows.iter().all(Vec::is_empty) {
        return (models, 0);
    }
    let evaluations: Vec<u64> = rows
        .iter()
        .flatten()
        .map(|row| row.presentation_key)
        .collect();
    let digest = rspice_results_ui::waves::stable_hash(&evaluations).max(1);
    let models = std::sync::Arc::new(
        models
            .iter()
            .zip(rows)
            .map(|(model, rows)| {
                let mut model = model.clone();
                model.traces.extend(rows);
                model
            })
            .collect(),
    );
    (models, digest)
}

/// The expressions `model`'s strip draws, each as a row: named as its
/// legend names it, in the unit of the pane it is drawn on, and kept by
/// its text, which is what a measurement of it reads.
fn expression_rows(
    state: &mut ResultsParts<'_>,
    model: &StripModel,
    tokens: &Tokens,
) -> Vec<StripTrace> {
    let texts: Vec<String> = match state
        .results
        .session
        .analysis_exprs
        .get(&model.analysis_key)
    {
        Some(list) if !list.is_empty() => list.iter().map(|expr| expr.text.clone()).collect(),
        _ => return Vec::new(),
    };
    let run_id = model
        .traces
        .iter()
        .find(|trace| !trace.overlay)
        .map_or(0, |trace| trace.run_id);
    super::expressions::resolve_strip_exprs(state, model, tokens)
        .into_iter()
        .map(|expr| {
            // A unit no pane can state reads as a plain number; an
            // expression no pane routed reads its signals' unit.
            let unit = model
                .expression_panes
                .iter()
                .find(|pane| pane.slot == expr.slot)
                .map(|pane| {
                    if pane.unknown.is_some() {
                        String::new()
                    } else {
                        pane.unit.clone()
                    }
                });
            let text = texts
                .get(expr.slot)
                .cloned()
                .unwrap_or_else(|| expr.label.clone());
            StripTrace::of_expression(expr, text, unit, run_id)
        })
        .collect()
}

fn apply_marker_actions(state: &mut ResultsParts<'_>, actions: MarkerActions) {
    if let Some(moved) = actions.moved {
        super::super::move_marker(state, moved);
    }
    if let Some(selector) = actions.remove {
        super::super::remove_marker(state, selector);
    }
    if let Some(selector) = actions.edit {
        super::marker_dialog::open(state, selector);
    }
    if let Some((spot, from)) = actions.offset {
        add_offset_marker(state, spot, from);
    }
}

/// Add a marker 3 below `from`'s level on its trace, where `from` stands,
/// and open it for its amount to be typed.
pub(super) fn add_offset_marker(
    state: &mut ResultsParts<'_>,
    spot: rspice_results_ui::waves::cursor_table::MarkerSpot,
    from: super::super::MarkerSelector,
) -> Option<super::super::MarkerSelector> {
    let placement = super::super::MarkerPlacement {
        analysis: spot.analysis,
        anchor: spot.anchor,
        trace_name: spot.trace_name,
        x: spot.x,
        samples: &spot.samples,
    };
    let selector = super::super::place_marker(state, placement)?;
    let kind =
        super::super::MarkerKind::Offset(rspice_results::result_presentation::MarkerOffset {
            from: from.marker_id.get(),
            by: rspice_results::result_presentation::CrossingLevel(-3.0),
        });
    if let Err(error) = super::super::commit_marker_edit(state, selector, "", kind) {
        state.report_failure_with_cause(
            "Offset marker not made",
            "Results could not make the new marker an offset marker, so it stays a plain \
             marker.",
            &error,
        );
        return None;
    }
    super::marker_dialog::open(state, selector);
    Some(selector)
}

/// The details panel's Cursors section: what each trace of the active pane
/// reads at the cursors and markers, or how to place one.
pub(crate) fn cursors_section(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let requests = with_readout(state, &Tokens::get(ui.ctx()), true, |session, source| {
        cursor_section::show(ui, session, source)
    });
    answer_section(ui, state, requests);
}

/// The rows of the menu the box that reads the cursors has.
pub(super) fn cursor_menu(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let requests = with_readout(state, &Tokens::get(ui.ctx()), true, |session, source| {
        cursor_section::box_menu(ui, session, source)
    });
    answer_section(ui, state, requests);
}

/// Carry out what the reader asked of the Cursors section or of the box's
/// menu.
fn answer_section(
    ui: &Ui,
    state: &mut ResultsParts<'_>,
    requests: cursor_section::SectionRequests,
) {
    if let Some(text) = requests.copy {
        ui.ctx().copy_text(text);
        state.prompt("Copied the cursor values");
    }
    if let Some(contents) = requests.export {
        state.workbench.outbox.push(SaveCursorTable { contents });
    }
    if let Some(choice) = requests.add {
        add_from_section(state, choice);
        ui.ctx().request_repaint();
    }
    apply_marker_actions(state, requests.markers);
}

/// Write the cursor values `contents` to a file the reader names.
pub fn save_cursor_table_with_io(
    state: &mut ResultsParts<'_>,
    io: &(impl crate::workbench::workflows::export_workflow::ExportWorkflowIo + ?Sized),
    contents: &str,
) {
    crate::workbench::menu_bar::waveform_export::publish_result_text(
        state,
        io,
        "TSV",
        "tsv",
        "cursor-values.tsv",
        contents,
        "cursor values",
    );
}

/// Add what the section's Add list names at `choice`.
fn add_from_section(state: &mut ResultsParts<'_>, choice: usize) {
    if let Some((spot, vertical)) =
        with_readout(state, &Tokens::default(), true, |session, source| {
            add_reading(session, source, choice)
        })
    {
        add_marker(state, spot, vertical);
    }
}

/// Add what the section's Add list names at `choice`: a cursor pair or a
/// horizontal cursor at once, or where a marker goes, and whether it is a
/// vertical one, for the host to place.
fn add_reading(
    session: &mut ResultViewerState,
    source: ReadoutInput<'_>,
    choice: usize,
) -> Option<(rspice_results_ui::waves::cursor_table::MarkerSpot, bool)> {
    use rspice_results_ui::waves::cursor_table;
    match cursor_table::ADD_CHOICES.get(choice).copied()? {
        "Delta pair" => {
            cursor_table::add_delta_pair(session, source);
            None
        }
        "Horizontal cursor" => {
            cursor_table::add_horizontal(session, source);
            None
        }
        choice => cursor_table::marker_spot(session, source)
            .map(|spot| (spot, choice == "Vertical marker")),
    }
}

/// Add from the Cursors section, as picking `choice` in its Add list does.
#[cfg(test)]
pub(super) fn add_named(state: &mut ResultsParts<'_>, choice: &str) {
    let index = rspice_results_ui::waves::cursor_table::ADD_CHOICES
        .iter()
        .position(|name| *name == choice)
        .expect("an Add choice");
    add_from_section(state, index);
}

/// What every strip on the sheet reads at the cursors and markers.
#[cfg(test)]
pub(super) fn cursor_tables(
    state: &mut ResultsParts<'_>,
) -> Vec<rspice_results_ui::waves::cursor_table::CursorTable> {
    with_readout(state, &Tokens::default(), true, |session, source| {
        rspice_results_ui::waves::cursor_table::cursor_tables(
            session,
            source,
            &Tokens::default(),
            None,
        )
    })
}

/// What the section's table reads of the active pane.
#[cfg(test)]
pub(super) fn section_table(
    state: &mut ResultsParts<'_>,
) -> Option<rspice_results_ui::waves::cursor_table::CursorTable> {
    with_readout(state, &Tokens::default(), true, |session, source| {
        cursor_section::readings(session, source, &Tokens::default(), None)
    })
}

/// Place the marker Add asked for: a vertical marker as it is, a point
/// marker with its dialog open, as a click on the plot places one.
fn add_marker(
    state: &mut ResultsParts<'_>,
    spot: rspice_results_ui::waves::cursor_table::MarkerSpot,
    vertical: bool,
) {
    let placement = super::super::MarkerPlacement {
        analysis: spot.analysis,
        anchor: spot.anchor,
        trace_name: spot.trace_name,
        x: spot.x,
        samples: &spot.samples,
    };
    let Some(selector) = super::super::place_marker(state, placement) else {
        return;
    };
    if vertical {
        if let Err(error) = super::super::commit_marker_edit(
            state,
            selector,
            "",
            super::super::MarkerKind::Vertical,
        ) {
            state.report_failure_with_cause(
                "Marker not made vertical",
                super::super::MARKER_NOT_VERTICAL,
                &error,
            );
        }
    } else {
        super::marker_dialog::open(state, selector);
    }
}

pub(crate) fn inline_cursor_readout(
    state: &mut ResultsParts<'_>,
    tokens: &Tokens,
) -> Option<String> {
    // The box on the plot, drawn on the last frame, says it.
    if state.results.session.cursor_box.take_drawn()
        || !state.results.session.cursor_readout_active()
    {
        return None;
    }
    with_readout(state, tokens, true, dock::inline_cursor_readout)
}

/// The details pane over a waveform sheet: what its active pane reads at the
/// cursors, where the sheet has them, then what the cursors' span, or the
/// whole record, measures; a reading kept there becomes a measurement of
/// the view, over the same span.
pub fn right_panel(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let cursors = super::super::sheet_has_cursors(state.results.session.viewer);
    let (requests, kept) = with_readout(state, &Tokens::get(ui.ctx()), true, |session, source| {
        let requests = cursors.then(|| cursor_section::show(ui, session, source));
        (requests, dock::right_panel(ui, session, source))
    });
    if let Some(requests) = requests {
        answer_section(ui, state, requests);
    }
    let Some(kept) = kept else {
        return;
    };
    let window = if kept.between_cursors {
        rspice_results::visualization_document::MeasurementWindow::BetweenCursors
    } else {
        rspice_results::visualization_document::MeasurementWindow::WholeRecord
    };
    // Enter or a double click on a row of a strip no view keeps reaches
    // here though its Keep is greyed: a notice says why.
    if state.results.session.pane_for(kept.analysis).is_none() {
        state.prompt_warning(rspice_results_ui::waves::dock::UNKEPT_READING_REFUSAL);
        return;
    }
    match super::super::document_edit::measurement::keep(
        state,
        kept.analysis,
        kept.expression.clone(),
        window,
    ) {
        Ok(()) => state.prompt(format!(
            "Kept {} in the Measurements table",
            kept.expression
        )),
        Err(error) => state.report_failure_with_cause(
            "Measurement not kept",
            "Results could not keep the measurement in the Measurements table.",
            &error,
        ),
    }
}

#[cfg(test)]
pub(super) fn cursors_section_reads(state: &mut ResultsTestHost) -> bool {
    with_readout(
        &mut state.results_parts(),
        &Tokens::default(),
        true,
        |session, source| {
            cursor_section::readings(session, source, &Tokens::default(), None).is_some()
        },
    )
}

#[cfg(test)]
pub(super) fn readout_row_count(state: &mut ResultsTestHost) -> usize {
    let need_models = state.results.results.session.cursor_strip.is_some();
    with_readout(
        &mut state.results_parts(),
        &Tokens::default(),
        need_models,
        dock::readout_row_count,
    )
}
