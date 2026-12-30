//! The dock's Measurements page: what the shown view keeps, the outputs of
//! the test that made the shown run that read one number, and what the
//! netlist measured, in one table with a column per run shown, the active
//! run's first, then each run drawn behind it, as EZwave's measurement tool
//! and ADE's results list one value per history.
//!
//! A test's output is the test's: the page reads the value each run kept of
//! it (or, for one added after the run, the reading taken of it since), and
//! the Outputs page in Simulate is where it is edited.
//!
//! A kept measurement is its definition: it is read on each run shown, over
//! its window (the whole record, the visible range or between the cursors,
//! as EZwave's measurement tool offers), once per revision of the view, the
//! data, the zoom and the cursors, and a run it cannot be read on says why.
//! The netlist's own `.MEAS` results are rows of the same table, under their
//! own group.
//!
//! An output or a netlist's result that a run read at several points, its
//! corners, sweep points or trials, is one row of its least and greatest
//! reading, which opens into a row per point.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::Ui;
use rspice_app_workbench::workbench::docks::console;
use rspice_results::number_format::grouped_count;
use rspice_results::point_readings::{
    PointNumber, PointReading, PointValue, by_point, measured_by_point, spread,
};
use rspice_results::saved_output::SavedOutputReceipt;
use rspice_results::visualization_document::{MeasurementId, MeasurementWindow};
use rspice_ui_kit::widgets::table::{
    CELL_PAD, Cell, CellEditor, Column, DataTable, EditOutcome, Group, TableState, Tone,
};
use rspice_ui_kit::widgets::{chip_width, compact_chip};
use rspice_vocabulary::property::shown_number_spelling;

use super::*;

/// One reading of one row on one run.
#[derive(Debug, Clone, PartialEq)]
enum Reading {
    Value(String),
    /// What the part that was solved of a run that was cut short gives, and
    /// why the whole may give another.
    Undecided {
        text: String,
        why: String,
    },
    /// The least and the greatest of several points, and at which points.
    Spread {
        text: String,
        hint: String,
    },
    /// Why there is no value: the reason a kept measurement cannot be read
    /// on the run, or the netlist's error.
    Failed(String),
    /// The run did not measure it.
    Absent,
}

impl Reading {
    /// The number printed as `text`; `open` says why it is not decided.
    fn of(text: String, open: Option<&str>) -> Self {
        match open {
            Some(why) => Self::Undecided {
                text: rspice_results::cut_short::undecided(&text),
                why: rspice_results::cut_short::note(why),
            },
            None => Self::Value(text),
        }
    }
}

/// One row of the table.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    name: String,
    /// The kept measurement the row reads; `None` for the netlist's own.
    kept: Option<MeasurementId>,
    /// What a kept one measures, and over what part of the record.
    definition: Option<(String, MeasurementWindow)>,
    /// Whether a kept one reports a family's statistic.
    family: bool,
    /// Whether it is an output of the test that made the shown run.
    output: bool,
    readings: Vec<Reading>,
    /// What each point read, where a run read it at several.
    points: Vec<PointRow>,
    /// How many points the shown run read it at, and how many failed.
    note: Option<String>,
    /// The row this one is a point of, while that row is open.
    of: Option<String>,
}

impl Row {
    /// What tells an openable row from the others.
    fn key(&self) -> String {
        format!("{}/{}", from(self), self.name)
    }

    /// The row of one of this row's points.
    fn at(&self, point: &PointRow) -> Self {
        Self {
            name: point.name.clone(),
            kept: None,
            definition: None,
            family: false,
            output: self.output,
            readings: point.readings.clone(),
            points: Vec::new(),
            note: point.note.map(str::to_owned),
            of: Some(self.name.clone()),
        }
    }
}

/// One point of a row, by name, with what each run read there.
#[derive(Debug, Clone, PartialEq)]
struct PointRow {
    name: String,
    /// Which point it is, when it is one a reader looks for: the nominal
    /// one, or the one of the least or the greatest reading.
    note: Option<&'static str>,
    readings: Vec<Reading>,
}

/// A row's readings over the points of each run, `runs` in the page's order,
/// each number printed by `format`: one per run, then one per point where a
/// run has several, and how many those are.
fn over_points(
    runs: &[Vec<PointReading>],
    format: &dyn Fn(f64, Option<&str>) -> String,
) -> (Vec<Reading>, Vec<PointRow>, Option<String>) {
    let one = |reading: &PointReading| match &reading.value {
        PointValue::Value(number) => {
            let text = format(number.value, number.unit.as_deref());
            Reading::of(text, number.open.as_deref())
        }
        PointValue::Failed(why) => Reading::Failed(why.clone()),
        PointValue::NotRun => Reading::Failed("The run has not solved this point.".to_owned()),
    };
    let readings = runs
        .iter()
        .map(|readings| match readings.as_slice() {
            [] => Reading::Absent,
            [only] => one(only),
            several => spread_reading(several, format),
        })
        .collect();
    let Some(counted) = runs.iter().find(|readings| readings.len() > 1) else {
        return (readings, Vec::new(), None);
    };

    let mut points: Vec<PointRow> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for (run, readings) in runs.iter().enumerate() {
        for reading in readings {
            let name = reading
                .point
                .clone()
                .unwrap_or_else(|| "Nominal".to_owned());
            let place = *places.entry(name.clone()).or_insert_with(|| {
                points.push(PointRow {
                    name,
                    note: reading.nominal.then_some("nominal"),
                    readings: vec![Reading::Absent; runs.len()],
                });
                points.len() - 1
            });
            points[place].readings[run] = one(reading);
        }
    }
    let mut note = format!("{} points", grouped_count(counted.len()));
    if let Some(spread) = spread(counted) {
        for (at, word) in [(spread.least, "least"), (spread.greatest, "greatest")] {
            if let Some(place) = at.point.as_ref().and_then(|name| places.get(name)) {
                points[*place].note.get_or_insert(word);
            }
        }
        if spread.failed > 0 {
            note.push_str(&format!(", {} failed", grouped_count(spread.failed)));
        }
        if spread.not_run > 0 {
            note.push_str(&format!(", {} not run", grouped_count(spread.not_run)));
        }
        if spread.open > 0 {
            note.push_str(&format!(", {} not decided", grouped_count(spread.open)));
        }
    }
    (readings, points, Some(note))
}

