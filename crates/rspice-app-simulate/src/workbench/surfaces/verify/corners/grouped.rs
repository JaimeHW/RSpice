//! Corners as it opens: a point a row, under section bands, the nominal
//! point first, then the named corners, then the sweep's points.
//!
//! A row leads with its point's mark, where it has something to say, then
//! its coordinates, then each specification's value: the number bright and its unit muted, over a
//! meter of how much of its limit it uses, washed red where it fails. A
//! specification's head names it, its limit on hover. Under the rows the
//! Summary band pins each specification's limit, its worst value, red where
//! it fails and the point it fell at on hover, then its least and its
//! greatest.

use super::*;
use crate::ui::widgets::table::{
    CELL_PAD, Group, LineHeights, TABLE_EDGE_INSET, Tone, fitted_standard_width, reading_runs,
};
use crate::ui::widgets::{Outcome, PROBLEM_MARK_SIDE};

/// Width of the leading column: its mark between the table's edge inset and
/// a cell's pad.
pub(in super::super) const MARK_COLUMN_W: f32 = TABLE_EDGE_INSET + PROBLEM_MARK_SIDE + CELL_PAD;
/// The id the Summary rows continue.
const TABLE_ID: &str = "verify.corners.points";

/// The rows the table lists, in the order it lists them, and the section
/// band over each run of them.
pub(super) struct Grouping {
    pub(super) order: Vec<usize>,
    pub(super) groups: Vec<Group>,
}

/// Whether a point belongs to a section.
type Belongs = fn(&Point) -> bool;

/// The `shown` points under their sections: the nominal points, the named
/// corners, then the sweep's points, each in the sheet's order; a section
/// with none of them has no band.
pub(super) fn grouping(sheet: &Sheet, shown: &[usize]) -> Grouping {
    let sections: [(&str, Belongs); 3] = [
        ("Nominal", |point| point.nominal),
        ("Corners", |point| !point.nominal && point.corner.is_some()),
        ("Sweep points", |point| {
            !point.nominal && point.corner.is_none()
        }),
    ];
    let mut order = Vec::with_capacity(shown.len());
    let mut groups = Vec::new();
    for (label, belongs) in sections {
        let first = order.len();
        order.extend(
            shown
                .iter()
                .copied()
                .filter(|point| belongs(&sheet.points[*point])),
        );
        if order.len() > first {
            groups.push(Group::new(label, first));
        }
    }
    Grouping { order, groups }
}

/// A point's mark, alone in its leading column: the warning of a near miss,
/// the cross of a failure, the mark of a failed measurement; nothing for a
/// pass, which would repeat one tick down the table, nor for a point with
/// nothing to judge. Sorted by severity, a pass under the marks.
fn mark_cell(status: Option<CellStatus>) -> Cell {
    match status {
        Some(CellStatus::Pass) => Cell::empty().sort_by(SortKey::Status(0)),
        Some(CellStatus::Near) => Cell::problem("", Problem::Warning)
            .hint("Passes, near a limit")
            .sort_by(SortKey::Status(1)),
        Some(CellStatus::NotRun) => Cell::empty()
            .outcome(Outcome::NotRun)
            .hint("Not run, or not all of its trials")
            .sort_by(SortKey::Status(2)),
        Some(CellStatus::Fail) => Cell::empty()
            .outcome(Outcome::Failed)
            .hint("Fails")
            .sort_by(SortKey::Status(3)),
        Some(CellStatus::Error) => Cell::problem("", Problem::Failure)
            .hint("A simulation or a measurement failed")
            .sort_by(SortKey::Status(4)),
        Some(CellStatus::Excluded | CellStatus::Absent) | None => Cell::empty(),
    }
}

/// A value as its number and its muted unit.
pub(in super::super) fn reading(value: f64, unit: &str) -> Vec<TextRun> {
    reading_runs(&format_value(value, unit), unit)
}

/// How much of its limit `value` uses: its share of a ceiling, a floor's
/// share of it, or its distance from a range's middle over half the range;
/// `None` for a specification with no limit.
pub(in super::super) fn used_fraction(row: &Row, value: f64) -> Option<f32> {
    let used = match row.comparison.bounds() {
        (None, Some(max)) if max > 0.0 => value / max,
        (Some(min), None) if min > 0.0 && value > 0.0 => min / value,
        (Some(min), Some(max)) if max > min => {
            (value - (min + max) * 0.5).abs() / ((max - min) * 0.5)
        }
        _ => return None,
    };
    Some(used.clamp(0.0, 1.0) as f32)
}

/// A judged cell's tone: a failure's and an error's red, a near miss's
/// amber, a pass's neutral.
fn tone_of(status: Option<CellStatus>) -> Tone {
    match status {
        Some(CellStatus::Fail | CellStatus::Error) => Tone::Error,
        Some(CellStatus::Near) => Tone::Caution,
        _ => Tone::Neutral,
    }
}

/// Runs in a tone, a neutral one left as the table sets values.
fn toned(runs: Vec<TextRun>, tone: Tone) -> Cell {
    match tone {
        Tone::Neutral => Cell::runs(runs),
        tone => Cell::runs(runs).toned(tone),
    }
}

