//! The Sweep sheet's source: the family the shown analysis belongs to, read
//! once as a table and kept while the retained runs and the shown analysis
//! stay as they are.

use super::{AnalysisPresentationKey, ResultIdentity, ResultViewer, ResultsReads, SheetContext};
use crate::state::{RunHistoryRevision, SimulationRun, SimulationState};
use crate::workbench::framework::requests::ShowFamilyValue;
use egui::Ui;
use rspice_results::drawn_strip::DrawnStrip;
use rspice_results::sweep_table::{self, OutputKind, SweepTable};
use rspice_results_ui::sweep::{self as view, PointSelection, SelectedPoint};
use rspice_results_ui::table::SheetPrint;
use std::collections::HashMap;
use std::sync::Arc;

/// The shown analysis's family as rows, and what it was read from.
#[derive(Debug, Clone)]
pub(super) struct SweepPlan {
    source: (RunHistoryRevision, u64),
    analysis: AnalysisPresentationKey,
    table: SweepTable,
}

fn source_of(simulation: &SimulationState) -> (RunHistoryRevision, u64) {
    (
        simulation.retained.runs.revision(),
        simulation.view.data_version,
    )
}

/// The position of the shown analysis in the active run.
fn shown_index(simulation: &SimulationState) -> Option<usize> {
    let run = simulation.active_run()?;
    match simulation.view.active_analysis_idx {
        Some(index) if index < run.analyses.len() => Some(index),
        _ => (!run.analyses.is_empty()).then_some(0),
    }
}

/// The family the analysis of `run` at `index` belongs to as a table, which
/// knows the signals the run plots of itself.
fn table_of(run: &SimulationRun, index: usize) -> Option<SweepTable> {
    let mut table = sweep_table::sweep_table(&run.analyses, index)?;
    let traces = &run.analyses[*table.analyses.first()?].waveforms;
    let plotted: HashMap<&str, bool> = traces
        .iter()
        .map(|trace| (trace.name.as_str(), trace.visible))
        .collect();
    for output in &mut table.outputs {
        output.plotted = plotted.get(output.name.as_str()).copied().unwrap_or(true);
    }
    Some(table)
}

/// The family of the shown analysis as a table, read again only when the
/// retained runs or the shown analysis changed.
pub(super) fn plan(context: &mut SheetContext<'_>) -> Option<Arc<SweepPlan>> {
    let simulation = context.simulation;
    let run = simulation.active_run()?;
    let index = shown_index(simulation)?;
    let key = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[index]);
    let source = source_of(simulation);
    if let Some(plan) = context.results.plans.sweep.as_ref()
        && plan.source == source
        && plan.analysis == key
    {
        return Some(Arc::clone(plan));
    }
    context.results.plans.sweep = None;
    let built = Arc::new(SweepPlan {
        source,
        analysis: key,
        table: table_of(run, index)?,
    });
    context.results.plans.sweep = Some(Arc::clone(&built));
    Some(built)
}

/// Whether the shown analysis is a point of a sweep the sheet can draw.
pub(super) fn shown_is_sweep(simulation: &SimulationState) -> bool {
    simulation
        .active_run()
        .zip(shown_index(simulation))
        .is_some_and(|(run, index)| sweep_table::has_sweep_table(&run.analyses, index))
}

/// The swept quantity on the sheet's X and the values of it the plot shows,
/// `rload 360 … 4.14k`; `None` where the sheet draws no plot.
pub(super) fn drawn_span(state: ResultsReads<'_>) -> Option<String> {
    let plan = state.results.plans.sweep.as_ref()?;
    let session = &state.results.session;
    let (output, x) = view::resolve(&plan.table, &session.sweep);
    let (_, x) = output.zip(x)?;
    let axis = &plan.table.axes[x];
    let (drawn, _) = session.drawn_axes.get(&ResultViewer::Sweep)?;
    let shown = session.plot_view(ResultViewer::Sweep, 0).x;
    let range = super::axis_range::format_axis_range(shown.unwrap_or(*drawn), &axis.unit);
    Some(format!("{} {range}", axis.name))
}

/// The analysis of the shown run that holds the point the reader selected,
/// while the sheet or the table that marks the point is shown.
pub(crate) fn selected_analysis(context: &mut SheetContext<'_>) -> Option<usize> {
    let session = &context.results.session;
    let marked = match session.viewer {
        ResultViewer::Sweep => true,
        ResultViewer::Table => session.table.points,
        _ => false,
    };
    if !marked || session.sweep.selected.is_none() {
        return None;
    }
    let plan = plan(context)?;
    let row = selected_row(
        context.simulation,
        &plan.table,
        &context.results.session.sweep,
    )?;
    plan.table.analyses.get(row).copied()
}

pub(super) fn domain_bar(ui: &mut Ui, context: &mut SheetContext<'_>) -> bool {
    let plan = plan(context);
    set_on_bar(context, |state| {
        view::domain_bar(ui, plan.as_ref().map(|plan| &plan.table), state)
    })
}