/// Several points' readings in one cell: the least and the greatest, with
/// their points and the nominal reading on hover.
fn spread_reading(
    readings: &[PointReading],
    format: &dyn Fn(f64, Option<&str>) -> String,
) -> Reading {
    let Some(spread) = spread(readings) else {
        let why = readings.iter().find_map(|reading| match &reading.value {
            PointValue::Failed(why) => Some(why.as_str()),
            _ => None,
        });
        return Reading::Failed(why.map_or_else(
            || "The run has solved none of its points.".to_owned(),
            |why| format!("No point has a reading. The first that failed says: {why}"),
        ));
    };
    let number = |reading: &PointReading| match &reading.value {
        PointValue::Value(number) => format(number.value, number.unit.as_deref()),
        PointValue::Failed(_) | PointValue::NotRun => String::new(),
    };
    let at = |reading: &PointReading| {
        let point = reading.point.as_deref().unwrap_or("the nominal point");
        format!("{} at {point}", number(reading))
    };
    let (least, greatest) = (number(spread.least), number(spread.greatest));
    let mut hint = format!(
        "Least {}, greatest {}",
        at(spread.least),
        at(spread.greatest)
    );
    if let Some(nominal) = spread.nominal {
        hint.push_str(&format!(", nominal {}", number(nominal)));
    }
    hint.push('.');
    if let Some(why) = readings.iter().find_map(PointReading::why_open) {
        hint.push_str(&format!(
            "\nNot decided at {} of {} points: {why}.",
            grouped_count(spread.open),
            grouped_count(readings.len()),
        ));
    }
    Reading::Spread {
        text: if least == greatest {
            least
        } else {
            format!("{least} \u{2026} {greatest}")
        },
        hint,
    }
}

/// The page's rows, read once per revision of what they read.
#[derive(Debug, Clone, PartialEq)]
struct Page {
    /// Each run's column head.
    runs: Vec<String>,
    rows: Vec<Row>,
    /// The view whose measurements the kept rows are.
    view: Option<ResultDocumentId>,
    /// The test whose outputs follow the kept rows.
    test: Option<String>,
}

impl Page {
    /// The table as tab-separated text, with where each row comes from, and
    /// a line for every point of a row, open or not.
    fn tsv(&self) -> String {
        let mut lines = vec![
            ["Measurement", "Expression", "Window"]
                .into_iter()
                .map(str::to_owned)
                .chain(self.runs.iter().cloned())
                .chain(std::iter::once("From".to_owned()))
                .collect::<Vec<_>>()
                .join("\t"),
        ];
        for row in self.rows.iter().filter(|row| row.of.is_none()) {
            lines.push(row_text(row).join("\t"));
            lines.extend(
                row.points
                    .iter()
                    .map(|point| row_text(&row.at(point)).join("\t")),
            );
        }
        lines.join("\n")
    }

    /// How many rows are kept with the view; the netlist's follow.
    fn kept(&self) -> usize {
        self.rows
            .iter()
            .take_while(|row| row.kept.is_some())
            .count()
    }
}

/// One row as text: name, expression, window, a reading per run, and where
/// it comes from.
fn row_text(row: &Row) -> Vec<String> {
    let (expression, window) = row.definition.as_ref().map_or_else(
        || (String::new(), String::new()),
        |(expression, window)| (expression.clone(), window.label().to_owned()),
    );
    let name = match &row.of {
        Some(of) => format!("{of} at {}", row.name),
        None => row.name.clone(),
    };
    [name, expression, window]
        .into_iter()
        .chain(row.readings.iter().map(|reading| match reading {
            Reading::Value(value)
            | Reading::Undecided { text: value, .. }
            | Reading::Spread { text: value, .. } => value.clone(),
            Reading::Failed(_) | Reading::Absent => String::new(),
        }))
        .chain(std::iter::once(from(row).to_owned()))
        .collect()
}

fn from(row: &Row) -> &'static str {
    if row.kept.is_some() {
        "view"
    } else if row.output {
        "test"
    } else {
        "netlist"
    }
}

/// The outputs of the open test, when it made the shown run, that read one
/// number on a run shown; `None` when another test, or a deck, made it.
fn read_outputs<'a>(
    state: ResultsReads<'a>,
    runs: &[&SimulationRun],
) -> Option<Vec<&'a crate::state::SavedOutput>> {
    use crate::state::SavedOutputMaterializationStatus as Status;
    let simulation = &state.model.simulation;
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .ok()
        .map(|plan| plan.id())
        .filter(|plan| {
            simulation.active_run().is_some_and(|run| {
                run.evidence_domain(Some(*plan)) == crate::state::EvidenceDomain::ThisPlan
            })
        })?;
    let outputs = state
        .model
        .workspace
        .content
        .plan_data(plan)
        .map_or(&[][..], |payload| payload.saved_outputs.as_slice());
    // A reading taken since the run that found no number says why; what the
    // run kept of a waveform is not a reading.
    let is_read = |output: &crate::state::SavedOutput| {
        runs.iter().any(|run| {
            simulation
                .late_output_receipts(run)
                .filter(|(_, receipt)| receipt.output_id == output.id)
                .any(|(_, receipt)| {
                    matches!(
                        receipt.status,
                        Status::Evaluated { .. } | Status::Unavailable { .. }
                    )
                })
                || run
                    .analyses
                    .iter()
                    .flat_map(|analysis| &analysis.saved_output_receipts)
                    .any(|receipt| {
                        receipt.output_id == output.id
                            && matches!(receipt.status, Status::Evaluated { .. })
                    })
        })
    };
    Some(outputs.iter().filter(|output| is_read(output)).collect())
}

/// [`read_outputs`], each a row read on every run shown, and the test's name.
fn output_rows(
    state: ResultsReads<'_>,
    runs: &[&SimulationRun],
    digits: usize,
) -> (Option<String>, Vec<Row>) {
    use crate::state::SavedOutputMaterializationStatus as Status;
    let simulation = &state.model.simulation;
    let Some(outputs) = read_outputs(state, runs) else {
        return (None, Vec::new());
    };
    let rows = outputs
        .into_iter()
        .map(|output| {
            let unit = output.value_unit();
            let by_run = runs
                .iter()
                .map(|run| {
                    let late = simulation
                        .late_output_receipts(run)
                        .any(|(_, receipt)| receipt.output_id == output.id);
                    let receipts = simulation.output_receipts(run, output.id);
                    let read = |position: usize, receipt: &SavedOutputReceipt| match &receipt.status
                    {
                        Status::Evaluated { value } => Some(Ok(PointNumber {
                            value: value.value(),
                            unit: None,
                            open: run
                                .analyses
                                .get(position)
                                .and_then(|analysis| analysis.open_output(receipt)),
                        })),
                        Status::Unavailable { reason } => Some(Err(reason.clone())),
                        _ => None,
                    };
                    // One analysis can hold a receipt of the output per
                    // reading; a number among them is what it read.
                    let mut of_analysis = HashMap::new();
                    for (position, receipt) in receipts {
                        if let Some(reading) = read(position, receipt) {
                            let held = of_analysis.entry(position).or_insert(reading.clone());
                            if held.is_err() {
                                *held = reading;
                            }
                        }
                    }
                    // The run's own reasons are said only beside a number.
                    if !late && of_analysis.values().all(Result::is_err) {
                        return Vec::new();
                    }
                    by_point(*run, |position, _| of_analysis.get(&position).cloned())
                })
                .collect::<Vec<_>>();
            let (readings, points, note) = over_points(&by_run, &|value, _| {
                rspice_results::number_format::fmt_column_reading(value, &unit, digits)
            });
            Row {
                name: output.name.clone(),
                kept: None,
                definition: Some((
                    // The test keeps it as a deck spells it.
                    shown_number_spelling(&output.source_expression),
                    MeasurementWindow::WholeRecord,
                )),
                family: false,
                output: true,
                readings,
                points,
                note,
                of: None,
            }
        })
        .collect();
    (
        Some(state.model.sim_setup.active_plan_name().as_str().to_owned()),
        rows,
    )
}