/// The faint red a failing value's cell is washed in.
pub(in super::super) fn failure_wash(t: &Tokens) -> egui::Color32 {
    t.color.err.gamma_multiply(0.14)
}

/// One specification's value at one point: the number bright and the unit
/// muted, in the cell's tone, over its meter, and washed red where it fails;
/// the value in full, its limit and its margin on hover.
pub(in super::super) fn reading_cell(row: &Row, cell: &SheetCell, wash: egui::Color32) -> Cell {
    let Some(value) = cell.value else {
        return value_cell(row, cell);
    };
    let status = judged_status(row, cell);
    let mut shown =
        toned(reading(value, &row.unit), tone_of(status)).sort_by(SortKey::Number(value));
    if status == Some(CellStatus::Fail) {
        shown = shown.wash(wash);
    }
    if let Some(used) = used_fraction(row, value) {
        shown = shown.meter(used, tone_of(status));
    }
    let waiver = waiver_words(row).filter(|_| is_failing(cell.status));
    match (reading_words(row, cell), waiver) {
        (Some(words), Some(waiver)) => shown.hint(format!("{words}. {waiver}")),
        (Some(words), None) | (None, Some(words)) => shown.hint(words),
        (None, None) => shown,
    }
}

/// A limit's words as runs: its numbers bright and the words around them
/// muted, so `≤ 5 mA` reads as a muted `≤`, a bright `5` and a muted unit.
pub(in super::super) fn limit_runs(text: &str) -> Vec<TextRun> {
    let mut runs = Vec::new();
    let mut muted = String::new();
    for (index, word) in text.split(' ').enumerate() {
        if index > 0 {
            muted.push(' ');
        }
        let number = word
            .trim_start_matches(['-', '\u{2212}'])
            .starts_with(|letter: char| letter.is_ascii_digit());
        if number {
            if !muted.is_empty() {
                runs.push(TextRun::Muted(std::mem::take(&mut muted)));
            }
            runs.push(TextRun::Value(word.to_owned()));
        } else {
            muted.push_str(word);
        }
    }
    if !muted.is_empty() {
        runs.push(TextRun::Muted(muted));
    }
    runs
}

/// A specification's limit as the Summary states it, its guard band on
/// hover; nothing for a specification that only tracks its value.
fn limit_summary(row: &Row) -> Cell {
    let text = limit_text(row);
    if text.is_empty() {
        return Cell::empty().hint(TRACKED_HINT);
    }
    with_guard_band(row, Cell::runs(limit_runs(&text)))
}

/// The point whose cell holds a row's worst value, by its name.
pub(super) fn worst_point(sheet: &Sheet, row: &Row) -> Option<String> {
    let point = row.worst.as_ref()?.point?;
    sheet.points.get(point).map(point_name)
}

/// The Summary rows: each specification's limit, its worst value with the
/// point it fell at on hover, then its least and its greatest, a row each;
/// `axes` columns stand between the mark and the first specification.
pub(super) fn summary_rows(sheet: &Sheet, axes: usize) -> Vec<Vec<Cell>> {
    let lead = |label: &str| {
        let mut cells = vec![Cell::empty(), Cell::text(label)];
        cells.extend((1..axes).map(|_| Cell::empty()));
        cells
    };
    let mut limit = lead("Limit");
    let mut worst = lead("Worst");
    let mut least = lead("Min");
    let mut most = lead("Max");
    for row in &sheet.rows {
        limit.push(limit_summary(row));
        let status = row.worst.as_ref().and_then(|worst| {
            let point = worst.point?;
            judged_status(row, row.cells.get(point)?)
        });
        worst.push(match row.worst.as_ref().and_then(|worst| worst.value) {
            Some(value) => {
                let cell = toned(reading(value, &row.unit), tone_of(status));
                match worst_point(sheet, row) {
                    Some(name) => cell.hint(format!("Worst at {name}")),
                    None => cell,
                }
            }
            None => Cell::empty(),
        });
        let (low, high) = extremes(row).unzip();
        least.push(low.map_or_else(Cell::empty, |low| Cell::runs(reading(low, &row.unit))));
        most.push(high.map_or_else(Cell::empty, |high| Cell::runs(reading(high, &row.unit))));
    }
    for cells in [&mut limit, &mut worst, &mut least, &mut most] {
        cells.push(Cell::empty());
    }
    vec![limit, worst, least, most]
}