/// Let `draw` change the sheet's choices.
fn set_on_bar<T>(
    context: &mut SheetContext<'_>,
    draw: impl FnOnce(&mut view::SweepSheetState) -> T,
) -> T {
    let session = &mut context.results.session;
    let before = (*session.sweep).clone();
    let drawn = draw(&mut session.sweep);
    // A window belongs to the value and the quantity it was set on.
    if session.sweep.output != before.output || session.sweep.x != before.x {
        session.reset_plot_view(ResultViewer::Sweep, 0);
    }
    drawn
}

/// The analysis that holds the point in row `row` of `table`.
fn analysis_of_row(
    simulation: &SimulationState,
    table: &SweepTable,
    row: usize,
) -> Option<AnalysisPresentationKey> {
    let run = simulation.active_run()?;
    let analysis = run.analyses.get(*table.analyses.get(row)?)?;
    Some(AnalysisPresentationKey::new(run.dataset_id, analysis))
}

/// The row of the selected point, while the family shown is the one it was
/// selected in: a point of another run or another family marks none here.
fn selected_row(
    simulation: &SimulationState,
    table: &SweepTable,
    state: &view::SweepSheetState,
) -> Option<usize> {
    let selected = state.selected?;
    (analysis_of_row(simulation, table, selected.row)? == selected.analysis).then_some(selected.row)
}

/// Keep what the reader did to the selected point.
fn select_point(context: &mut SheetContext<'_>, table: &SweepTable, selection: PointSelection) {
    let state = &mut context.results.session.sweep;
    match selection {
        PointSelection::Kept => {}
        PointSelection::Cleared => state.selected = None,
        PointSelection::Chosen(row) => {
            state.selected =
                analysis_of_row(context.simulation, table, row).map(|analysis| SelectedPoint {
                    analysis,
                    row,
                    reveal: false,
                });
        }
    }
}

/// Draw `value` on the sheet, its plot fitted to it afresh, with its point
/// marked and its row in the list of the points brought into view.
pub(super) fn show_value(context: &mut SheetContext<'_>, value: ShowFamilyValue) {
    let Some(plan) = plan(context) else {
        return;
    };
    if let Some(output) = value.output {
        context.results.session.sweep.output = Some(output);
    }
    context
        .results
        .session
        .reset_plot_view(ResultViewer::Sweep, 0);
    let Some(row) = value.row else {
        return;
    };
    select_point(context, &plan.table, PointSelection::Chosen(row));
    if let Some(selected) = &mut context.results.session.sweep.selected {
        selected.reveal = true;
        context.results.session.table.points = true;
    }
}

/// The points of the shown analysis's sweep, where the Table tab lists them:
/// it has more to say of them than the analysis's own samples do, or one of
/// them is selected, and its row is in that list.
fn listed_points(context: &mut SheetContext<'_>) -> Option<Arc<SweepPlan>> {
    plan(context).filter(|plan| {
        lists_points(
            context.simulation,
            &plan.table,
            &context.results.session.sweep,
        )
    })
}

/// Whether the Table tab lists the points of `table` as points.
fn lists_points(
    simulation: &SimulationState,
    table: &SweepTable,
    state: &view::SweepSheetState,
) -> bool {
    !view::samples_are_the_points(table) || selected_row(simulation, table, state).is_some()
}

/// Whether the Table tab offers the points of the shown analysis's sweep.
pub(super) fn offers_points(context: &mut SheetContext<'_>) -> bool {
    listed_points(context).is_some()
}

/// The controls of the points the Table tab lists; `false` where it lists
/// samples.
pub(super) fn points_bar(ui: &mut Ui, context: &mut SheetContext<'_>) -> bool {
    if !context.results.session.table.points {
        return false;
    }
    let Some(plan) = listed_points(context) else {
        return false;
    };
    set_on_bar(context, |state| {
        view::points_bar(ui, &plan.table, state);
    });
    true
}

/// List the points on the Table tab; `false` where it lists samples.
pub(super) fn show_points(ui: &mut Ui, context: &mut SheetContext<'_>) -> bool {
    if !context.results.session.table.points {
        return false;
    }
    let Some(plan) = listed_points(context) else {
        return false;
    };
    let state = (*context.results.session.sweep).clone();
    let values = drawn_values(context.simulation, &plan.table, &state);
    let selected = selected_row(context.simulation, &plan.table, &state);
    let selection = view::show_points(
        ui,
        &view::SweepView {
            table: &plan.table,
            values: &values,
            state: &state,
            selected,
            plot_view: Default::default(),
            result: ResultIdentity::new(plan.analysis, context.results.samples_generation),
            significant_digits: context.significant_digits,
            kind_tag: "",
        },
    );
    if selected.is_some()
        && let Some(selected) = &mut context.results.session.sweep.selected
    {
        selected.reveal = false;
    }
    select_point(context, &plan.table, selection);
    true
}