/// The runs the page reads: the shown run, then each drawn behind it.
fn shown_runs(simulation: &crate::state::SimulationState) -> Vec<&SimulationRun> {
    let Some(shown) = simulation.active_run() else {
        return Vec::new();
    };
    std::iter::once(shown)
        .chain(
            simulation
                .overlaid_dataset_ids()
                .into_iter()
                .filter_map(|dataset| {
                    simulation
                        .retained
                        .runs
                        .iter()
                        .find(|run| run.dataset_id == dataset && run.dataset_id != shown.dataset_id)
                }),
        )
        .collect()
}

/// What changes the page: which rows it lists, the window a measurement is
/// read over and the digits it is printed at.
fn revision(state: ResultsReads<'_>) -> u64 {
    rspice_results_ui::waves::stable_hash(&(
        rows_revision(state),
        super::measurement_reading::window_version(state),
        digits(state),
    ))
}

/// What changes which rows the page lists: the view's revision, the data,
/// the runs shown and the test's outputs.
fn rows_revision(state: ResultsReads<'_>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let view = shown_view(state);
    view.hash(&mut hasher);
    view.and_then(|view| state.model.workspace.content.visualization_document(view))
        .map(|document| format!("{:?}", document.revision()))
        .hash(&mut hasher);
    state.model.simulation.view.data_version.hash(&mut hasher);
    for run in shown_runs(&state.model.simulation) {
        run.dataset_id.hash(&mut hasher);
    }
    // The test's outputs, and what was read of them since the run.
    state
        .model
        .simulation
        .retained
        .late_outputs
        .revision()
        .hash(&mut hasher);
    if let Ok(plan) = state.model.sim_setup.stable_analysis_plan()
        && let Some(payload) = state.model.workspace.content.plan_data(plan.id())
    {
        for output in &payload.saved_outputs {
            (&output.name, &output.source_expression).hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The significant digits a reading is printed at, the reader's choice.
pub(super) fn digits(state: ResultsReads<'_>) -> usize {
    usize::from(
        state
            .model
            .preferences
            .result_presentation_policy()
            .displayed_significant_digits()
            .get(),
    )
}

/// The page's rows, those `open` names followed by a row per point.
fn read_page(state: ResultsReads<'_>, open: &HashSet<String>) -> Page {
    let runs = shown_runs(&state.model.simulation);
    let digits = digits(state);
    let view = shown_view(state);
    let mut rows = Vec::new();
    if let Some(document) =
        view.and_then(|view| state.model.workspace.content.visualization_document(view))
    {
        for measurement in document.measurements_in_order() {
            let Some(expression) = measurement.expression.as_deref() else {
                continue;
            };
            let readings = runs
                .iter()
                .map(|run| {
                    match super::measurement_reading::read_kept(state, document, measurement, run) {
                        Ok(read) => {
                            let text = rspice_results::number_format::fmt_column_reading(
                                read.value, &read.unit, digits,
                            );
                            Reading::of(text, read.open.as_deref())
                        }
                        Err(why) => Reading::Failed(why),
                    }
                })
                .collect();
            let label = measurement.label.trim();
            rows.push(Row {
                name: if label.is_empty() {
                    expression.to_owned()
                } else {
                    label.to_owned()
                },
                kept: Some(measurement.id),
                definition: Some((expression.to_owned(), measurement.window)),
                family: measurement.family.is_some(),
                output: false,
                readings,
                points: Vec::new(),
                note: None,
                of: None,
            });
        }
    }
    let (test, outputs) = output_rows(state, &runs, digits);
    rows.extend(outputs);
    let mut names: Vec<&str> = Vec::new();
    for run in &runs {
        for analysis in &run.analyses {
            for measured in &analysis.measurements {
                if !names.contains(&measured.name.as_str()) {
                    names.push(&measured.name);
                }
            }
        }
    }
    for name in names {
        let by_run = runs
            .iter()
            .map(|run| measured_by_point(*run, name))
            .collect::<Vec<_>>();
        let (readings, points, note) = over_points(&by_run, &|value, unit| {
            rspice_results::number_format::fmt_measured(value, unit, digits)
        });
        rows.push(Row {
            name: name.to_owned(),
            kept: None,
            definition: None,
            family: false,
            output: false,
            readings,
            points,
            note,
            of: None,
        });
    }
    let rows = rows
        .into_iter()
        .flat_map(|row| {
            let points = if !row.points.is_empty() && open.contains(&row.key()) {
                row.points.iter().map(|point| row.at(point)).collect()
            } else {
                Vec::new()
            };
            std::iter::once(row).chain(points)
        })
        .collect();
    Page {
        runs: runs.iter().map(|run| format!("Run {}", run.id)).collect(),
        rows,
        view,
        test,
    }
}

/// The page's rows, read again only when what they read changed.
fn page(ui: &Ui, state: ResultsReads<'_>) -> Arc<Page> {
    let id = egui::Id::new("rspice.results.measurements.page");
    let revision = revision(state);
    if let Some((held, page)) = ui.data(|data| data.get_temp::<(u64, Arc<Page>)>(id))
        && held == revision
    {
        return page;
    }
    let open = ui
        .data(|data| data.get_temp::<HashSet<String>>(open_id()))
        .unwrap_or_default();
    let page = Arc::new(read_page(state, &open));
    ui.data_mut(|data| data.insert_temp(id, (revision, Arc::clone(&page))));
    page
}

/// Where the page keeps the rows opened into their points.
fn open_id() -> egui::Id {
    egui::Id::new("rspice.results.measurements.open")
}

/// Open or close `row` into its points; the page is read again.
fn set_open(ui: &Ui, row: &Row, open: bool) {
    let page = egui::Id::new("rspice.results.measurements.page");
    ui.data_mut(|data| {
        let held = data.get_temp_mut_or_default::<HashSet<String>>(open_id());
        if open {
            held.insert(row.key());
        } else {
            held.remove(&row.key());
        }
        data.remove::<(u64, Arc<Page>)>(page);
    });
    ui.ctx().request_repaint();
}

/// A row's name or expression as the reader edits it in place.
#[derive(Clone)]
struct CellDraft {
    row: usize,
    column: usize,
    text: String,
    focus: bool,
    /// The words refused, by the cell's own check or by the view, and why:
    /// said beside the cell while it still holds them.
    refused: Option<(String, String)>,
}

/// Where the table keeps the cell open for entry.
fn cell_draft_id() -> egui::Id {
    egui::Id::new("rspice.results.measurements").with("draft")
}

/// What the reader asked of the page this frame.
enum Asked {
    Rename(MeasurementId, String),
    Expression(MeasurementId, String),
    Window(MeasurementId, MeasurementWindow),
    /// Move the first to where the second stands.
    Move(MeasurementId, MeasurementId),
    Duplicate(MeasurementId),
    Delete(MeasurementId),
}

/// How many rows the page draws over the shown result: the view's kept
/// measurements and the netlist's, for the tab's badge. `None` when no run
/// is shown. Counted again only when the rows can be others.
pub fn measurements_count(state: ResultsReads<'_>) -> Option<usize> {
    state.model.simulation.active_run()?;
    let revision = rows_revision(state);
    let held = &state.results.measurement_count;
    if let Some((counted_at, count)) = held.get()
        && counted_at == revision
    {
        return Some(count);
    }
    let count = count_rows(state);
    held.set(Some((revision, count)));
    Some(count)
}

fn count_rows(state: ResultsReads<'_>) -> usize {
    let runs = shown_runs(&state.model.simulation);
    let kept = shown_view(state)
        .and_then(|view| state.model.workspace.content.visualization_document(view))
        .map_or(0, |document| {
            document
                .measurements()
                .iter()
                .filter(|measurement| measurement.expression.is_some())
                .count()
        });
    let names: HashSet<&str> = runs
        .iter()
        .flat_map(|run| &run.analyses)
        .flat_map(|analysis| &analysis.measurements)
        .map(|measured| measured.name.as_str())
        .collect();
    let outputs = read_outputs(state, &runs).map_or(0, |outputs| outputs.len());
    kept + outputs + names.len()
}

/// Draw the Measurements page over the shown result. `false` when no run is
/// shown, for the console's own page to stand instead.
pub fn measurements_page(ui: &mut Ui, state: &mut ResultsParts<'_>) -> bool {
    if state.model.simulation.active_run().is_none() {
        return false;
    }
    let page = page(ui, state.results_reads());
    let (add, copy) = console::toolbar(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let label = "Add measurement\u{2026}";
            let add = compact_chip(ui, label, false, chip_width(ui, label))
                .on_hover_text(match &page.test {
                    Some(test) => {
                        format!(
                            "Add a measurement to the outputs of {test}, read on every run of it"
                        )
                    }
                    None => {
                        "Keep a measurement with this view, read on every run it shows".to_owned()
                    }
                })
                .clicked();
            let copy = ui
                .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    !page.rows.is_empty()
                        && compact_chip(ui, "Copy", false, chip_width(ui, "Copy"))
                            .on_hover_text("Copy the table as tab-separated text")
                            .clicked()
                })
                .inner;
            (add, copy)
        })
        .inner
    });
    if copy {
        ui.ctx().copy_text(page.tsv());
        state.prompt("Copied the measurements");
    }
    if add {
        super::measurement::open_measurement(state);
    }
    if page.rows.is_empty() {
        ui.add_space(console::CONSOLE_BODY_PADDING_TOP);
        if console::prose_fits(ui) {
            console::padded(ui, |ui| {
                console::muted(
                    ui,
                    "No measurements. Add one, or run a netlist with .MEAS statements.",
                );
            });
        }
        return true;
    }
    if let Some((asked, typed)) = table(ui, &page)
        && let Some(view) = page.view
    {
        let edits = edits_for(state.results_reads(), view, asked);
        if !edits.is_empty()
            && let Err(error) = transact(state, view, edits)
        {
            match typed {
                // What the cell could check was checked before the view was
                // asked: what is left is the store's, and its account of why
                // is the Console's. The words typed stay in their cell.
                Some(typed) => {
                    state.record(
                        crate::diagnostics::LogSeverity::Error,
                        crate::diagnostics::LogSource::Studio,
                        format!("The Measurements table did not keep what was typed: {error}"),
                    );
                    let refused = CellDraft {
                        focus: true,
                        refused: Some((typed.text.clone(), CELL_NOT_KEPT.to_owned())),
                        ..typed
                    };
                    ui.data_mut(|data| data.insert_temp(cell_draft_id(), refused));
                }
                None => state.report_failure_with_cause(
                    "Measurement not changed",
                    "Results could not keep this change to the Measurements table, so it is as \
                     it was.",
                    &error,
                ),
            }
        }
    }
    true
}

