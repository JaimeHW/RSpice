//! The data browser's Datasets tab: every retained run, with the analyses
//! of the one shown under it. Like the Signals tree, it draws only the rows
//! in view, so a long run history costs a frame what one screen of it does.

use egui::{ScrollArea, Ui};
use rspice_ui_kit::arranged::Noted as _;

use super::super::super::commands::result_navigation::open_run_log;
use super::super::super::design_system::WorkbenchIcon;
use super::results::{ResultRun, locate_results, result_dataset_row, run_mark, run_row_id};
use super::results_actions::select_result_analysis_by_key;
use super::results_families::{ResultMember, member_expanded};
use super::results_rows::{
    RESULT_BROWSER_RENDER_WINDOW_ROWS, family_row, member_row, result_browser_manifest_row,
    result_browser_row_height,
};
use crate::product::ResultDocumentId;
use crate::ui::tokens::Tokens;
use crate::workbench::chrome::document_bar::results::show_run;
use crate::workbench::docks::RunDetailsDialogState;
use crate::workbench::documents::result_document::ResultsParts;
use rspice_app_workbench::workbench::docks::navigator::muted;

/// Rows drawn past each edge of the view, so a row the keyboard steps to
/// is already there to take the focus.
const OVERSCAN_ROWS: usize = 2;

/// One row of the Datasets tab, by its place in the frame's lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DatasetRow {
    Run(usize),
    Analysis {
        run: usize,
        analysis: usize,
    },
    Family {
        run: usize,
        family: usize,
    },
    Member {
        run: usize,
        family: usize,
        member: usize,
        expanded: bool,
    },
}

/// The tab's rows: each run, with its analyses and its families under it
/// while it is the run shown, or under every run while a query filters them.
/// `open` says whether a member that several analyses were solved at is.
fn dataset_rows(
    runs: &[ResultRun],
    shown_run: Option<usize>,
    filtering: bool,
    open: impl Fn(&ResultRun, &ResultMember) -> bool,
) -> Vec<DatasetRow> {
    let mut rows = Vec::with_capacity(runs.len());
    for (at, run) in runs.iter().enumerate() {
        rows.push(DatasetRow::Run(at));
        if filtering || shown_run == Some(run.run_index) {
            let analyses = |analysis| DatasetRow::Analysis { run: at, analysis };
            rows.extend(run.outside().map(analyses));
            for (family, listed) in run.families.iter().enumerate() {
                rows.push(DatasetRow::Family { run: at, family });
                for (member, listed) in listed.members.iter().enumerate() {
                    if listed.name.is_some() {
                        let expanded = open(run, listed);
                        rows.push(DatasetRow::Member {
                            run: at,
                            family,
                            member,
                            expanded,
                        });
                        if !expanded {
                            continue;
                        }
                    }
                    rows.extend(listed.analyses.clone().map(analyses));
                }
            }
        }
    }
    rows
}