/// The points' table in its words, for a printed page of the Table tab;
/// `None` where it lists samples.
pub(super) fn printed_points(state: ResultsReads<'_>) -> Option<SheetPrint> {
    if !state.results.session.table.points {
        return None;
    }
    let simulation = &state.model.simulation;
    let run = simulation.active_run()?;
    let index = shown_index(simulation)?;
    let sheet = &*state.results.session.sweep;
    let table = table_of(run, index).filter(|table| lists_points(simulation, table, sheet))?;
    let values = drawn_values(simulation, &table, sheet);
    let digits = state.presentation_policy().displayed_significant_digits();
    let printed = view::printed(&view::SweepPoints {
        table: &table,
        values: &values,
        state: sheet,
        significant_digits: usize::from(digits.get()),
    });
    Some(SheetPrint::table(
        Some(run.analyses[index].id),
        "Points".to_owned(),
        printed,
    ))
}

/// Each row's value of the output the sheet draws: what each point
/// measured, or a signal read on each member's own samples where the
/// reader asked.
fn drawn_values(
    simulation: &SimulationState,
    table: &SweepTable,
    state: &view::SweepSheetState,
) -> Vec<Option<f64>> {
    let (Some(output), _) = view::resolve(table, state) else {
        return Vec::new();
    };
    let column = &table.outputs[output];
    match column.kind {
        OutputKind::Signal => simulation.active_run().map_or_else(Vec::new, |run| {
            sweep_table::signal_values(&run.analyses, table, &column.name, state.at)
        }),
        OutputKind::Measurement | OutputKind::Sample => column.values.clone(),
    }
}

/// The family the sheet shows, and each row's value of the output it draws.
pub(super) fn drawn(context: &mut SheetContext<'_>) -> Option<(SweepTable, Vec<Option<f64>>)> {
    let plan = plan(context)?;
    let values = drawn_values(
        context.simulation,
        &plan.table,
        &context.results.session.sweep,
    );
    Some((plan.table.clone(), values))
}

/// What `read` takes from the points the sheet shows and the analysis they
/// were read off, `None` where the shown analysis is no sweep.
fn of_the_points<T>(
    state: ResultsReads<'_>,
    read: impl FnOnce(u64, &view::SweepPoints<'_>) -> T,
) -> Option<T> {
    let simulation = &state.model.simulation;
    let run = simulation.active_run()?;
    let index = shown_index(simulation)?;
    let table = table_of(run, index)?;
    let sheet = &*state.results.session.sweep;
    let values = drawn_values(simulation, &table, sheet);
    let points = view::SweepPoints {
        table: &table,
        values: &values,
        state: sheet,
        significant_digits: state.shown_digits(),
    };
    Some(read(run.analyses[index].id, &points))
}

/// The points' table in its words, for a printed page.
pub(super) fn printed(state: ResultsReads<'_>) -> SheetPrint {
    of_the_points(state, |analysis, points| {
        let table = ("Points".to_owned(), view::printed(points));
        SheetPrint::tables(Some(analysis), vec![table])
    })
    .unwrap_or_default()
}

/// The sheet's plot for a printed page, in the inks a light ground takes;
/// `None` where it draws none.
pub(super) fn drawn_strip(state: ResultsReads<'_>) -> Option<DrawnStrip> {
    let window = state.results.session.plot_view(ResultViewer::Sweep, 0);
    let paper = super::waves::paper();
    of_the_points(state, |analysis, points| {
        view::drawn_strip(points, window, analysis, &paper.color.traces)
    })
    .flatten()
}

pub fn show(ui: &mut Ui, context: &mut SheetContext<'_>) {
    let plan = plan(context);
    let values = plan.as_ref().map_or_else(Vec::new, |plan| {
        drawn_values(
            context.simulation,
            &plan.table,
            &context.results.session.sweep,
        )
    });
    let kind_tag = context
        .simulation
        .active_analysis()
        .map_or_else(String::new, |analysis| {
            rspice_results_ui::waves::stack::header_tag(analysis.analysis_type, &analysis.label)
        });
    let samples = context.results.samples_generation;
    let session = &mut context.results.session;
    let pinned = session.plot_view(ResultViewer::Sweep, 0);
    let state = (*session.sweep).clone();
    let selected = plan
        .as_ref()
        .and_then(|plan| selected_row(context.simulation, &plan.table, &state));
    let drawn = view::show(
        ui,
        plan.as_ref().map(|plan| view::SweepView {
            table: &plan.table,
            values: &values,
            state: &state,
            selected,
            plot_view: pinned,
            result: ResultIdentity::new(plan.analysis, samples),
            significant_digits: context.significant_digits,
            kind_tag: &kind_tag,
        }),
        &mut session.cache,
    );
    if drawn.open_points {
        session.table.points = true;
        session.viewer = ResultViewer::Table;
    } else if let Some(x) = drawn.x {
        session.sweep.x = Some(x);
        session.reset_plot_view(ResultViewer::Sweep, 0);
    } else if drawn.view.any() {
        session
            .plot_view_mut(ResultViewer::Sweep, 0)
            .apply(&drawn.view);
    }
    if let Some(plot) = drawn.plot.as_ref() {
        super::record_drawn_axes(context.results, ResultViewer::Sweep, plot);
    } else {
        super::record_no_axes(context.results, ResultViewer::Sweep);
    }
    if let Some(plan) = &plan {
        select_point(context, &plan.table, drawn.selection);
    }
}

#[cfg(test)]
mod tests;