/// What a cell says when the view did not keep what was typed in it for a
/// reason the cell could not foresee.
const CELL_NOT_KEPT: &str = "Results could not keep this change.";

/// Why what was typed in a kept measurement's `column` on `row` is refused
/// before the view is asked to keep it, as a sentence said beside the cell:
/// a blank, words the view cannot keep, a name another measurement of the
/// table already has, or an expression with a mistake in it. `None` when
/// the view is asked.
fn typed_refusal(page: &Page, row: usize, column: usize, text: &str) -> Option<String> {
    use rspice_results::visualization_document::{
        MAX_SOURCE_TEXT_BYTES, MAX_VISUALIZATION_LABEL_BYTES,
    };
    let (what, limit) = match column {
        NAME => ("name", MAX_VISUALIZATION_LABEL_BYTES),
        EXPRESSION => ("expression", MAX_SOURCE_TEXT_BYTES),
        _ => return None,
    };
    if text.is_empty() {
        return Some(format!("A measurement's {what} cannot be blank."));
    }
    if text.chars().any(char::is_control) {
        return Some(format!(
            "A measurement's {what} cannot hold a tab or another control character."
        ));
    }
    if text.len() > limit {
        return Some(format!("This {what} is too long to keep."));
    }
    if column == NAME {
        // Names are compared as SPICE compares them, whatever their case.
        return page
            .rows
            .iter()
            .enumerate()
            .filter(|(index, other)| *index != row && other.of.is_none())
            .find_map(|(_, other)| named(other).filter(|name| name.eq_ignore_ascii_case(text)))
            .map(|name| format!("Another measurement in this table is already named '{name}'."));
    }
    crate::analysis::calculator::parser::try_parse(text)
        .err()
        .map(|error| format!("The expression has a mistake: {error}."))
}

/// The name a row was given, as the Name column shows it: a measurement is
/// named by what it reads until the reader names it, as ADE's outputs are.
fn named(row: &Row) -> Option<String> {
    match &row.definition {
        Some((expression, _)) if row.name == *expression => None,
        _ => Some(row.name.clone()),
    }
}

/// The view's edits for what the reader asked.
fn edits_for(state: ResultsReads<'_>, view: ResultDocumentId, asked: Asked) -> Vec<DocumentEdit> {
    let held = |id: MeasurementId| {
        state
            .model
            .workspace
            .content
            .visualization_document(view)
            .and_then(|document| document.measurements().iter().find(|held| held.id == id))
    };
    let set = |id: MeasurementId, expression: Option<String>, window: Option<MeasurementWindow>| {
        held(id).and_then(|measurement| {
            Some(DocumentEdit::SetMeasurement {
                measurement_id: id,
                expression: expression.or_else(|| measurement.expression.clone())?,
                window: window.unwrap_or(measurement.window),
            })
        })
    };
    match asked {
        Asked::Rename(id, name) => vec![DocumentEdit::Rename {
            entity: EntityRef::Measurement(id),
            value: name,
        }],
        Asked::Expression(id, expression) => set(id, Some(expression), None).into_iter().collect(),
        Asked::Window(id, window) => set(id, None, Some(window)).into_iter().collect(),
        Asked::Move(id, neighbour) => state
            .model
            .workspace
            .content
            .visualization_document(view)
            .and_then(|document| {
                document
                    .measurements_in_order()
                    .iter()
                    .position(|held| held.id == neighbour)
            })
            .map(|index| DocumentEdit::MoveMeasurement {
                measurement_id: id,
                index,
            })
            .into_iter()
            .collect(),
        Asked::Delete(id) => vec![DocumentEdit::Remove(EntityRef::Measurement(id))],
        Asked::Duplicate(id) => duplicate(state, view, id),
    }
}