/// The points table over `shown` points, then its Summary rows: every
/// column as wide as the widest of its head and its cells, the Summary's
/// among them, with no least width, and a last one taking the rest so the
/// table and its head meet both edges.
pub(super) fn points_table(
    ui: &mut Ui,
    (run, sheet): (Option<&crate::state::SimulationRun>, &Sheet),
    shown: &[usize],
    state: &mut TableState,
) -> Asked {
    let t = Tokens::get(ui.ctx());
    let wash = failure_wash(&t);
    let axes = point_axes(sheet);
    let leading = point_leading(sheet);
    let Grouping { order, groups } = grouping(sheet, shown);
    let rows: Vec<Vec<Cell>> = order
        .iter()
        .map(|point_index| {
            let point = &sheet.points[*point_index];
            let mut cells = vec![mark_cell(point_status(sheet, *point_index))];
            if axes.is_empty() {
                cells.push(Cell::text(point_name(point)).hint(point_detail(point)));
            } else {
                cells.extend(axes.iter().map(|axis| coordinate_cell(point, axis)));
            }
            cells.extend(
                sheet
                    .rows
                    .iter()
                    .map(|row| reading_cell(row, &row.cells[*point_index], wash)),
            );
            cells.push(Cell::empty());
            cells
        })
        .collect();
    let summary = summary_rows(sheet, axes.len().max(1));
    let fit = |ui: &Ui, head: &str, column: usize| {
        fitted_standard_width(
            ui,
            head,
            rows.iter()
                .chain(summary.iter())
                .filter_map(|cells| cells.get(column)),
        )
    };
    let mut columns = vec![Column::words("", MARK_COLUMN_W)];
    if axes.is_empty() {
        columns.push(Column::words("Point", fit(ui, "Point", 1)));
    } else {
        columns.extend(axes.iter().enumerate().map(|(index, axis)| {
            let head = axis_name(axis);
            let width = fit(ui, &head, index + 1);
            match axis {
                PointAxis::Corner | PointAxis::Sections | PointAxis::File { .. } => {
                    Column::words(head, width)
                }
                _ => Column::number(head, width),
            }
        }));
    }
    columns.extend(sheet.rows.iter().enumerate().map(|(index, row)| {
        let column = Column::number(&row.name, fit(ui, &row.name, leading + index));
        match limit_text(row) {
            limit if limit.is_empty() => column,
            limit => column.tooltip(format!("Limit {limit}")),
        }
    }));
    columns.push(Column::name("", 0.0).unsortable());
    let keys = order
        .iter()
        .map(|point| RowKey::Number(*point as u64))
        .collect::<Vec<_>>();
    // The Summary band and its rows.
    let summary_h = LineHeights::standard(&t).row * (summary.len() + 1) as f32;
    let copy = copy_asked(ui, TABLE_ID);
    let response = DataTable::new(TABLE_ID, &columns, order.len())
        .state(state)
        .keys(&keys)
        .groups(&groups)
        .freeze(leading)
        .cell_selection()
        .max_height(ui.available_height() - summary_h)
        .standard_rows()
        .copy_selection(copy)
        .show(ui, |index| rows[index].clone());
    // The Summary's rows are four views of each specification, not a set
    // of like things, so its band states no count.
    let band = [Group::new("Summary", 0).uncounted()];
    let _ = DataTable::new("verify.corners.summary", &columns, summary.len())
        .continues(TABLE_ID)
        .groups(&band)
        .standard_rows()
        .show(ui, |index| summary[index].clone());
    // A value's cell names its specification; the mark and the coordinates,
    // the specification the point's mark speaks for.
    let column = state
        .selection
        .as_ref()
        .and_then(|selection| selection.column);
    let cell_at = |row: usize| {
        let point = *order.get(row)?;
        let spec = column
            .and_then(|column| column.checked_sub(leading))
            .filter(|spec| *spec < sheet.rows.len())
            .or_else(|| worst_specification(sheet, point))?;
        Some((spec, point))
    };
    let opened = response
        .activate
        .and_then(&cell_at)
        .map(|(spec, point)| (CellAction::Open, spec, point));
    let menu = cell_menu(ui, TABLE_ID, response.context_menu, (run, sheet), cell_at);
    Asked {
        act: opened.or(menu),
    }
}

/// What the run gave each specification, for the inspector while no point
/// is selected: its worst value and where it fell, and how many of the
/// points it judged pass. Its limit is the table's Limit row.
pub(crate) fn specification_facts(model: &Model) -> Vec<FactSection> {
    let Some(sheet) = model.simulation.verification_sheet() else {
        return Vec::new();
    };
    sheet
        .rows
        .iter()
        .map(|row| {
            let mut rows = Vec::new();
            if let Some(value) = row.worst.as_ref().and_then(|worst| worst.value) {
                rows.push(("Worst".to_owned(), format_value(value, &row.unit)));
                // On a row of its own: a point named by several values is
                // longer than the room beside a reading.
                if let Some(name) = worst_point(sheet, row) {
                    rows.push(("Worst at".to_owned(), name));
                }
            }
            let judged = row
                .cells
                .iter()
                .filter_map(|cell| judged_status(row, cell))
                .collect::<Vec<_>>();
            if !judged.is_empty() {
                let passing = judged
                    .iter()
                    .filter(|status| matches!(status, CellStatus::Pass | CellStatus::Near))
                    .count();
                rows.push((
                    "Passing".to_owned(),
                    format!(
                        "{} of {}",
                        grouped_count(passing),
                        grouped_count(judged.len())
                    ),
                ));
            }
            FactSection {
                title: row.name.clone(),
                rows,
            }
        })
        .collect()
}