/// The rows from `start` to `end` that a view from `top` to `bottom`
/// shows, given each row's top and, last, the list's height.
fn rows_in_view(tops: &[f32], top: f32, bottom: f32) -> (usize, usize) {
    let rows = tops.len().saturating_sub(1);
    let first = tops.partition_point(|row| *row <= top).saturating_sub(1);
    let end = tops.partition_point(|row| *row < bottom).min(rows);
    (
        first.saturating_sub(OVERSCAN_ROWS).min(end),
        end.saturating_add(OVERSCAN_ROWS).min(rows),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the tab reads the frame's runs, the one shown and the document in front"
)]
pub(super) fn show_datasets(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_details: &mut Option<Box<RunDetailsDialogState>>,
    shown_document: Option<ResultDocumentId>,
    runs: &[ResultRun],
    active_run: Option<usize>,
    active_analysis: Option<usize>,
    filtering: bool,
) {
    super::results_runs::take_exported_trials(ui.ctx(), state);
    if runs.is_empty() {
        muted(
            ui,
            if state.model.simulation.retained.runs.is_empty() {
                "No results yet \u{2014} run a simulation"
            } else {
                "No dataset or analysis matches this filter."
            },
        );
    }
    // The run's rows read as shown only while Results shows the run: a saved
    // document's tab is in front, though its pane reads a run, until a row
    // picks the run and brings its tab forward.
    let shown_run = active_run.filter(|_| shown_document.is_none());
    let active_of = |run: &ResultRun| active_analysis.filter(|_| shown_run == Some(run.run_index));
    let rows = dataset_rows(runs, shown_run, filtering, |run, member| {
        let analyses = &run.analyses[member.analyses.clone()];
        let holds_active = analyses
            .iter()
            .any(|analysis| active_of(run) == Some(analysis.analysis_index));
        filtering || member_expanded(ui.ctx(), analyses[0].presentation_key, holds_active)
    });
    let t = Tokens::get(ui.ctx());
    let (row_height, run_height) = (result_browser_row_height(&t), t.metrics.row_h);
    let height = |row: &DatasetRow| match row {
        DatasetRow::Run(_) => run_height,
        _ => row_height,
    };
    let tops = std::iter::once(0.0)
        .chain(rows.iter().scan(0.0, |top, row| {
            *top += height(row);
            Some(*top)
        }))
        .collect::<Vec<f32>>();
    // The list's height is the dock's, and a window of rows where the dock
    // sets no bound, as the Signals tree's is.
    let list_height = ui
        .available_height()
        .max(row_height)
        .min(row_height * RESULT_BROWSER_RENDER_WINDOW_ROWS as f32);
    ScrollArea::vertical()
        .id_salt("workbench.results.navigator")
        .auto_shrink([false, true])
        .max_height(list_height)
        .show_viewport(ui, |ui, viewport| {
            // Rows abut, as the tree's do: each row's height is its stride.
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_height(tops.last().copied().unwrap_or_default());
            let (start, end) = rows_in_view(&tops, viewport.min.y, viewport.max.y);
            let top = ui.max_rect().top();
            let drawn = egui::Rect::from_x_y_ranges(
                ui.max_rect().x_range(),
                top + tops[start]..=top + tops[end],
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(drawn), |ui| {
                ui.skip_ahead_auto_ids(start);
                for row in &rows[start..end] {
                    match *row {
                        DatasetRow::Run(at) => {
                            run_row(ui, state, run_details, runs, at, shown_run);
                        }
                        DatasetRow::Family { run, family } => {
                            family_row(ui, &runs[run], &runs[run].families[family], filtering);
                        }
                        DatasetRow::Member {
                            run,
                            family,
                            member,
                            expanded,
                        } => {
                            let run = &runs[run];
                            member_row(
                                ui,
                                &run.families[family].members[member],
                                &run.analyses,
                                active_of(run),
                                expanded,
                                filtering,
                            );
                        }
                        DatasetRow::Analysis { run, analysis } => {
                            let run = &runs[run];
                            let analysis = &run.analyses[analysis];
                            let active = shown_run == Some(run.run_index)
                                && active_analysis == Some(analysis.analysis_index);
                            if result_browser_manifest_row(
                                ui,
                                analysis.short_label,
                                &analysis.label,
                                &analysis.spoken,
                                &analysis.domain,
                                analysis.level,
                                active,
                                analysis.success,
                            )
                            .clicked()
                            {
                                select_result_analysis_by_key(state, analysis.presentation_key);
                            }
                        }
                    }
                }
            });
        })
        .noted(ui.ctx());
}

/// The row of the run at `run_at` in `runs`: a click or Up and Down show a
/// run, its overlay toggle lays it over the sheet, its pin keeps it past
/// retention as a baseline, and its menu holds what else a run offers.
fn run_row(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_details: &mut Option<Box<RunDetailsDialogState>>,
    runs: &[ResultRun],
    run_at: usize,
    shown_run: Option<usize>,
) {
    let run = &runs[run_at];
    let run_active = shown_run == Some(run.run_index);
    let mark = run_mark(state, run);
    let retained = state.model.simulation.retained.runs.get(run.run_index);
    // A run whose results store no folder holds, or holds damaged, says so
    // before anything about its data.
    let unread = retained.and_then(crate::state::SimulationRun::unread_results);
    let checking = retained.and_then(crate::state::SimulationRun::checking_results);
    let pinned = retained.is_some_and(|retained| retained.retention().is_pinned());
    let checking_meta;
    let run_meta = if let Some((done, total)) = checking {
        checking_meta = match done.saturating_mul(100).checked_div(total) {
            Some(percent) => format!("checking {percent}%"),
            None => "checking".to_owned(),
        };
        checking_meta.as_str()
    } else if unread.is_some() {
        "results not found"
    } else if crate::workbench::documents::result_document::keeps_run_in_view(
        state.results_reads(),
        run.dataset_id,
    ) == Some(true)
    {
        "kept in view"
    } else {
        ""
    };
    let overlaid = state.model.simulation.is_dataset_overlaid(run.dataset_id);
    let responses = result_dataset_row(
        ui,
        run_row_id(run.dataset_id),
        if run.success {
            WorkbenchIcon::Success
        } else {
            WorkbenchIcon::Warning
        },
        &run.label,
        run_active,
        run_meta,
        overlaid,
        retained.map(|retained| {
            (
                pinned,
                pinned
                    .then(|| super::results_runs::release_refusal(state, retained))
                    .flatten(),
            )
        }),
        mark.as_ref().map(|mark| mark.width(ui)),
    );
    let mut on_mark = false;
    if let (Some(mark), Some(slot)) = (&mark, responses.mark) {
        let asked = mark.show_in(ui, slot, run.dataset_id);
        mark.apply(state, &asked);
        on_mark = asked.row_menu;
    }
    if responses.selection.gained_focus() {
        responses.selection.scroll_to_me(None);
    }
    // Up and Down on a run's row step to the run above or below it and show
    // that one, as a click on it would.
    let stepped = responses
        .selection
        .has_focus()
        .then(|| {
            ui.input_mut(|input| {
                if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    run_at.checked_sub(1)
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    Some(run_at + 1)
                } else {
                    None
                }
            })
        })
        .flatten()
        .and_then(|at| runs.get(at));
    let picked = if let Some(next) = stepped {
        ui.memory_mut(|memory| memory.request_focus(run_row_id(next.dataset_id)));
        Some((next.dataset_id, &next.label))
    } else if responses.selection.clicked() {
        responses.selection.request_focus();
        Some((run.dataset_id, &run.label))
    } else {
        None
    };
    if let Some((dataset, label)) = picked {
        // A plan's run is shown through the plan's view, which holds on it
        // unless it is the plan's newest.
        if let Err(error) = show_run(state, dataset) {
            state
                .workbench
                .prompt_warning(format!("Could not show {label}: {error}"));
        }
        state.results.session.selected_trace = None;
        state.results.session.selected_result_artifact = None;
    }
    if let Some(reason) = &unread {
        responses.selection.clone().on_hover_text(format!(
            "The results of {} cannot be read: {reason}",
            run.label
        ));
    }
    run_context_menu(&responses.selection, on_mark, state, run_details, run);
    // The glyph says what the pin did; only a refusal has words.
    if responses.pin.is_some_and(|response| response.clicked())
        && let Err(reason) = super::results_runs::set_run_pinned(state, run.dataset_id, !pinned)
    {
        state.workbench.prompt_warning(reason);
    }
    if responses.overlay.is_some_and(|response| response.clicked()) {
        let enabled = state
            .model
            .simulation
            .toggle_dataset_overlay(run.dataset_id);
        state.workbench.prompt(if enabled {
            format!("Overlaying {} on the active result sheet.", run.label)
        } else {
            format!("Removed {} from the active result sheet.", run.label)
        });
    }
}