/// A copy of the kept measurement `id`, read as it reads.
fn duplicate(
    state: ResultsReads<'_>,
    view: ResultDocumentId,
    id: MeasurementId,
) -> Vec<DocumentEdit> {
    let Some(measurement) = state
        .model
        .workspace
        .content
        .visualization_document(view)
        .and_then(|document| document.measurements().iter().find(|held| held.id == id))
    else {
        return Vec::new();
    };
    let Some(expression) = measurement.expression.clone() else {
        return Vec::new();
    };
    vec![match measurement.family {
        Some(family) => DocumentEdit::AddFamilyMeasurement {
            pane_id: measurement.pane_id,
            expression,
            window: measurement.window,
            family,
        },
        None => DocumentEdit::AddScalarMeasurement {
            pane_id: measurement.pane_id,
            expression,
            window: measurement.window,
        },
    }]
}

fn text_width(ui: &Ui, text: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            rspice_ui_kit::theme::mono(
                rspice_ui_kit::tokens::FS_1,
                rspice_ui_kit::theme::FontWeight::Regular,
            ),
            egui::Color32::WHITE,
        )
        .size()
        .x
}

/// The table's fixed columns: name, expression, window; the runs follow.
const NAME: usize = 0;
const EXPRESSION: usize = 1;
const WINDOW: usize = 2;

/// What the reader asked of the table, with the cell they typed it in when
/// they typed it and pressed Enter.
fn table(ui: &mut Ui, page: &Page) -> Option<(Asked, Option<CellDraft>)> {
    // The table is set in figures of one width, so the longest is the widest.
    let longest = |words: &mut dyn Iterator<Item = String>| {
        words
            .max_by_key(|words| words.chars().count())
            .map_or(0.0, |words| text_width(ui, &words))
    };
    // Only a name of its own fills the Name column.
    let name_width = longest(&mut page.rows.iter().filter_map(|row| {
        let name = named(row)?;
        Some(match &row.note {
            // Behind a twist, and followed by how many points it has.
            Some(note) => format!("   {name} \u{b7} {note}"),
            None => name,
        })
    }))
    .max(text_width(ui, "Name"));
    let window_width = MeasurementWindow::ALL
        .into_iter()
        .map(|window| text_width(ui, window.label()))
        .fold(0.0, f32::max);
    let mut columns = vec![
        Column::words("Name", (name_width + CELL_PAD * 2.0).clamp(96.0, 280.0))
            .unsortable()
            .tooltip("The name a kept measurement was given; click to name it"),
        Column::name("Expression", 160.0)
            .unsortable()
            .tooltip("What a kept measurement reads; click to edit it"),
        Column::words("Window", window_width + CELL_PAD * 2.0)
            .unsortable()
            .tooltip(
                "The part of the record it reads: all of it, the visible range, or between the cursors",
            ),
    ];
    for (index, run) in page.runs.iter().enumerate() {
        let width = longest(&mut page.rows.iter().filter_map(
            |row| match row.readings.get(index) {
                Some(
                    Reading::Value(value)
                    | Reading::Undecided { text: value, .. }
                    | Reading::Spread { text: value, .. },
                ) => Some(value.clone()),
                _ => None,
            },
        ))
        .max(text_width(ui, run));
        columns.push(
            Column::number(run, (width + CELL_PAD * 2.0).max(88.0))
                .unsortable()
                .tooltip(if index == 0 {
                    "The run shown".to_owned()
                } else {
                    "A run drawn behind the one shown".to_owned()
                }),
        );
    }
    let tree = page.rows.iter().any(|row| !row.points.is_empty());
    let cells_of = |at: usize| {
        let row = &page.rows[at];
        // A row read at several points opens into them.
        let led = |cell: Cell| {
            let cell = match &row.note {
                Some(note) => cell.suffix(note),
                None => cell,
            };
            if !row.points.is_empty() {
                cell.twist(page.rows.get(at + 1).is_some_and(|next| next.of.is_some()))
            } else if row.of.is_some() {
                cell.indent(1).leaf()
            } else if tree && row.kept.is_none() {
                cell.leaf()
            } else {
                cell
            }
        };
        let mut cells = match &row.definition {
            // The test's own: edited on Simulate's Outputs page.
            Some((expression, window)) if row.output => vec![
                led(Cell::text(named(row).unwrap_or_default()))
                    .hint("An output of the test; Simulate's Outputs page names it"),
                Cell::text(expression)
                    .hint("An output of the test; Simulate's Outputs page edits it"),
                Cell::text(window.label()).hint("An output reads the whole record"),
            ],
            Some((expression, window)) => vec![
                Cell::text(named(row).unwrap_or_default())
                    .editable()
                    .hint("Click to name it; right-click for its menu"),
                Cell::text(expression)
                    .editable()
                    .hint("Click to edit what it reads"),
                if row.family {
                    Cell::text(window.label())
                        .hint("A family measurement reads each member's whole record")
                } else {
                    Cell::text(window.label())
                        .editable()
                        .hint("Click to read it over another part of the record")
                },
            ],
            None if row.of.is_some() => {
                vec![led(Cell::text(&row.name)), Cell::empty(), Cell::empty()]
            }
            None => vec![
                led(Cell::text(&row.name))
                    .hint("Measured in the run, by a .MEAS statement or by its analysis"),
                Cell::absent(),
                Cell::absent(),
            ],
        };
        cells.extend(row.readings.iter().map(|reading| match reading {
            Reading::Value(value) => Cell::quantity(value),
            Reading::Undecided { text, why } => Cell::quantity(text).toned(Tone::Caution).hint(why),
            Reading::Spread { text, hint } => Cell::number(text).hint(hint),
            Reading::Failed(why) => Cell::absent().hint(why),
            Reading::Absent => Cell::absent().hint("This run did not measure it"),
        }));
        cells
    };
    let kept = page.kept();
    let outputs = page.rows[kept..]
        .iter()
        .take_while(|row| row.output)
        .count();
    let mut groups = Vec::new();
    if kept > 0 {
        groups.push(Group::new("Kept with this view", 0));
    }
    if outputs > 0
        && let Some(test) = &page.test
    {
        groups.push(Group::new(format!("Outputs of {test}"), kept));
    }
    if kept + outputs < page.rows.len() {
        groups.push(Group::new("From the netlist", kept + outputs));
    }

    let id = "rspice.results.measurements";
    let state_id = egui::Id::new(id);
    let draft_id = cell_draft_id();
    let window_menu = state_id.with("window menu");
    let mut table_state = ui
        .data(|data| data.get_temp::<TableState>(state_id))
        .unwrap_or_default();
    let mut draft = ui.data(|data| data.get_temp::<CellDraft>(draft_id));
    // Why the open cell's words were refused, while it still holds them.
    let refusal: Option<String> = draft.as_ref().and_then(|draft| {
        let (words, why) = draft.refused.as_ref()?;
        (*words == draft.text).then(|| why.clone())
    });
    let open = draft.is_some();
    let editor = draft.as_mut().map(|draft| CellEditor {
        row: draft.row,
        column: draft.column,
        text: &mut draft.text,
        focus: std::mem::take(&mut draft.focus),
    });
    let response = DataTable::new(id, &columns, page.rows.len())
        .state(&mut table_state)
        .groups(&groups)
        .editing(editor)
        .editor_refusal(refusal.as_deref())
        .show(ui, cells_of);
    if let Some((row, open)) = response.expand
        && let Some(row) = page.rows.get(row)
    {
        set_open(ui, row, open);
    }
    ui.data_mut(|data| data.insert_temp(state_id, table_state));
    // Escape in an open cell is the cell's: it drops what was typed, and no
    // shortcut takes the key first.
    if open
        && let Some(cell) = ui.memory(|memory| memory.focused())
        && let Some(cell) = ui.ctx().read_response(cell)
    {
        rspice_app_workbench::workbench::app_state::session::shortcuts::report_escape_owner(&cell);
    }

    let ctx = ui.ctx().clone();
    // The menu opens from the layer it is asked on: egui hides every
    // tooltip on a layer that holds an open menu, so a menu naming its own
    // layer would never say why a greyed row is greyed.
    let layer = ui.layer_id();
    let mut asked = None;
    let mut typed = None;
    if let Some((open, outcome)) = response.take_closed(&mut draft)
        && outcome != EditOutcome::Cancel
        && let Some(row) = page.rows.get(open.row)
        && let (Some(id), Some((expression, _))) = (row.kept, &row.definition)
    {
        let text = open.text.trim().to_owned();
        let unchanged = match open.column {
            NAME => text == row.name,
            EXPRESSION => text == *expression,
            _ => true,
        };
        match typed_refusal(page, open.row, open.column, &text) {
            _ if unchanged => {}
            // Words refused before the view is asked stay in their cell with
            // why beside it; a cell left for another place keeps them too,
            // without taking the keyboard back.
            Some(why) => {
                draft = Some(CellDraft {
                    focus: matches!(outcome, EditOutcome::Commit),
                    refused: Some((open.text.clone(), why)),
                    ..open
                });
            }
            None => {
                asked = match open.column {
                    NAME => Some(Asked::Rename(id, text)),
                    _ => Some(Asked::Expression(id, text)),
                };
                // Words the view refuses after Enter stay in their cell; a
                // cell left for another place is not taken back.
                if matches!(outcome, EditOutcome::Commit) {
                    typed = Some(open);
                }
            }
        }
    }
    // Words refused just now keep their cell: the next one does not open
    // over them.
    let refused_now = response.edited.is_some() && draft.is_some();
    if !refused_now
        && let Some((row, column)) = response.edit
        && let Some(held) = page.rows.get(row)
        && let Some((expression, _)) = &held.definition
    {
        match column {
            NAME => {
                draft = Some(CellDraft {
                    row,
                    column,
                    text: held.name.clone(),
                    focus: true,
                    refused: None,
                })
            }
            EXPRESSION => {
                draft = Some(CellDraft {
                    row,
                    column,
                    text: expression.clone(),
                    focus: true,
                    refused: None,
                });
            }
            WINDOW => {
                let position = ctx.pointer_latest_pos().unwrap_or_default();
                ctx.data_mut(|data| data.insert_temp(window_menu, (row, position)));
                egui::Popup::open_id(&ctx, window_menu);
            }
            _ => {}
        }
    }
    ui.data_mut(|data| match draft.clone() {
        Some(draft) => {
            data.insert_temp(draft_id, draft);
        }
        None => data.remove::<CellDraft>(draft_id),
    });

    let popup = |menu: egui::Id, position: egui::Pos2, body: &mut dyn FnMut(&mut Ui)| {
        crate::ui::widgets::menu_popup_at(
            menu,
            ctx.clone(),
            egui::PopupAnchor::Position(position),
            layer,
        )
        .open_memory(None)
        .show(|ui| body(ui));
    };
    let window_items = |ui: &mut Ui, id: MeasurementId, current: MeasurementWindow| {
        let mut chosen = None;
        for window in MeasurementWindow::ALL {
            if ui.radio(current == window, window.label()).clicked() {
                chosen = Some(Asked::Window(id, window));
                ui.close();
            }
        }
        chosen
    };
    if egui::Popup::is_id_open(&ctx, window_menu)
        && let Some((row, position)) =
            ctx.data(|data| data.get_temp::<(usize, egui::Pos2)>(window_menu))
        && let Some(held) = page.rows.get(row)
        && let (Some(id), Some((_, current))) = (held.kept, &held.definition)
    {
        let current = *current;
        popup(window_menu, position, &mut |ui| {
            if let Some(chosen) = window_items(ui, id, current) {
                asked = Some(chosen);
            }
        });
    }

    let menu = state_id.with("menu");
    if let Some(request) = response.context_menu {
        ctx.data_mut(|data| data.insert_temp(menu, (request.cell.row, request.position)));
        egui::Popup::open_id(&ctx, menu);
    }
    if egui::Popup::is_id_open(&ctx, menu)
        && let Some((row, position)) = ctx.data(|data| data.get_temp::<(usize, egui::Pos2)>(menu))
        && let Some(held) = page.rows.get(row)
    {
        popup(menu, position, &mut |ui| {
            if let (Some(id), Some((expression, window))) = (held.kept, &held.definition) {
                let edit = |column: usize, text: &str| {
                    ctx.data_mut(|data| {
                        data.insert_temp(
                            draft_id,
                            CellDraft {
                                row,
                                column,
                                text: text.to_owned(),
                                focus: true,
                                refused: None,
                            },
                        );
                    });
                };
                if ui.button("Rename").clicked() {
                    edit(NAME, &held.name);
                    ui.close();
                }
                if ui.button("Edit expression").clicked() {
                    edit(EXPRESSION, expression);
                    ui.close();
                }
                if !held.family {
                    rspice_ui_kit::widgets::menu_button(ui, "Read over", |ui| {
                        if let Some(chosen) = window_items(ui, id, *window) {
                            asked = Some(chosen);
                        }
                    });
                }
                ui.separator();
                let above = row.checked_sub(1).and_then(|above| page.rows[above].kept);
                let below = page.rows.get(row + 1).and_then(|below| below.kept);
                if ui
                    .add_enabled(above.is_some(), egui::Button::new("Move up"))
                    .clicked()
                    && let Some(above) = above
                {
                    asked = Some(Asked::Move(id, above));
                    ui.close();
                }
                if ui
                    .add_enabled(below.is_some(), egui::Button::new("Move down"))
                    .clicked()
                    && let Some(below) = below
                {
                    asked = Some(Asked::Move(id, below));
                    ui.close();
                }
                if ui.button("Duplicate").clicked() {
                    asked = Some(Asked::Duplicate(id));
                    ui.close();
                }
                if ui.button("Delete").clicked() {
                    asked = Some(Asked::Delete(id));
                    ui.close();
                }
                ui.separator();
            }
            if ui.button("Copy row").clicked() {
                ui.ctx().copy_text(row_text(held).join("\t"));
                ui.close();
            }
        });
    }
    asked.map(|asked| match asked {
        Asked::Rename(..) | Asked::Expression(..) => (asked, typed),
        _ => (asked, None),
    })
}