/// The menu a right-click on `row`, a run's row on either tab, opens under
/// it: what a run offers besides showing it. `on_mark` says that the click
/// was on the mark the row carries, which lies over it.
pub(super) fn run_context_menu(
    row: &egui::Response,
    on_mark: bool,
    state: &mut ResultsParts<'_>,
    run_details: &mut Option<Box<RunDetailsDialogState>>,
    run: &ResultRun,
) {
    let mut details = false;
    let mut log = false;
    let mut locate = false;
    let mut setup = None;
    if on_mark && let Some(pointer) = row.ctx.pointer_interact_pos() {
        let under = egui::pos2(pointer.x, row.rect.bottom());
        crate::ui::widgets::raise_context_menu(row, under);
    }
    crate::ui::widgets::row_menu_popup(row).show(|ui| {
        let retained = state.model.simulation.retained.runs.get(run.run_index);
        let unread = retained.is_some_and(|retained| retained.unread_results().is_some());
        let stable_id = retained.map(|retained| retained.run_id);
        super::results_runs::run_menu(ui, state, run.dataset_id);
        ui.separator();
        if unread && ui.button("Locate results\u{2026}").clicked() {
            locate = true;
            ui.close();
        }
        if ui.button("Run details\u{2026}").clicked() {
            details = true;
            ui.close();
        }
        if let Some(stable_id) = stable_id {
            let refusal = state.model.run_setup(stable_id).err();
            let entry = ui.add_enabled(
                refusal.is_none(),
                egui::Button::new("Setup of this run\u{2026}"),
            );
            if let Some(refusal) = refusal {
                entry.on_disabled_hover_text(refusal);
            } else if entry.clicked() {
                setup = Some(stable_id);
                ui.close();
            }
        }
        if ui.button("Open run log").clicked() {
            log = true;
            ui.close();
        }
    });
    if let Some(run) = setup {
        state
            .workbench
            .outbox
            .push(rspice_app_workbench::workbench::framework::requests::OpenRunSetup { run });
    }
    if locate {
        locate_results(state);
    }
    if !(details || log) {
        return;
    }
    let retained = state.model.simulation.retained.runs.get(run.run_index);
    if let Some(run_id) = retained.map(|retained| retained.id) {
        if details {
            super::super::inspector::run_details::open(
                run_details,
                &state.model.simulation,
                run_id,
            );
        }
        if log {
            open_run_log(state.model, state.workbench, run_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Twenty rows of 22 px and a 100 px view from 220 px: rows 10 to 14 are
    /// in view, and two more each side are drawn.
    #[test]
    fn a_view_draws_its_rows_and_two_past_each_edge() {
        let tops = (0..=20).map(|row| row as f32 * 22.0).collect::<Vec<_>>();
        assert_eq!(rows_in_view(&tops, 220.0, 320.0), (8, 17));
        assert_eq!(rows_in_view(&tops, 0.0, 100.0), (0, 7));
        assert_eq!(rows_in_view(&tops, 400.0, 500.0), (16, 20));
        assert_eq!(rows_in_view(&[0.0], 0.0, 100.0), (0, 0));
    }
}