/// Each row as the page draws it: its name, a reading per run and where
/// it comes from.
#[cfg(test)]
type RowText = (String, Vec<String>, &'static str);

/// The page's rows as it would draw them now, under the runs it reads.
#[cfg(test)]
pub(crate) fn page_rows(state: ResultsReads<'_>) -> (Vec<String>, Vec<RowText>) {
    let page = read_page(state, &HashSet::new());
    let rows = page
        .rows
        .iter()
        .map(|row| {
            (
                row.name.clone(),
                row.readings
                    .iter()
                    .map(|reading| match reading {
                        Reading::Value(value)
                        | Reading::Undecided { text: value, .. }
                        | Reading::Spread { text: value, .. } => value.clone(),
                        Reading::Failed(why) => format!("failed: {why}"),
                        Reading::Absent => "absent".to_owned(),
                    })
                    .collect(),
                from(row),
            )
        })
        .collect();
    (page.runs, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::{AnalysisInstanceId, ObjectRevision, SimulationPlanId};
    use crate::state::{AnalysisResultProvenance, AnalysisType, RetainedTrace};
    use crate::workbench::documents::result_document::test_fixtures::{
        completed_prepared_run, digest,
    };
    use crate::workbench::documents::result_document::test_host::ResultsTestHost;

    /// A finished run of `plan` whose transient `analysis` ramps V(out) to
    /// `peak` volts, and whose netlist measured `vmax` at `peak`.
    fn plan_run(plan: SimulationPlanId, analysis: AnalysisInstanceId, peak: f64) -> SimulationRun {
        use rspice_core::analysis::{MeasurementUnit, MeasurementUnits};
        let mut run = completed_prepared_run(plan, ObjectRevision::INITIAL, digest(0x50));
        let mut measured = rspice_core::MeasureResult::success("vmax", peak);
        measured.units = Some(MeasurementUnits {
            value: MeasurementUnit::Known("V".to_owned()),
            raw_value: MeasurementUnit::Known("V".to_owned()),
            axis: MeasurementUnit::Known("s".to_owned()),
        });
        let mut result = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
            .with_waveforms(vec![
                RetainedTrace::new("V(out)", vec![0.0, 1.0e-3], vec![0.0, peak], "#ffbd2e")
                    .with_unit("V"),
            ])
            .with_provenance(
                AnalysisResultProvenance::new(
                    analysis,
                    ObjectRevision::INITIAL,
                    digest(0x51),
                    Vec::new(),
                )
                .expect("analysis provenance"),
            );
        result.measurements.push(measured);
        run.add_analysis(result);
        run
    }

    /// A measurement kept with the view is read on every run shown, a
    /// column each, and follows the view to a new run; the netlist's own
    /// result is a row of the same table; a run that cannot be read says
    /// why; rename and delete each change the view.
    #[test]
    fn a_kept_measurement_reads_on_every_run_shown_beside_the_netlists() {
        let (plan, analysis) = (SimulationPlanId::new(), AnalysisInstanceId::new());
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![plan_run(plan, analysis, 2.0)].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();
        let view = shown_view(state.results_reads()).expect("the run's working view");
        let pane_id = state.working_view().expect("the view").panes()[0].id;
        transact(
            &mut state.results_parts(),
            view,
            vec![DocumentEdit::AddScalarMeasurement {
                pane_id,
                expression: "max(V(out))".to_owned(),
                window: MeasurementWindow::WholeRecord,
            }],
        )
        .expect("the view keeps the measurement");
        let (runs, rows) = page_rows(state.results_reads());
        assert_eq!(runs.len(), 1);
        assert_eq!(rows[0].0, "max(V(out))");
        assert_eq!(rows[0].2, "view");
        assert_eq!(rows[0].1, ["2.000 V"], "{rows:?}");
        assert_eq!(rows[1].0, "vmax");
        assert_eq!(rows[1].2, "netlist");
        assert_eq!(
            rows[1].1,
            ["2.000 V"],
            "the netlist's result reads in its unit"
        );

        // The plan runs again, higher, with the first run drawn behind it.
        state
            .model
            .simulation
            .retained
            .runs
            .insert(0, plan_run(plan, analysis, 3.0));
        assert!(state.model.simulation.select_run(0));
        state.model.simulation.view.overlay_previous = 1;
        state.quick_frame();
        let (runs, rows) = page_rows(state.results_reads());
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert_eq!(
            rows[0].1,
            ["3.000 V", "2.000 V"],
            "a value per run shown: {rows:?}"
        );
        assert_eq!(rows[1].1, ["3.000 V", "2.000 V"], "{rows:?}");

        // A measurement whose signal the run lacks says why.
        let measurement = state.working_view().expect("the view").measurements()[0].id;
        transact(
            &mut state.results_parts(),
            view,
            vec![
                DocumentEdit::AddScalarMeasurement {
                    pane_id,
                    expression: "max(V(gone))".to_owned(),
                    window: MeasurementWindow::WholeRecord,
                },
                DocumentEdit::Rename {
                    entity: EntityRef::Measurement(measurement),
                    value: "Peak".to_owned(),
                },
            ],
        )
        .expect("the view takes both");
        let (_, rows) = page_rows(state.results_reads());
        assert_eq!(rows[0].0, "Peak");
        assert!(rows[1].1[0].starts_with("failed: "), "{rows:?}");

        transact(
            &mut state.results_parts(),
            view,
            vec![DocumentEdit::Remove(EntityRef::Measurement(measurement))],
        )
        .expect("the view lets it go");
        let (_, rows) = page_rows(state.results_reads());
        assert_eq!(rows[0].0, "max(V(gone))");
    }

    /// A run that was cut short gives the value of the part it solved, which
    /// the table marks with Verify's word and says why, on the page and in
    /// its copy alike. A card that ended in that part is not marked.
    #[test]
    fn a_value_that_reads_past_a_cut_short_run_is_marked_undecided() {
        let plan = SimulationPlanId::new();
        let mut run = completed_prepared_run(plan, ObjectRevision::INITIAL, digest(0x50));
        let mut result = AnalysisResult::new(1, AnalysisType::Transient, "TRAN");
        for (name, value) in [("vmax", 2.0), ("t_rise", 3.0)] {
            result
                .measurements
                .push(rspice_core::MeasureResult::success(name, value));
        }
        result.checks.cut_short = Some(rspice_results::cut_short::CutShort {
            last_time: 1.2e-3,
            stop_time: 5e-3,
            measurements: vec!["VMAX".to_owned()],
            assertions: Vec::new(),
        });
        run.add_analysis(result);
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();

        let page = read_page(state.results_reads(), &HashSet::new());
        let readings = page
            .rows
            .iter()
            .map(|row| (row.name.as_str(), &row.readings[0]))
            .collect::<Vec<_>>();
        assert_eq!(
            readings,
            [
                (
                    "vmax",
                    &Reading::Undecided {
                        text: "not decided \u{b7} 2.000".to_owned(),
                        why: "Not decided: the transient stopped at 1.2 ms of 5 ms, because its \
                              results had no more room."
                            .to_owned(),
                    }
                ),
                ("t_rise", &Reading::Value("3.000".to_owned())),
            ]
        );
        assert!(page.tsv().contains("not decided \u{b7} 2.000"));
    }

    /// A netlist's measurement of a run over temperatures is one row of its
    /// least and greatest reading, says how many points it read and how many
    /// failed, and opens into a row per point; the copied table has them all.
    #[test]
    fn a_measurement_over_several_points_reads_its_spread_and_opens_into_them() {
        use crate::state::{AnalysisResultPvtPoint, AnalysisResultSourceDomain};
        let (plan, authored) = (SimulationPlanId::new(), AnalysisInstanceId::new());
        let mut run = completed_prepared_run(plan, ObjectRevision::INITIAL, digest(0x50));
        for (celsius, peak) in [(-40.0, None), (27.0, Some(2.0)), (125.0, Some(3.0))] {
            let point =
                AnalysisResultPvtPoint::new("", None, celsius, None, celsius == 27.0).unwrap();
            let mut result = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
                .with_provenance(
                    AnalysisResultProvenance::new_with_authored_source_domain(
                        AnalysisResultSourceDomain::SimulationPlan,
                        crate::product::DerivedAnalysisIdentity::new(
                            authored,
                            format!("point/{celsius}"),
                        )
                        .unwrap()
                        .instance_id(),
                        authored,
                        ObjectRevision::INITIAL,
                        digest(0x51),
                        Vec::new(),
                    )
                    .unwrap()
                    .with_pvt_point(Some(point)),
                );
            match peak {
                Some(peak) => result
                    .measurements
                    .push(rspice_core::MeasureResult::success("vmax", peak)),
                None => {
                    result.success = false;
                    result.error_message = Some("It did not converge".to_owned());
                }
            }
            run.add_analysis(result);
        }
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();

        let closed = read_page(state.results_reads(), &HashSet::new());
        let row = closed.rows.last().expect("the netlist's row");
        assert_eq!(row.note.as_deref(), Some("3 points, 1 failed"));
        let Reading::Spread { text, hint } = &row.readings[0] else {
            panic!("{row:?}");
        };
        assert_eq!(text, "2.000 \u{2026} 3.000");
        assert_eq!(
            hint,
            "Least 2.000 at 27 \u{b0}C, greatest 3.000 at 125 \u{b0}C, nominal 2.000."
        );
        assert_eq!(measurements_count(state.results_reads()), Some(1));
        // The count is kept while the rows are the same ones, also as the
        // plot is zoomed, and counted again once the data moved on.
        let more = rspice_core::MeasureResult::success("vmin", 1.0);
        state.model.simulation.retained.runs[0].analyses[1]
            .measurements
            .push(more);
        assert_eq!(measurements_count(state.results_reads()), Some(1));
        state.model.simulation.view.data_version += 1;
        assert_eq!(measurements_count(state.results_reads()), Some(2));
        state.model.simulation.retained.runs[0].analyses[1]
            .measurements
            .pop();
        state.model.simulation.view.data_version += 1;

        let open = read_page(state.results_reads(), &HashSet::from([row.key()]));
        assert_eq!(
            open.rows[1..]
                .iter()
                .map(|row| (row.name.as_str(), row.note.as_deref(), &row.readings[0]))
                .collect::<Vec<_>>(),
            [
                (
                    "-40 \u{b0}C",
                    None,
                    &Reading::Failed("It did not converge".to_owned())
                ),
                (
                    "27 \u{b0}C",
                    Some("nominal"),
                    &Reading::Value("2.000".to_owned())
                ),
                (
                    "125 \u{b0}C",
                    Some("greatest"),
                    &Reading::Value("3.000".to_owned())
                ),
            ]
        );
        for page in [closed, open] {
            let copied = page.tsv();
            assert_eq!(copied.lines().count(), 5, "{copied}");
            assert!(copied.contains("vmax at 125 \u{b0}C\t\t\t3.000\tnetlist"));
        }
    }

    /// A measurement over the visible range reads what the strip shows and
    /// follows its zoom while one over the whole record does not; one
    /// between the cursors reads from A to B and says why without them; and
    /// Undo puts back a measurement deleted over the quick view.
    #[test]
    fn a_measurement_reads_over_its_window_and_a_delete_undoes() {
        use crate::workbench::documents::result_document::AnalysisPresentationKey;
        use crate::workbench::documents::result_document::view_edits;
        let (plan, analysis) = (SimulationPlanId::new(), AnalysisInstanceId::new());
        let mut state = ResultsTestHost::default();
        state.model.simulation.retained.runs = vec![plan_run(plan, analysis, 2.0)].into();
        assert!(state.model.simulation.select_run(0));
        state.quick_frame();
        let view = shown_view(state.results_reads()).expect("the run's working view");
        let pane_id = state.working_view().expect("the view").panes()[0].id;
        let edits = MeasurementWindow::ALL
            .into_iter()
            .map(|window| DocumentEdit::AddScalarMeasurement {
                pane_id,
                expression: "max(V(out))".to_owned(),
                window,
            })
            .collect();
        transact(&mut state.results_parts(), view, edits).expect("the view keeps all three");
        let readings = |state: &ResultsTestHost| -> Vec<Vec<String>> {
            page_rows(state.results_reads())
                .1
                .into_iter()
                .filter(|(_, _, from)| *from == "view")
                .map(|(_, readings, _)| readings)
                .collect()
        };
        // V(out) ramps from 0 to 2 V over the millisecond.
        let unzoomed = readings(&state);
        assert_eq!(
            unzoomed[..2],
            [["2.000 V"], ["2.000 V"]],
            "unzoomed, the strip shows it all"
        );
        assert!(
            unzoomed[2][0].starts_with("failed: Place cursors A and B"),
            "{unzoomed:?}"
        );

        let key = {
            let run = state.model.simulation.active_run().unwrap();
            AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0])
        };
        rspice_results_ui::waves::stack::set_shared_x_view(
            &mut state.results.results.session,
            key,
            Some((0.0, 0.5e-3)),
        );
        let session = &mut state.results.results.session;
        session.cursors.a = Some(0.75e-3);
        session.cursors.b = Some(0.25e-3);
        session.cursor_strip = Some(0);
        assert_eq!(
            readings(&state),
            [["2.000 V"], ["1.000 V"], ["1.500 V"]],
            "the whole record, the zoomed half, and A to B"
        );

        let first = state.working_view().expect("the view").measurements()[0].id;
        transact(
            &mut state.results_parts(),
            view,
            vec![DocumentEdit::Remove(EntityRef::Measurement(first))],
        )
        .expect("the view lets it go");
        assert_eq!(readings(&state).len(), 2);
        view_edits::step_shown_view(&mut state.results_parts(), view_edits::Step::Undo);
        assert_eq!(
            readings(&state).len(),
            3,
            "Undo over the quick view puts it back"
        );
    }
}
